//! HDR to SDR: PQ (ST 2084) and HLG (BT.2100) pictures become BT.709 SDR.
//!
//! The picture is converted to 16-bit RGB, taken to linear light in units of the HDR reference
//! white (203 cd/m², BT.2408), moved from BT.2020 to BT.709 primaries, compressed in luminance
//! (colours keep their ratios) and encoded with the BT.709 transfer function.

use crate::VideoFilter;
use ketkino_core::{ColourInfo, ColourMatrix, ColourPrimaries, ColourRange, FrameData, PixelFormat, Result, TransferFunction, VideoFrame};
use ketkino_scale::{ConvertOptions, Filter, convert};
use rayon::prelude::*;

/// How luminance above SDR white is brought into range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ToneCurve {
    /// Hard clip at SDR white.
    Clip,
    /// Linear up to `knee` (a fraction of SDR white), then a smooth shoulder towards 1.
    Knee(f32),
    /// Extended Reinhard with the picture's peak as the white point.
    Reinhard,
}

const REFERENCE_WHITE: f32 = 203.0;

pub struct Tonemap {
    curve: ToneCurve,
    /// Peak of the source in cd/m² when the frame doesn't say.
    default_peak: f32,
    /// Linear light (1.0 = reference white) for each 16-bit PQ code.
    pq_lut: Vec<f32>,
    /// Scene-linear light for each 16-bit HLG code.
    hlg_lut: Vec<f32>,
    oetf: Vec<f32>,
}

const OETF_N: usize = 4096;

impl Tonemap {
    pub fn new(curve: ToneCurve) -> Self {
        let pq_lut = (0..65536u32).map(|i| pq_eotf(i as f32 / 65535.0) / REFERENCE_WHITE).collect();
        let hlg_lut = (0..65536u32).map(|i| hlg_inverse_oetf(i as f32 / 65535.0)).collect();
        let oetf = (0..=OETF_N).map(|i| bt709_oetf(i as f32 / OETF_N as f32)).collect();
        Tonemap { curve, default_peak: 1000.0, pq_lut, hlg_lut, oetf }
    }

    pub fn with_peak(mut self, nits: f32) -> Self {
        self.default_peak = nits;
        self
    }

    fn peak_of(&self, c: &ColourInfo) -> f32 {
        c.mastering
            .map(|m| m.max_luminance as f32 / 10_000.0)
            .filter(|p| *p > 0.0)
            .or(c.max_cll.map(|(cll, _)| cll as f32).filter(|p| *p > 0.0))
            .unwrap_or(self.default_peak)
    }

    fn shape(&self, y: f32, white: f32) -> f32 {
        match self.curve {
            ToneCurve::Clip => y.min(1.0),
            ToneCurve::Knee(k) => {
                if y <= k {
                    y
                } else {
                    // Slope 1 at the knee, so the join has no kink; approaches 1 and never passes it.
                    k + (1.0 - k) * (1.0 - (-(y - k) / (1.0 - k)).exp())
                }
            }
            ToneCurve::Reinhard => (y * (1.0 + y / (white * white)) / (1.0 + y)).min(1.0),
        }
    }
}

fn pq_eotf(e: f32) -> f32 {
    let (m1, m2) = (2610.0 / 16384.0, 2523.0 / 4096.0 * 128.0);
    let (c1, c2, c3) = (3424.0 / 4096.0, 2413.0 / 4096.0 * 32.0, 2392.0 / 4096.0 * 32.0);
    let p = e.max(0.0).powf(1.0 / m2);
    10_000.0 * ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1)
}

/// HLG signal to scene-linear light, 0 to 1.
fn hlg_inverse_oetf(e: f32) -> f32 {
    const A: f32 = 0.178_832_77;
    const B: f32 = 1.0 - 4.0 * A;
    let c = 0.5 - A * (4.0 * A).ln();
    if e <= 0.5 { e * e / 3.0 } else { (((e - c) / A).exp() + B) / 12.0 }
}

fn bt709_oetf(l: f32) -> f32 {
    if l < 0.018 { 4.5 * l } else { 1.099 * l.powf(0.45) - 0.099 }
}

impl VideoFilter for Tonemap {
    fn name(&self) -> &'static str {
        "tonemap"
    }

    fn process(&mut self, frame: VideoFrame) -> Result<Vec<VideoFrame>> {
        let hlg = match frame.colour.transfer {
            TransferFunction::Pq => false,
            TransferFunction::Hlg => true,
            _ => return Ok(vec![frame]),
        };
        let src = frame.to_cpu()?;
        let mut rgb = convert(
            &src,
            &ConvertOptions {
                format: PixelFormat::Rgb48,
                filter: Filter::Bilinear,
                matrix: Some(src.colour.matrix),
                range: Some(src.colour.range),
                ..Default::default()
            },
        )?;
        let white = self.peak_of(&src.colour) / REFERENCE_WHITE;
        let FrameData::Cpu(planes) = &mut rgb.data else { unreachable!("convert returns CPU frames") };
        let stride = planes.0[0].stride;
        let width = src.width as usize;
        let this = &*self;
        planes.0[0].data.par_chunks_mut(stride).for_each(|row| {
            for px in row[..width * 6].as_chunks_mut::<6>().0 {
                let code = |i: usize| u16::from_le_bytes([px[i], px[i + 1]]) as usize;
                let (r, g, b) = (code(0), code(2), code(4));
                let [r, g, b] = if hlg {
                    let (rs, gs, bs) = (this.hlg_lut[r], this.hlg_lut[g], this.hlg_lut[b]);
                    // The HLG system gamma (1.2 at 1000 cd/m²) lifts the picture by its luminance.
                    let ys = 0.2627 * rs + 0.6780 * gs + 0.0593 * bs;
                    let k = 1000.0 / REFERENCE_WHITE * ys.max(1e-6).powf(0.2);
                    [rs * k, gs * k, bs * k]
                } else {
                    [this.pq_lut[r], this.pq_lut[g], this.pq_lut[b]]
                };
                // BT.2020 to BT.709 primaries, in linear light.
                let r7 = 1.6605 * r - 0.5876 * g - 0.0728 * b;
                let g7 = -0.1246 * r + 1.1329 * g - 0.0083 * b;
                let b7 = -0.0182 * r - 0.1006 * g + 1.1187 * b;
                let y = 0.2126 * r7 + 0.7152 * g7 + 0.0722 * b7;
                let s = if y > 1e-6 { this.shape(y, white) / y } else { 1.0 };
                for (i, v) in [r7, g7, b7].into_iter().enumerate() {
                    let l = (v * s).clamp(0.0, 1.0);
                    let pos = l * OETF_N as f32;
                    let i0 = (pos as usize).min(OETF_N - 1);
                    let t = pos - i0 as f32;
                    let e = this.oetf[i0] * (1.0 - t) + this.oetf[i0 + 1] * t;
                    let code = (e * 65535.0 + 0.5) as u16;
                    px[i * 2..i * 2 + 2].copy_from_slice(&code.to_le_bytes());
                }
            }
        });
        rgb.colour = ColourInfo {
            primaries: ColourPrimaries::Bt709,
            transfer: TransferFunction::Bt709,
            matrix: ColourMatrix::Identity,
            range: ColourRange::Full,
            mastering: None,
            max_cll: None,
        };
        Ok(vec![rgb])
    }

    fn output_colour(&self, input: ColourInfo) -> ColourInfo {
        if matches!(input.transfer, TransferFunction::Pq | TransferFunction::Hlg) { ColourInfo::BT709_LIMITED } else { input }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ketkino_core::{Plane, Planes, Rational, Timestamp};

    fn rgb_frame(code: u16, transfer: TransferFunction) -> VideoFrame {
        let colour = ColourInfo {
            primaries: ColourPrimaries::Bt2020,
            transfer,
            matrix: ColourMatrix::Identity,
            range: ColourRange::Full,
            mastering: None,
            max_cll: None,
        };
        let mut data = Vec::new();
        for _ in 0..4 * 2 * 3 {
            data.extend_from_slice(&code.to_le_bytes());
        }
        VideoFrame {
            width: 4,
            height: 2,
            format: PixelFormat::Rgb48,
            colour,
            pts: Some(Timestamp::new(0, Rational::new(1, 24))),
            duration: None,
            sar: Rational::new(1, 1),
            interlaced: false,
            top_field_first: false,
            data: FrameData::Cpu(Planes(vec![Plane { data, stride: 4 * 6 }])),
        }
    }

    fn first_sample(f: &VideoFrame) -> u16 {
        let d = &f.cpu_planes().unwrap().0[0].data;
        u16::from_le_bytes([d[0], d[1]])
    }

    #[test]
    fn pq_code_values_match_the_standard() {
        // 203 cd/m² is code 0.5806 (BT.2408); 10000 is 1.0; 0 is 0.
        let l = pq_eotf(0.5806);
        assert!((l - 203.0).abs() < 1.5, "{l}");
        assert!((pq_eotf(1.0) - 10_000.0).abs() < 1.0);
        assert_eq!(pq_eotf(0.0), 0.0);
    }

    #[test]
    fn hlg_reference_white() {
        // 75% signal is 203 cd/m² on a 1000 cd/m² display.
        let e = hlg_inverse_oetf(0.75);
        let nits = 1000.0 * e.powf(0.2) * e;
        assert!((nits - 203.0).abs() < 4.0, "{nits}");
    }

    #[test]
    fn black_stays_black_and_white_is_bright_but_in_range() {
        let mut t = Tonemap::new(ToneCurve::Knee(0.7));
        let black = t.process(rgb_frame(0, TransferFunction::Pq)).unwrap().remove(0);
        assert_eq!(first_sample(&black), 0);
        assert_eq!(black.colour.transfer, TransferFunction::Bt709);
        // PQ 0.58 (203 cd/m², SDR white) comes out around 90% of the SDR range: the shoulder.
        let white = t.process(rgb_frame((0.5806 * 65535.0) as u16, TransferFunction::Pq)).unwrap().remove(0);
        let v = first_sample(&white) as f32 / 65535.0;
        assert!(v > 0.85 && v <= 1.0, "{v}");
        // The brightest code is clipped to full range, not wrapped.
        let peak = t.process(rgb_frame(65535, TransferFunction::Pq)).unwrap().remove(0);
        assert!(first_sample(&peak) > 62000);
    }

    #[test]
    fn brighter_in_is_brighter_out() {
        let mut t = Tonemap::new(ToneCurve::Reinhard);
        let mut last = 0;
        for code in (0..65535).step_by(4096) {
            let o = first_sample(&t.process(rgb_frame(code as u16, TransferFunction::Hlg)).unwrap().remove(0));
            assert!(o >= last, "{code}: {o} < {last}");
            last = o;
        }
    }

    #[test]
    fn sdr_frames_pass_through() {
        let mut t = Tonemap::new(ToneCurve::Clip);
        let f = rgb_frame(1234, TransferFunction::Bt709);
        let out = t.process(f.clone()).unwrap().remove(0);
        assert_eq!(first_sample(&out), 1234);
    }
}

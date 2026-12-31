//! Immersive audio frames (SMPTE ST 2098-2 "IAB") as DCP track files carry them (ST 429-18).
//! KDCP packages a bitstream made elsewhere: it reads each frame's header to check that the
//! frame belongs in the DCP, and never decodes or changes the audio.

use kdcp_core::FrameRate;

/// Edit rates by their code, the same in ST 2098-2 frames and ST 430-12 sync packets.
const RATES: [u32; 9] = [24, 25, 30, 48, 50, 60, 96, 100, 120];

/// The code of a frame rate, if immersive audio can run at it.
pub fn rate_code(fps: FrameRate) -> Option<u8> {
    RATES.iter().position(|r| *r == fps.fps()).map(|i| i as u8)
}

/// The largest frame a DCP may hold (ST 429-18 table 1): 150 Mbit/s.
pub fn max_frame_bytes(fps: FrameRate) -> usize {
    18_750_000usize.div_ceil(fps.fps() as usize)
}

/// What a frame's header says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    pub version: u8,
    pub sample_rate: u32,
    pub bits: u8,
    /// Frames per second; `None` for 24000/1001, which IMF allows and DCPs don't.
    pub fps: Option<u32>,
}

impl FrameHeader {
    /// Reads one IABitstream frame: a preamble and an IAFrame, each `tag, u32 length, value`.
    /// `None` if it isn't one, or doesn't end where it says.
    pub fn parse(frame: &[u8]) -> Option<FrameHeader> {
        let (preamble_end, _) = segment(frame, 1)?;
        let rest = &frame[preamble_end..];
        let (end, ia) = segment(rest, 2)?;
        if end != rest.len() {
            return None;
        }
        // An IAElement: id 0x08 (IAFrame) and its size, "plex" coded.
        let (id, n) = plex8(ia)?;
        let (size, m) = plex8(&ia[n..])?;
        let body = ia.get(n + m..)?;
        if id != 0x08 || size as usize != body.len() {
            return None;
        }
        let (&version, &codes) = (body.first()?, body.get(1)?);
        Some(FrameHeader {
            version,
            sample_rate: match codes >> 6 {
                0 => 48_000,
                1 => 96_000,
                _ => return None,
            },
            bits: match codes >> 4 & 3 {
                0 => 16,
                1 => 24,
                _ => return None,
            },
            fps: match codes & 15 {
                9 => None,
                c => Some(*RATES.get(c as usize)?),
            },
        })
    }

    /// Why a DCP at `fps` can't hold this frame of `bytes` bytes, if it can't.
    pub fn problem(&self, fps: FrameRate, bytes: usize) -> Option<String> {
        if self.version != 1 {
            return Some(format!("its bitstream version is {}, not 1", self.version));
        }
        if self.bits != 24 {
            return Some(format!("it has {}-bit audio; DCPs need 24-bit", self.bits));
        }
        if self.fps != Some(fps.fps()) {
            let own = self.fps.map_or("23.976".into(), |f| f.to_string());
            return Some(format!("it runs at {own} fps and the DCP at {}", fps.fps()));
        }
        let max = max_frame_bytes(fps);
        (bytes > max).then(|| format!("it is {bytes} bytes; DCPs allow {max} at this frame rate"))
    }
}

/// `(end offset, value)` of a `tag, u32 length, value` segment.
fn segment(data: &[u8], tag: u8) -> Option<(usize, &[u8])> {
    if *data.first()? != tag {
        return None;
    }
    let len = u32::from_be_bytes(data.get(1..5)?.try_into().ok()?) as usize;
    let end = len.checked_add(5)?;
    Some((end, data.get(5..end)?))
}

/// A Plex(8) number: 8 bits, or after an all-ones field 16, or after that 32.
fn plex8(data: &[u8]) -> Option<(u32, usize)> {
    match *data.first()? {
        0xff => {}
        v => return Some((v as u32, 1)),
    }
    match u16::from_be_bytes(data.get(1..3)?.try_into().ok()?) {
        0xffff => {}
        v => return Some((v as u32, 3)),
    }
    Some((u32::from_be_bytes(data.get(3..7)?.try_into().ok()?), 7))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(size: &[u8], body: &[u8]) -> Vec<u8> {
        let mut ia = vec![0x08];
        ia.extend_from_slice(size);
        ia.extend_from_slice(body);
        let mut out = vec![1, 0, 0, 0, 2, 9, 9, 2];
        out.extend((ia.len() as u32).to_be_bytes());
        out.extend(ia);
        out
    }

    #[test]
    fn headers() {
        let h = FrameHeader::parse(&frame(&[4], &[1, 0x10, 0, 0])).unwrap();
        assert_eq!((h.version, h.sample_rate, h.bits), (1, 48_000, 24));
        assert_eq!(h.fps, Some(24));
        assert_eq!(h.problem(FrameRate::FPS_24, 100), None);
        assert!(
            h.problem(FrameRate::FPS_25, 100)
                .unwrap()
                .contains("24 fps")
        );
        assert!(h.problem(FrameRate::FPS_24, 781_251).is_some());
        assert_eq!(max_frame_bytes(FrameRate::FPS_24), 781_250);

        // Sizes above 254 bytes take the longer plex forms; 96 kHz at 25 fps; NTSC film.
        let mut long = vec![0u8; 300];
        long[..2].copy_from_slice(&[1, 0x51]);
        let h = FrameHeader::parse(&frame(&[0xff, 1, 44], &long)).unwrap();
        assert_eq!((h.sample_rate, h.fps), (96_000, Some(25)));
        let h = FrameHeader::parse(&frame(&[0xff, 0xff, 0xff, 0, 0, 1, 44], &long)).unwrap();
        assert_eq!(h.fps, Some(25));
        let h = FrameHeader::parse(&frame(&[2], &[1, 0x19])).unwrap();
        assert!(h.problem(FrameRate::FPS_24, 9).unwrap().contains("23.976"));

        // Cut short, trailing data, reserved codes, something else.
        let good = frame(&[4], &[1, 0x10, 0, 0]);
        for n in 0..good.len() {
            assert_eq!(FrameHeader::parse(&good[..n]), None, "{n}");
        }
        assert_eq!(FrameHeader::parse(&[good, vec![0]].concat()), None);
        assert_eq!(FrameHeader::parse(&frame(&[2], &[1, 0x90])), None);
        assert_eq!(FrameHeader::parse(&frame(&[2], &[1, 0x1a])), None);
        assert_eq!(FrameHeader::parse(b"\xff\x4f\xff\x51"), None);
    }
}

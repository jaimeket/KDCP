//! Audio output: a ring buffer filled by the playback thread and drained by the device
//! callback (CoreAudio via cpal). The number of samples the device has consumed is the audio
//! clock, which drives the video. Without a device (or in tests) a null sink consumes at the
//! wall-clock rate instead.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioMode {
    /// The default output device, falling back to the null sink if there is none.
    #[default]
    Device,
    /// A virtual device that consumes in real time (tests, headless).
    Null,
    /// No audio: the video runs on the wall clock.
    Off,
}

pub(crate) struct Ring {
    pub buf: Mutex<VecDeque<f32>>,
    pub playing: AtomicBool,
    /// Sample frames the device has asked for since the last reset (audio clock).
    pub consumed: AtomicU64,
    pub channels: usize,
    pub rate: u32,
}

impl Ring {
    /// Buffered sample frames.
    pub fn buffered(&self) -> usize {
        self.buf.lock().unwrap_or_else(|e| e.into_inner()).len() / self.channels
    }

    pub fn reset(&self) {
        self.buf.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.consumed.store(0, Ordering::SeqCst);
    }

    fn drain_into(&self, out: &mut [f32]) {
        if !self.playing.load(Ordering::SeqCst) {
            out.fill(0.0);
            return;
        }
        let mut buf = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        let n = out.len().min(buf.len());
        for (o, s) in out.iter_mut().zip(buf.drain(..n)) {
            *o = s;
        }
        out[n..].fill(0.0); // underrun: silence, and the clock keeps going
        self.consumed
            .fetch_add((out.len() / self.channels) as u64, Ordering::SeqCst);
    }
}

pub(crate) struct AudioOut {
    pub ring: Arc<Ring>,
    pub is_device: bool,
    _stream: Option<cpal::Stream>,
    stop: Arc<AtomicBool>,
}

impl AudioOut {
    pub fn open(mode: AudioMode) -> Option<AudioOut> {
        match mode {
            AudioMode::Off => None,
            AudioMode::Null => Some(Self::null(48_000, 2)),
            AudioMode::Device => Self::device().or_else(|| Some(Self::null(48_000, 2))),
        }
    }

    fn device() -> Option<AudioOut> {
        let host = cpal::default_host();
        let device = host.default_output_device()?;
        let config = device.default_output_config().ok()?;
        if config.sample_format() != cpal::SampleFormat::F32 {
            tracing::warn!("audio device does not take f32 samples; using the null sink");
            return None;
        }
        let (rate, channels) = (config.sample_rate(), config.channels() as usize);
        let ring = Arc::new(Ring {
            buf: Mutex::new(VecDeque::new()),
            playing: AtomicBool::new(false),
            consumed: AtomicU64::new(0),
            channels,
            rate,
        });
        let r = ring.clone();
        let stream = device
            .build_output_stream::<f32, _, _>(
                config.into(),
                move |out: &mut [f32], _| r.drain_into(out),
                |e| tracing::warn!("audio stream error: {e}"),
                None,
            )
            .ok()?;
        stream.play().ok()?;
        Some(AudioOut {
            ring,
            is_device: true,
            _stream: Some(stream),
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    fn null(rate: u32, channels: usize) -> AudioOut {
        let ring = Arc::new(Ring {
            buf: Mutex::new(VecDeque::new()),
            playing: AtomicBool::new(false),
            consumed: AtomicU64::new(0),
            channels,
            rate,
        });
        let stop = Arc::new(AtomicBool::new(false));
        let (r, s) = (ring.clone(), stop.clone());
        std::thread::Builder::new()
            .name("kdcp-null-audio".into())
            .spawn(move || {
                let mut last = Instant::now();
                let mut owed = 0.0f64;
                while !s.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                    let dt = last.elapsed().as_secs_f64();
                    last = Instant::now();
                    if !r.playing.load(Ordering::SeqCst) {
                        owed = 0.0;
                        continue;
                    }
                    owed += dt * r.rate as f64;
                    let n = owed as usize;
                    owed -= n as f64;
                    let mut scratch = vec![0f32; n * r.channels];
                    r.drain_into(&mut scratch);
                }
            })
            .expect("spawn null audio");
        AudioOut {
            ring,
            is_device: false,
            _stream: None,
            stop,
        }
    }
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Mixes DCP channels (`channels` per sample frame, ST 428-12 order L R C LFE Ls Rs HI VI …)
/// down to `out_channels`: mono sums, 2 is a stereo downmix (ITU-style, without LFE), 6 or
/// more passes 5.1 through. The rear surrounds (channels 11 and 12) go to outputs 7 and 8 of an
/// 8-channel device (the WAVE/Core Audio 7.1 order puts the extra pair last), and fold into the
/// surrounds at −3 dB on a 6- or 7-channel one, so 7.1 is never lost.
pub fn downmix(samples: &[f32], channels: usize, out_channels: usize) -> Vec<f32> {
    let frames = samples.len() / channels.max(1);
    let mut out = vec![0f32; frames * out_channels];
    let at = |f: &[f32], i: usize| f.get(i).copied().unwrap_or(0.0);
    for (src, dst) in samples
        .chunks_exact(channels.max(1))
        .zip(out.chunks_exact_mut(out_channels))
    {
        const K: f32 = 0.707;
        if out_channels >= 6 && channels >= 6 {
            dst[..6].copy_from_slice(&src[..6]);
            let (lb, rb) = (at(src, 10), at(src, 11));
            if out_channels >= 8 {
                (dst[6], dst[7]) = (lb, rb);
            } else {
                dst[4] = (dst[4] + K * lb).clamp(-1.0, 1.0);
                dst[5] = (dst[5] + K * rb).clamp(-1.0, 1.0);
            }
            continue;
        }
        let (l, r, c, ls, rs) = (at(src, 0), at(src, 1), at(src, 2), at(src, 4), at(src, 5));
        let (lb, rb) = (at(src, 10), at(src, 11));
        let lo = (l + K * c + K * ls + 0.5 * lb) * 0.75;
        let ro = (r + K * c + K * rs + 0.5 * rb) * 0.75;
        if out_channels == 1 {
            dst[0] = ((lo + ro) * 0.5).clamp(-1.0, 1.0);
        } else {
            dst[0] = lo.clamp(-1.0, 1.0);
            dst[1] = ro.clamp(-1.0, 1.0);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downmix_routes_channels() {
        // One 5.1 sample frame: only the centre carries signal.
        let f = [0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
        let st = downmix(&f, 6, 2);
        assert!((st[0] - 0.707 * 0.75).abs() < 1e-6 && st[0] == st[1]);
        assert_eq!(downmix(&f, 6, 6), f.to_vec());
        // Left only, 16-channel DCP: L stays left.
        let mut f16 = [0.0f32; 16];
        f16[0] = 0.8;
        let st = downmix(&f16, 16, 2);
        assert!((st[0] - 0.6).abs() < 1e-6 && st[1] == 0.0);
        assert_eq!(downmix(&[1.0, 1.0, 0.0, 0.0, 0.0, 0.0], 6, 1).len(), 1);
        // 7.1: the rear surrounds reach an 8-channel device and fold into a 5.1 one.
        let mut f71 = [0.0f32; 16];
        (f71[10], f71[11]) = (0.5, -0.5);
        assert_eq!(&downmix(&f71, 16, 8)[6..], &[0.5, -0.5]);
        let m = downmix(&f71, 16, 6);
        assert!((m[4] - 0.3535).abs() < 1e-3 && (m[5] + 0.3535).abs() < 1e-3);
        // HI and VI-N (channels 7 and 8) are never played.
        let mut hi = [0.0f32; 16];
        (hi[6], hi[7]) = (1.0, 1.0);
        assert!(downmix(&hi, 16, 8).iter().all(|&x| x == 0.0));
    }

    #[test]
    fn null_sink_counts_in_real_time() {
        let out = AudioOut::open(AudioMode::Null).unwrap();
        out.ring.reset();
        out.ring.playing.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(250));
        out.ring.playing.store(false, Ordering::SeqCst);
        let secs = out.ring.consumed.load(Ordering::SeqCst) as f64 / 48_000.0;
        assert!((0.2..0.32).contains(&secs), "{secs}");
    }
}

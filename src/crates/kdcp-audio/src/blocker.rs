/// Splits a continuous interleaved stream into blocks of exactly one video frame each
/// (e.g. 2000 samples per channel at 24 fps / 48 kHz), as MXF frame-wrapping needs.
pub struct FrameBlocker {
    block_len: usize,
    pending: Vec<f32>,
}

impl FrameBlocker {
    pub fn new(channels: usize, samples_per_frame: usize) -> Self {
        FrameBlocker {
            block_len: channels * samples_per_frame,
            pending: Vec::new(),
        }
    }

    /// Adds samples and returns every complete block now available.
    pub fn push(&mut self, samples: &[f32]) -> Vec<Vec<f32>> {
        self.pending.extend_from_slice(samples);
        let complete = self.pending.len() / self.block_len;
        let blocks = self
            .pending
            .chunks_exact(self.block_len)
            .take(complete)
            .map(<[f32]>::to_vec)
            .collect();
        self.pending.drain(..complete * self.block_len);
        blocks
    }

    /// Returns the final partial block padded with silence, if any samples remain.
    pub fn flush(&mut self) -> Option<Vec<f32>> {
        if self.pending.is_empty() {
            return None;
        }
        let mut last = std::mem::take(&mut self.pending);
        last.resize(self.block_len, 0.0);
        Some(last)
    }
}

/// Converts float samples (−1.0 to 1.0) to 24-bit little-endian PCM, clamping overs.
pub fn pack_24le(samples: &[f32]) -> Vec<u8> {
    const MAX: f32 = 8_388_607.0; // 2^23 − 1
    let mut out = Vec::with_capacity(samples.len() * 3);
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * MAX).round() as i32;
        out.extend_from_slice(&v.to_le_bytes()[..3]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_exact_and_flush_pads() {
        let mut b = FrameBlocker::new(2, 3); // 6 samples per block
        assert!(b.push(&[0.1; 4]).is_empty());
        let blocks = b.push(&[0.2; 10]);
        assert_eq!(blocks.len(), 2);
        assert!(blocks.iter().all(|blk| blk.len() == 6));
        let last = b.flush().unwrap();
        assert_eq!(last, vec![0.2, 0.2, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(b.flush(), None);
    }

    #[test]
    fn packs_24_bit_little_endian() {
        let bytes = pack_24le(&[0.0, 1.0, -1.0, 2.0]);
        assert_eq!(&bytes[0..3], &[0, 0, 0]);
        assert_eq!(&bytes[3..6], &[0xFF, 0xFF, 0x7F]);
        assert_eq!(&bytes[6..9], &[0x01, 0x00, 0x80]); // −8388607
        assert_eq!(&bytes[9..12], &[0xFF, 0xFF, 0x7F], "overs clamp");
    }
}

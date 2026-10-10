//! `ketkino decode`: decode one stream, optionally to raw bytes.

use ketkino_codec::{Frame, HwPolicy, StreamReader};
use ketkino_core::{ByteSource, Error, FileSource, Result, StreamKind};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

pub struct DecodeReport {
    pub decoder: &'static str,
    pub frames: u64,
    pub seconds: f64,
}

/// Decodes `stream` (default: the first video stream, else the first audio stream) and writes the
/// raw frames to `out` if given. Time covers demuxing and decoding, plus the write if any.
pub fn decode_file(path: &Path, stream: Option<usize>, out: Option<&Path>, hw: HwPolicy) -> Result<DecodeReport> {
    let src: Arc<dyn ByteSource> = Arc::new(FileSource::open(path)?);
    let demux = ketkino_format::open(src)?;
    let index = match stream {
        Some(i) => i,
        None => {
            let streams = &demux.info().streams;
            streams
                .iter()
                .position(|s| s.kind == StreamKind::Video)
                .or_else(|| streams.iter().position(|s| s.kind == StreamKind::Audio))
                .ok_or_else(|| Error::invalid("no audio or video stream"))?
        }
    };
    let mut reader = StreamReader::with_policy(demux, index, hw)?;
    let mut sink = out.map(|p| std::fs::File::create(p).map(std::io::BufWriter::new)).transpose()?;
    let mut buf = Vec::new();
    let (t0, mut frames) = (Instant::now(), 0u64);
    while let Some(f) = reader.next_frame()? {
        frames += 1;
        if let Some(w) = sink.as_mut() {
            buf.clear();
            match &f {
                Frame::Video(v) => {
                    v.write_raw(&mut buf);
                }
                Frame::Audio(a) => buf.extend_from_slice(&a.data),
            }
            w.write_all(&buf)?;
        }
    }
    if let Some(mut w) = sink {
        w.flush()?;
    }
    Ok(DecodeReport { decoder: reader.decoder_name(), frames, seconds: t0.elapsed().as_secs_f64() })
}

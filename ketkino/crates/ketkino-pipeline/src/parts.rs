//! Part files: the packets one encoder produced, kept on disk so a long job can be finished
//! later. A part is complete only when it has its trailer, and it is written under a temporary
//! name and renamed, so a half-written part is never mistaken for a finished one.
//!
//! Layout: `KKPT1`, packets (`flags u8, pts i64, dts i64, duration i64, length u32, data`, with
//! `i64::MIN` for "none"), then the trailer (JSON) and its length (`u64`) and `KKEND`.

use ketkino_core::{Error, Packet, Rational, Result, Timestamp};
use ketkino_format::StreamParams;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 5] = b"KKPT1";
const END: &[u8; 5] = b"KKEND";
const NONE: i64 = i64::MIN;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Trailer {
    pub params: StreamParams,
    pub packets: u64,
    /// Time base of the packets' times.
    pub time_base: Rational,
}

pub struct PartWriter {
    tmp: PathBuf,
    path: PathBuf,
    out: Option<BufWriter<File>>,
    packets: u64,
    time_base: Option<Rational>,
}

impl PartWriter {
    pub fn create(path: &Path) -> Result<Self> {
        let tmp = path.with_extension("part.tmp");
        let mut out = BufWriter::new(File::create(&tmp)?);
        out.write_all(MAGIC)?;
        Ok(PartWriter { tmp, path: path.to_path_buf(), out: Some(out), packets: 0, time_base: None })
    }

    pub fn write(&mut self, p: &Packet) -> Result<()> {
        let out = self.out.as_mut().ok_or_else(|| Error::invalid("part already finished"))?;
        let t = |t: Option<Timestamp>| t.map_or(NONE, |t| t.value);
        if let Some(tb) = p.pts.or(p.dts).map(|t| t.time_base) {
            self.time_base.get_or_insert(tb);
        }
        out.write_all(&[p.keyframe as u8 | (p.corrupt as u8) << 1])?;
        for v in [t(p.pts), t(p.dts), t(p.duration)] {
            out.write_all(&v.to_le_bytes())?;
        }
        out.write_all(&(p.data.len() as u32).to_le_bytes())?;
        out.write_all(&p.data)?;
        self.packets += 1;
        Ok(())
    }

    pub fn finish(mut self, params: StreamParams) -> Result<u64> {
        let mut out = self.out.take().ok_or_else(|| Error::invalid("part already finished"))?;
        let tb = self.time_base.unwrap_or(params.info.time_base);
        let json = serde_json::to_vec(&Trailer { params, packets: self.packets, time_base: tb }).map_err(|e| Error::invalid(e.to_string()))?;
        out.write_all(&json)?;
        out.write_all(&(json.len() as u64).to_le_bytes())?;
        out.write_all(END)?;
        out.flush()?;
        out.get_ref().sync_all()?;
        drop(out);
        std::fs::rename(&self.tmp, &self.path)?;
        Ok(self.packets)
    }
}

impl Drop for PartWriter {
    fn drop(&mut self) {
        // Unfinished: nothing of it is wanted.
        if self.out.take().is_some() {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

pub struct PartReader {
    input: BufReader<File>,
    pub trailer: Trailer,
    end: u64,
    pos: u64,
}

impl PartReader {
    /// Opens a finished part; `None` if the file isn't one (or isn't finished).
    pub fn open(path: &Path) -> Option<PartReader> {
        let mut f = File::open(path).ok()?;
        let len = f.metadata().ok()?.len();
        if len < (MAGIC.len() + 8 + END.len()) as u64 {
            return None;
        }
        let mut head = [0u8; 5];
        f.read_exact(&mut head).ok()?;
        if &head != MAGIC {
            return None;
        }
        f.seek(SeekFrom::End(-(8 + END.len() as i64))).ok()?;
        let mut tail = [0u8; 13];
        f.read_exact(&mut tail).ok()?;
        if &tail[8..] != END {
            return None;
        }
        let jl = u64::from_le_bytes(tail[..8].try_into().ok()?);
        let end = len.checked_sub(13 + jl)?;
        f.seek(SeekFrom::Start(end)).ok()?;
        let mut json = vec![0u8; jl as usize];
        f.read_exact(&mut json).ok()?;
        let trailer: Trailer = serde_json::from_slice(&json).ok()?;
        f.seek(SeekFrom::Start(MAGIC.len() as u64)).ok()?;
        Some(PartReader { input: BufReader::new(f), trailer, end, pos: MAGIC.len() as u64 })
    }

    /// The next packet, with its times moved `shift` ticks later.
    pub fn next(&mut self, shift: i64) -> Result<Option<Packet>> {
        if self.pos >= self.end {
            return Ok(None);
        }
        let mut head = [0u8; 1 + 24 + 4];
        self.input.read_exact(&mut head)?;
        let flags = head[0];
        let v = |i: usize| i64::from_le_bytes(head[1 + i * 8..9 + i * 8].try_into().unwrap_or([0; 8]));
        let len = u32::from_le_bytes(head[25..29].try_into().unwrap_or([0; 4])) as usize;
        let mut data = vec![0u8; len];
        self.input.read_exact(&mut data)?;
        self.pos += 29 + len as u64;
        let tb = self.trailer.time_base;
        let t = |x: i64, s: i64| if x == NONE { None } else { Some(Timestamp::new(x + s, tb)) };
        Ok(Some(Packet { stream: 0, data, pts: t(v(0), shift), dts: t(v(1), shift), duration: t(v(2), 0), keyframe: flags & 1 != 0, corrupt: flags & 2 != 0 }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ketkino_core::{CodecId, ColourInfo, StreamKind};
    use ketkino_format::{StreamInfo, VideoInfo};

    fn params() -> StreamParams {
        StreamParams {
            info: StreamInfo {
                index: 0,
                kind: StreamKind::Video,
                codec: CodecId::H264,
                codec_tag: Some("avc1".into()),
                time_base: Rational::new(1, 24),
                duration: Some(Timestamp::new(3, Rational::new(1, 24))),
                packets: None,
                extradata: vec![1, 2, 3],
                language: None,
                video: Some(VideoInfo {
                    width: 16,
                    height: 16,
                    sar: Rational::new(1, 1),
                    avg_frame_rate: Rational::new(24, 1),
                    colour: ColourInfo::BT709_LIMITED,
                    interlaced_tff: None,
                    rotation: 0,
                }),
                audio: None,
                start_timecode: Some("01:00:00:00".into()),
            },
            start_offset: 2,
        }
    }

    fn packet(i: i64) -> Packet {
        let tb = Rational::new(1, 24);
        Packet {
            stream: 0,
            data: vec![i as u8; 10 + i as usize],
            pts: Some(Timestamp::new(i, tb)),
            dts: Some(Timestamp::new(i - 2, tb)),
            duration: Some(Timestamp::new(1, tb)),
            keyframe: i == 0,
            corrupt: false,
        }
    }

    #[test]
    fn a_part_reads_back_what_was_written() {
        let d = std::env::temp_dir().join(format!("ketkino-parts-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("a.part");
        let mut w = PartWriter::create(&path).unwrap();
        for i in 0..3 {
            w.write(&packet(i)).unwrap();
        }
        assert!(PartReader::open(&path).is_none(), "not finished yet");
        assert_eq!(w.finish(params()).unwrap(), 3);
        let mut r = PartReader::open(&path).unwrap();
        assert_eq!(r.trailer.packets, 3);
        assert_eq!(r.trailer.params.start_offset, 2);
        assert_eq!(r.trailer.params.info.start_timecode.as_deref(), Some("01:00:00:00"));
        for i in 0..3 {
            let p = r.next(100).unwrap().unwrap();
            assert_eq!((p.pts.unwrap().value, p.dts.unwrap().value, p.keyframe, p.data.len()), (i + 100, i - 2 + 100, i == 0, 10 + i as usize));
        }
        assert!(r.next(0).unwrap().is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_unfinished_part_leaves_nothing_behind() {
        let d = std::env::temp_dir().join(format!("ketkino-parts2-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("b.part");
        {
            let mut w = PartWriter::create(&path).unwrap();
            w.write(&packet(0)).unwrap();
        }
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_truncated_part_is_refused() {
        let d = std::env::temp_dir().join(format!("ketkino-parts3-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("c.part");
        let mut w = PartWriter::create(&path).unwrap();
        w.write(&packet(0)).unwrap();
        w.finish(params()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 7]).unwrap();
        assert!(PartReader::open(&path).is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }
}

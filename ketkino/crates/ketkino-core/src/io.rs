use crate::{Error, Result};
use std::fs::File;
use std::path::Path;

/// Random-access input. Positional reads take `&self`, so demuxers, probes and a parallel
/// reader can share one source.
pub trait ByteSource: Send + Sync {
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reads up to `buf.len()` bytes at `offset`; returns the count (0 at or past the end).
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize>;

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let mut done = 0;
        while done < buf.len() {
            match self.read_at(offset + done as u64, &mut buf[done..])? {
                0 => return Err(Error::Eof),
                n => done += n,
            }
        }
        Ok(())
    }
}

pub struct FileSource {
    file: File,
    len: u64,
}

impl FileSource {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(FileSource { file, len })
    }
}

impl ByteSource for FileSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            Ok(self.file.read_at(buf, offset)?)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            Ok(self.file.seek_read(buf, offset)?)
        }
    }
}

pub struct MemorySource(pub Vec<u8>);

impl ByteSource for MemorySource {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let Some(rest) = self.0.get(offset as usize..) else { return Ok(0) };
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_reads_clamp_at_end() {
        let s = MemorySource(vec![1, 2, 3, 4]);
        let mut b = [0u8; 3];
        assert_eq!(s.read_at(2, &mut b).unwrap(), 2);
        assert_eq!(s.read_at(9, &mut b).unwrap(), 0);
        assert!(matches!(s.read_exact_at(2, &mut b), Err(Error::Eof)));
        s.read_exact_at(1, &mut b).unwrap();
        assert_eq!(b, [2, 3, 4]);
    }

    #[test]
    fn file_source_positional_read() {
        let p = std::env::temp_dir().join(format!("ketkino-io-{}", std::process::id()));
        std::fs::write(&p, b"hello world").unwrap();
        let s = FileSource::open(&p).unwrap();
        let mut b = [0u8; 5];
        s.read_exact_at(6, &mut b).unwrap();
        assert_eq!(&b, b"world");
        std::fs::remove_file(&p).unwrap();
    }
}

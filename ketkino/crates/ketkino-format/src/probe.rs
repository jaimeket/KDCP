use ketkino_core::{ByteSource, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContainerKind {
    Mp4,
    Mov,
    Matroska,
    WebM,
    Mxf,
    MpegTs,
    MpegPs,
    Wav,
    Aiff,
    Ogg,
    Flac,
    Mp3,
    /// Raw ADTS AAC.
    Adts,
    /// Core Audio Format.
    Caf,
    /// Raw AC-3 or E-AC-3.
    Ac3,
    /// H.264 or HEVC Annex B elementary stream.
    AnnexB,
    /// A still image (or a numbered sequence of them).
    Png,
    Jpeg,
    Tiff,
    Dpx,
    Unknown,
}

impl ContainerKind {
    pub fn name(self) -> &'static str {
        match self {
            ContainerKind::Mp4 => "mp4",
            ContainerKind::Mov => "mov",
            ContainerKind::Matroska => "matroska",
            ContainerKind::WebM => "webm",
            ContainerKind::Mxf => "mxf",
            ContainerKind::MpegTs => "mpegts",
            ContainerKind::MpegPs => "mpeg",
            ContainerKind::Wav => "wav",
            ContainerKind::Aiff => "aiff",
            ContainerKind::Ogg => "ogg",
            ContainerKind::Flac => "flac",
            ContainerKind::Mp3 => "mp3",
            ContainerKind::Adts => "adts",
            ContainerKind::Caf => "caf",
            ContainerKind::Ac3 => "ac3",
            ContainerKind::AnnexB => "annexb",
            ContainerKind::Png => "png",
            ContainerKind::Jpeg => "jpeg",
            ContainerKind::Tiff => "tiff",
            ContainerKind::Dpx => "dpx",
            ContainerKind::Unknown => "unknown",
        }
    }
}

/// Identifies the container from the first bytes of `source`.
pub fn sniff(source: &dyn ByteSource) -> Result<ContainerKind> {
    let mut head = [0u8; 1024];
    let n = source.read_at(0, &mut head)?;
    let h = &head[..n];
    Ok(sniff_bytes(h, source))
}

fn sniff_bytes(h: &[u8], source: &dyn ByteSource) -> ContainerKind {
    use ContainerKind::*;
    if h.len() >= 12 && &h[4..8] == b"ftyp" {
        return if &h[8..12] == b"qt  " { Mov } else { Mp4 };
    }
    // QuickTime files may start straight at a top-level box.
    if h.len() >= 8 && [b"moov", b"mdat", b"wide", b"free", b"skip", b"pnot"].iter().any(|k| &h[4..8] == *k) {
        return Mov;
    }
    if h.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Matroska;
    }
    if h.starts_with(&[0x06, 0x0E, 0x2B, 0x34, 0x02, 0x05, 0x01, 0x01]) {
        return Mxf;
    }
    // RIFF, and RF64 / BW64 (EBU Tech 3306, ITU-R BS.2088) for files over 4 GB.
    if h.len() >= 12 && matches!(&h[..4], b"RIFF" | b"RF64" | b"BW64") && &h[8..12] == b"WAVE" {
        return Wav;
    }
    if h.len() >= 12 && &h[..4] == b"FORM" && (&h[8..12] == b"AIFF" || &h[8..12] == b"AIFC") {
        return Aiff;
    }
    if h.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Png;
    }
    if h.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Jpeg;
    }
    if h.starts_with(&[b'I', b'I', 42, 0]) || h.starts_with(&[b'M', b'M', 0, 42]) {
        return Tiff;
    }
    if h.starts_with(b"SDPX") || h.starts_with(b"XPDS") {
        return Dpx;
    }
    if h.len() >= 8 && &h[..4] == b"caff" && h[4..6] == [0, 1] {
        return Caf;
    }
    if h.starts_with(b"OggS") {
        return Ogg;
    }
    if h.starts_with(b"fLaC") {
        return Flac;
    }
    if h.starts_with(b"ID3") {
        // ID3v2 is mostly on MP3, sometimes on ADTS: look past the tag.
        let size = h.get(6..10).map_or(0, |b| b.iter().fold(0u64, |a, &b| (a << 7) | (b & 0x7F) as u64));
        let mut sync = [0u8; 7];
        let at = 10 + size + if h.get(5).is_some_and(|f| f & 0x10 != 0) { 10 } else { 0 };
        if source.read_at(at, &mut sync).unwrap_or(0) == 7 && crate::rawaudio::adts_header(&sync).is_some() {
            return Adts;
        }
        return Mp3;
    }
    if h.starts_with(&[0x00, 0x00, 0x01, 0xBA]) {
        return MpegPs;
    }
    if is_transport_stream(h, source) {
        return MpegTs;
    }
    if h.starts_with(&[0, 0, 0, 1]) || h.starts_with(&[0, 0, 1]) {
        return AnnexB;
    }
    // An AC-3 / E-AC-3 sync frame followed by another one.
    if let Some(a) = crate::ac3info::sync_frame(h) {
        let mut next = [0u8; 8];
        if source.read_at(a.raw.len as u64, &mut next).unwrap_or(0) == 8 && crate::ac3info::sync_frame(&next).is_some() {
            return Ac3;
        }
    }
    // An ADTS header (12 sync bits, layer 0) followed by another one.
    if let Some(a) = crate::rawaudio::adts_header(h)
        && h.get(a.len..).and_then(crate::rawaudio::adts_header).is_some_and(|b| b.key == a.key)
    {
        return Adts;
    }
    // An MP3 frame header: 11 sync bits, valid version and layer.
    if h.len() >= 4 && h[0] == 0xFF && h[1] & 0xE0 == 0xE0 && h[1] & 0x18 != 0x08 && h[1] & 0x06 != 0 {
        return Mp3;
    }
    Unknown
}

/// 0x47 sync bytes 188 (or 192 for M2TS, 204 with FEC) apart.
fn is_transport_stream(h: &[u8], source: &dyn ByteSource) -> bool {
    for (start, pitch) in [(0usize, 188usize), (4, 192), (0, 204)] {
        let mut ok = 0;
        for k in 0..4 {
            let at = (start + k * pitch) as u64;
            let mut b = [0u8; 1];
            let got = if (at as usize) < h.len() {
                b[0] = h[at as usize];
                1
            } else {
                source.read_at(at, &mut b).unwrap_or(0)
            };
            if got == 1 && b[0] == 0x47 {
                ok += 1;
            }
        }
        if ok == 4 {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use ketkino_core::MemorySource;

    fn kind(bytes: &[u8]) -> ContainerKind {
        sniff(&MemorySource(bytes.to_vec())).unwrap()
    }

    #[test]
    fn sniffs_by_content() {
        assert_eq!(kind(b"\0\0\0\x18ftypisom\0\0\0\0"), ContainerKind::Mp4);
        assert_eq!(kind(b"\0\0\0\x14ftypqt  \0\0\0\0"), ContainerKind::Mov);
        assert_eq!(kind(&[0x1A, 0x45, 0xDF, 0xA3, 0x9F]), ContainerKind::Matroska);
        assert_eq!(kind(b"RIFF\0\0\0\0WAVEfmt "), ContainerKind::Wav);
        assert_eq!(kind(b"RF64\xff\xff\xff\xffWAVEds64"), ContainerKind::Wav);
        assert_eq!(kind(b"BW64\xff\xff\xff\xffWAVEds64"), ContainerKind::Wav);
        assert_eq!(kind(&[0, 0, 0, 1, 0x67]), ContainerKind::AnnexB);
        assert_eq!(kind(b"hello"), ContainerKind::Unknown);
    }

    #[test]
    fn transport_stream_needs_repeated_sync() {
        let mut ts = vec![0u8; 188 * 5];
        for i in 0..5 {
            ts[i * 188] = 0x47;
        }
        assert_eq!(kind(&ts), ContainerKind::MpegTs);
        ts[188 * 2] = 0;
        assert_eq!(kind(&ts), ContainerKind::Unknown);
    }
}

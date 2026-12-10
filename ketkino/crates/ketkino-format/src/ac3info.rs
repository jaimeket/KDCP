//! AC-3 and E-AC-3 sync frame headers and bit stream information (ETSI TS 102 366 §4.4 and
//! Annex E): frame sizes for the raw demuxer, and what a stream says about itself (dialogue
//! level, matrix-encoded surround, dual mono, speaker layout).

use crate::Ac3Info;
use crate::rawaudio::RawHeader;

/// A big-endian bit reader over a byte slice.
struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(d: &'a [u8]) -> Self {
        Bits { d, pos: 0 }
    }
    fn skip(&mut self, n: usize) {
        self.pos += n;
    }
    fn read(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.d.get(self.pos / 8)?;
            v = (v << 1) | u32::from((byte >> (7 - self.pos % 8)) & 1);
            self.pos += 1;
        }
        Some(v)
    }
}

/// Words (16 bits) per AC-3 sync frame, by `frmsizecod / 2`, for 48, 44.1 and 32 kHz (Table 4.13;
/// at 44.1 kHz, odd codes add one word).
const AC3_WORDS: [[u16; 3]; 19] = [
    [64, 69, 96],
    [80, 87, 120],
    [96, 104, 144],
    [112, 121, 168],
    [128, 139, 192],
    [160, 174, 240],
    [192, 208, 288],
    [224, 243, 336],
    [256, 278, 384],
    [320, 348, 480],
    [384, 417, 576],
    [448, 487, 672],
    [512, 557, 768],
    [640, 696, 960],
    [768, 835, 1152],
    [896, 975, 1344],
    [1024, 1114, 1536],
    [1152, 1253, 1728],
    [1280, 1393, 1920],
];

/// Full-bandwidth channels by `acmod` (1+1, C, L R, L C R, L R S, L C R S, L R Ls Rs, L C R Ls Rs).
const CHANNELS: [u16; 8] = [2, 1, 2, 3, 3, 4, 4, 5];

/// E-AC-3 dependent substream (`strmtyp` 1; 0 and 2 are independent).
const DEPENDENT: u8 = 1;

/// A sync frame's header: its size and timing, and whether it starts a new packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SyncFrame {
    pub raw: RawHeader,
    /// E-AC-3 dependent substreams and further independent substreams join the packet of the
    /// independent substream 0 before them, so one packet holds the whole program.
    pub continues: bool,
}

fn sample_rate(fscod: u8, fscod2: u8) -> Option<u32> {
    match fscod {
        0 => Some(48000),
        1 => Some(44100),
        2 => Some(32000),
        3 => [24000, 22050, 16000].get(fscod2 as usize).copied(),
        _ => None,
    }
}

/// The header of the sync frame at the start of `h` (AC-3 for `bsid` ≤ 10, E-AC-3 for 11–16).
pub(crate) fn sync_frame(h: &[u8]) -> Option<SyncFrame> {
    if h.len() < 7 || h[0] != 0x0B || h[1] != 0x77 {
        return None;
    }
    let bsid = h[5] >> 3;
    if bsid <= 10 {
        let fscod = h[4] >> 6;
        let code = (h[4] & 0x3F) as usize;
        let words = *AC3_WORDS.get(code / 2)?.get(fscod as usize)? as usize + if fscod == 1 { code & 1 } else { 0 };
        let acmod = h[6] >> 5;
        let rate = sample_rate(fscod, 0).filter(|_| fscod < 3)?;
        // lfeon follows acmod after 0–4 optional bits.
        let skip = usize::from(acmod & 1 != 0 && acmod != 1) * 2 + usize::from(acmod & 4 != 0) * 2 + usize::from(acmod == 2) * 2;
        let mut b = Bits::new(&h[6..]);
        b.skip(3 + skip);
        let lfeon = b.read(1)? as u16;
        return Some(SyncFrame {
            raw: RawHeader { len: words * 2, samples: 1536, sample_rate: rate, channels: CHANNELS[acmod as usize] + lfeon, key: 0xAC30_0000 | rate }, // shared with E-AC-3: a 7.1 stream can be an AC-3 core plus E-AC-3 dependents
            continues: false,
        });
    }
    if bsid > 16 {
        return None;
    }
    let mut b = Bits::new(&h[2..]);
    let strmtyp = b.read(2)? as u8;
    let substreamid = b.read(3)? as u8;
    let len = (b.read(11)? as usize + 1) * 2;
    let fscod = b.read(2)? as u8;
    let (rate, blocks) = if fscod == 3 { (sample_rate(3, b.read(2)? as u8)?, 6) } else { (sample_rate(fscod, 0)?, [1u32, 2, 3, 6][b.read(2)? as usize]) };
    let acmod = b.read(3)? as usize;
    let lfeon = b.read(1)? as u16;
    if strmtyp > 2 {
        return None;
    }
    Some(SyncFrame {
        raw: RawHeader { len, samples: 256 * blocks, sample_rate: rate, channels: CHANNELS[acmod] + lfeon, key: 0xAC30_0000 | rate },
        continues: strmtyp == DEPENDENT || substreamid != 0,
    })
}

/// The speaker mask (WAVE bits) for an `acmod` and LFE flag; `None` for dual mono (two programs,
/// not two speakers). Ls/Rs are the side pair and a single surround is back centre, as FFmpeg
/// labels them (quad(side), 5.1(side), 3.0(back)).
pub fn ac3_mask(acmod: u8, lfeon: bool) -> Option<u32> {
    let base = match acmod {
        1 => 0x4,
        2 => 0x3,
        3 => 0x7,
        4 => 0x103,
        5 => 0x107,
        6 => 0x603,
        7 => 0x607,
        _ => return None,
    };
    Some(base | if lfeon { 0x8 } else { 0 })
}

/// What an AC-3 sync frame's bit stream information says (dialogue level, Lt/Rt, dual mono).
/// For E-AC-3, the dialogue level and dual mono only: its surround mode sits behind optional
/// mixing metadata.
pub fn ac3_info(frame: &[u8]) -> Option<Ac3Info> {
    if frame.len() < 8 || frame[0] != 0x0B || frame[1] != 0x77 {
        return None;
    }
    let bsid = frame[5] >> 3;
    let level = |d: u32| -(if d == 0 { 31 } else { d as i8 });
    if bsid <= 10 {
        let mut b = Bits::new(&frame[5..]);
        b.skip(8); // bsid, bsmod
        let acmod = b.read(3)? as u8;
        if acmod & 1 != 0 && acmod != 1 {
            b.skip(2);
        }
        if acmod & 4 != 0 {
            b.skip(2);
        }
        let dsurmod = if acmod == 2 { b.read(2)? } else { 0 };
        let lfeon = b.read(1)? == 1;
        let dialnorm = b.read(5)?;
        return Some(Ac3Info { dialnorm_db: level(dialnorm), matrix_surround: dsurmod == 2, dual_mono: acmod == 0, enhanced: false, acmod, lfeon });
    }
    let mut b = Bits::new(&frame[2..]);
    b.skip(2 + 3 + 11);
    b.skip(4); // fscod, then fscod2 or numblkscod
    let acmod = b.read(3)? as u8;
    let lfeon = b.read(1)? == 1;
    b.skip(5); // bsid
    let dialnorm = b.read(5)?;
    Some(Ac3Info { dialnorm_db: level(dialnorm), matrix_surround: false, dual_mono: acmod == 0, enhanced: true, acmod, lfeon })
}

/// E-AC-3 channel locations (`chanmap`, Table E.1.4; location 0 is the most significant bit).
const LOC_L: u16 = 1 << 15;
const LOC_C: u16 = 1 << 14;
const LOC_R: u16 = 1 << 13;
const LOC_LS_RS: u16 = (1 << 12) | (1 << 11);
const LOC_LC_RC: u16 = 1 << 10;
const LOC_LRS_RRS: u16 = 1 << 9;
const LOC_CS: u16 = 1 << 8;
const LOC_TS: u16 = 1 << 7;
const LOC_LFE: u16 = 1;
/// Locations that stand for a pair of channels.
const PAIRS: u16 = (1 << 10) | (1 << 9) | (1 << 6) | (1 << 5) | (1 << 4) | (1 << 2);

/// The channel locations of an independent stream's `acmod` and LFE flag.
fn acmod_locations(acmod: u8, lfeon: bool) -> u16 {
    let m = match acmod {
        0 | 2 => LOC_L | LOC_R,
        1 => LOC_C,
        3 => LOC_L | LOC_C | LOC_R,
        4 => LOC_L | LOC_R | LOC_CS,
        5 => LOC_L | LOC_C | LOC_R | LOC_CS,
        6 => LOC_L | LOC_R | LOC_LS_RS,
        _ => LOC_L | LOC_C | LOC_R | LOC_LS_RS,
    };
    m | if lfeon { LOC_LFE } else { 0 }
}

/// A dependent substream's `chanmap`, or its `acmod` locations when it has none.
fn dependent_locations(frame: &[u8]) -> Option<u16> {
    let mut b = Bits::new(&frame[2..]);
    b.skip(2 + 3 + 11);
    let fscod = b.read(2)?;
    b.skip(2);
    let _ = fscod;
    let acmod = b.read(3)? as u8;
    let lfeon = b.read(1)? == 1;
    b.skip(5 + 5); // bsid, dialnorm
    if b.read(1)? == 1 {
        b.skip(8); // compr
    }
    if acmod == 0 {
        b.skip(5);
        if b.read(1)? == 1 {
            b.skip(8);
        }
    }
    if b.read(1)? == 1 {
        return Some(b.read(16)? as u16);
    }
    Some(acmod_locations(acmod, lfeon))
}

/// Channels and speaker mask (WAVE bits) of a whole E-AC-3 program: an independent substream
/// with the dependent substreams after it in `packet`, whose locations add to or replace its
/// own. Ls/Rs are the sides, Lrs/Rrs the back pair (FFmpeg's 7.1).
pub(crate) fn program_layout(packet: &[u8]) -> Option<(u16, Option<u32>)> {
    let first = sync_frame(packet)?;
    let info = ac3_info(packet)?;
    let mut locs = acmod_locations(info.acmod, info.lfeon);
    let mut at = first.raw.len;
    while let Some(f) = packet.get(at..).and_then(sync_frame) {
        if f.continues {
            locs |= dependent_locations(&packet[at..])?;
        }
        at += f.raw.len;
    }
    let count = locs.count_ones() + (locs & PAIRS).count_ones();
    let mut mask = 0u32;
    let mut known = true;
    for (loc, bits) in
        [(LOC_L, 0x1), (LOC_R, 0x2), (LOC_C, 0x4), (LOC_LFE, 0x8), (LOC_LS_RS, 0x600), (LOC_LRS_RRS, 0x30), (LOC_LC_RC, 0xc0), (LOC_CS, 0x100), (LOC_TS, 0x800)]
    {
        if locs & loc != 0 {
            mask |= bits;
        }
    }
    let covered = LOC_L | LOC_R | LOC_C | LOC_LFE | LOC_LS_RS | LOC_LRS_RRS | LOC_LC_RC | LOC_CS | LOC_TS;
    if locs & !covered != 0 || info.dual_mono {
        known = false;
    }
    Some((count as u16, known.then_some(mask)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ac3_header_and_info() {
        // 48 kHz, 448 kbit/s (frmsizecod 30: 896 words), bsid 8, bsmod 0, acmod 7 (3/2),
        // cmixlev and surmixlev, lfeon 1, dialnorm 27.
        let mut f = vec![0x0B, 0x77, 0, 0, 30, 8 << 3];
        // acmod 111, cmixlev 00, surmixlev 00, lfeon 1, dialnorm 11011, then padding.
        // bits: 111 00 00 1 | 11011 000
        f.extend_from_slice(&[0b1110_0001, 0b1101_1000, 0, 0]);
        let s = sync_frame(&f).unwrap();
        assert_eq!((s.raw.len, s.raw.samples, s.raw.sample_rate, s.raw.channels), (1792, 1536, 48000, 6));
        let i = ac3_info(&f).unwrap();
        assert_eq!((i.dialnorm_db, i.matrix_surround, i.dual_mono, i.acmod, i.lfeon), (-27, false, false, 7, true));
        assert_eq!(ac3_mask(i.acmod, i.lfeon), Some(0x60f));
        // Stereo marked Lt/Rt: acmod 010, dsurmod 10, lfeon 0, dialnorm 31.
        let mut t = vec![0x0B, 0x77, 0, 0, 28, 8 << 3];
        t.extend_from_slice(&[0b0101_0011, 0b1110_0000, 0, 0]);
        let i = ac3_info(&t).unwrap();
        assert_eq!((i.dialnorm_db, i.matrix_surround, i.acmod), (-31, true, 2));
    }
}

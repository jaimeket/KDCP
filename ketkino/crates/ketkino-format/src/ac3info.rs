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

/// What an AC-3 or E-AC-3 sync frame's bit stream information says (dialogue level, Lt/Rt,
/// dual mono, and for E-AC-3 whether objects ride along).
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
        return Some(Ac3Info {
            dialnorm_db: level(dialnorm),
            matrix_surround: dsurmod == 2,
            dual_mono: acmod == 0,
            enhanced: false,
            acmod,
            lfeon,
            objects: false,
        });
    }
    let e = eac3_bsi(frame)?;
    Some(Ac3Info {
        dialnorm_db: level(e.dialnorm),
        matrix_surround: e.dsurmod == 2,
        dual_mono: e.acmod == 0,
        enhanced: true,
        acmod: e.acmod,
        lfeon: e.lfeon,
        objects: e.objects,
    })
}

/// The parts of an E-AC-3 bit stream information block (A/52 Annex E, E.2.2.2) we use.
struct Eac3Bsi {
    acmod: u8,
    lfeon: bool,
    dialnorm: u32,
    /// Lt/Rt (2) from the informational metadata; 0 when absent.
    dsurmod: u32,
    /// `flag_ec3_extension_type_a` in `addbsi`: joint object coding (JOC, ETSI TS 103 420),
    /// that is, object audio alongside the channel bed.
    objects: bool,
}

/// Reads an E-AC-3 header through `addbsi`, skipping the mixing metadata on the way.
fn eac3_bsi(frame: &[u8]) -> Option<Eac3Bsi> {
    let mut b = Bits::new(frame.get(2..)?);
    let strmtyp = b.read(2)?;
    b.skip(3 + 11); // substreamid, frmsiz
    let fscod = b.read(2)?;
    let numblkscod = if fscod == 3 {
        b.skip(2); // fscod2
        3
    } else {
        b.read(2)?
    };
    let blocks = [1, 2, 3, 6][numblkscod as usize];
    let acmod = b.read(3)? as u8;
    let lfeon = b.read(1)? == 1;
    b.skip(5); // bsid
    let dialnorm = b.read(5)?;
    let opt = |b: &mut Bits, n: usize| -> Option<()> {
        if b.read(1)? == 1 {
            b.skip(n);
        }
        Some(())
    };
    opt(&mut b, 8)?; // compr
    if acmod == 0 {
        b.skip(5); // dialnorm2
        opt(&mut b, 8)?; // compr2
    }
    if strmtyp == 1 {
        opt(&mut b, 16)?; // chanmap
    }
    if b.read(1)? == 1 {
        // mixmdate
        if acmod > 2 {
            b.skip(2); // dmixmod
        }
        if acmod & 1 != 0 && acmod > 2 {
            b.skip(6); // ltrtcmixlev, lorocmixlev
        }
        if acmod & 4 != 0 {
            b.skip(6); // ltrtsurmixlev, lorosurmixlev
        }
        if lfeon {
            opt(&mut b, 5)?; // lfemixlevcod
        }
        if strmtyp == 0 {
            opt(&mut b, 6)?; // pgmscl
            if acmod == 0 {
                opt(&mut b, 6)?; // pgmscl2
            }
            opt(&mut b, 6)?; // extpgmscl
            match b.read(2)? {
                1 => b.skip(5), // premixcmpsel, drcsrc, premixcmpscl
                2 => b.skip(12),
                3 => {
                    let len = b.read(5)? as usize;
                    b.skip((len + 2) * 8);
                }
                _ => {}
            }
            if acmod < 2 {
                opt(&mut b, 14)?; // panmean, paninfo
                if acmod == 0 {
                    opt(&mut b, 14)?; // panmean2, paninfo2
                }
            }
            if b.read(1)? == 1 {
                // frmmixcfginfoe
                if numblkscod == 0 {
                    b.skip(5);
                } else {
                    for _ in 0..blocks {
                        opt(&mut b, 5)?;
                    }
                }
            }
        }
    }
    let mut dsurmod = 0;
    if b.read(1)? == 1 {
        // infomdate
        b.skip(3 + 1 + 1); // bsmod, copyrightb, origbs
        if acmod == 2 {
            dsurmod = b.read(2)?;
            b.skip(2); // dheadphonmod
        }
        if acmod >= 6 {
            b.skip(2); // dsurexmod
        }
        opt(&mut b, 8)?; // mixlevel, roomtyp, adconvtyp
        if acmod == 0 {
            opt(&mut b, 8)?;
        }
        if fscod < 3 {
            b.skip(1); // sourcefscod
        }
    }
    if strmtyp == 0 && numblkscod != 3 {
        b.skip(1); // convsync
    }
    if strmtyp == 2 {
        let blkid = numblkscod == 3 || b.read(1)? == 1;
        if blkid {
            b.skip(6); // frmsizecod
        }
    }
    let mut objects = false;
    if b.read(1)? == 1 {
        // addbsie: addbsil, then addbsi; its first byte's last bit is flag_ec3_extension_type_a.
        b.skip(6);
        objects = b.read(8)? & 1 == 1;
    }
    Some(Eac3Bsi { acmod, lfeon, dialnorm, dsurmod, objects })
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

/// What one access unit (an AC-3 frame, or an E-AC-3 independent frame with its dependents)
/// says about the stream.
pub(crate) struct Program {
    /// E-AC-3 when the program is, or when dependent substreams extend an AC-3 core (7.1).
    pub enhanced: bool,
    pub channels: u16,
    pub mask: Option<u32>,
    pub info: Ac3Info,
}

pub(crate) fn program(packet: &[u8]) -> Option<Program> {
    let mut info = ac3_info(packet)?;
    let core = sync_frame(packet)?.raw.len;
    let enhanced = info.enhanced || packet.len() > core;
    info.enhanced = enhanced;
    let (channels, mask) = if enhanced {
        program_layout(packet)?
    } else {
        let mask = ac3_mask(info.acmod, info.lfeon);
        let channels = if info.dual_mono { 2 } else { [2u16, 1, 2, 3, 3, 4, 4, 5][info.acmod as usize & 7] + info.lfeon as u16 };
        (channels, mask)
    };
    Some(Program { enhanced, channels, mask, info })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes bits most significant first.
    #[derive(Default)]
    struct Writer {
        bits: Vec<bool>,
    }

    impl Writer {
        fn put(&mut self, n: usize, v: u32) -> &mut Self {
            self.bits.extend((0..n).rev().map(|i| v >> i & 1 == 1));
            self
        }
        fn bytes(&self) -> Vec<u8> {
            self.bits.chunks(8).map(|c| c.iter().enumerate().fold(0u8, |a, (i, &b)| a | (u8::from(b) << (7 - i)))).collect()
        }
    }

    /// An E-AC-3 header: independent, 48 kHz, 6 blocks, with mixing and informational metadata
    /// and `addbsi`.
    fn eac3(acmod: u32, dsurmod: u32, extension_a: bool) -> Vec<u8> {
        let mut w = Writer::default();
        w.put(16, 0x0B77).put(2, 0).put(3, 0).put(11, 511).put(2, 0).put(2, 3);
        w.put(3, acmod).put(1, 1).put(5, 16).put(5, 27).put(1, 1).put(8, 0x55); // lfeon, bsid, dialnorm, compr
        // mixmdate: dmixmod etc. by acmod, lfemixlevcod, pgmscl, no extpgmscl, mixdef 3 (2 bytes),
        // frmmixcfginfo: per block (6), only the second has blkmixcfginfo.
        w.put(1, 1);
        if acmod > 2 {
            w.put(2, 1);
        }
        if acmod & 1 != 0 && acmod > 2 {
            w.put(6, 0);
        }
        if acmod & 4 != 0 {
            w.put(6, 0);
        }
        w.put(1, 1).put(5, 10).put(1, 1).put(6, 3).put(1, 0).put(2, 3).put(5, 0).put(16, 0xFFFF).put(1, 1);
        w.put(1, 0).put(1, 1).put(5, 2).put(4, 0);
        // infomdate
        w.put(1, 1).put(3, 0).put(1, 0).put(1, 1);
        if acmod == 2 {
            w.put(2, dsurmod).put(2, 0);
        }
        if acmod >= 6 {
            w.put(2, 0);
        }
        w.put(1, 1).put(8, 0xAA).put(1, 0); // audprodi, sourcefscod
        // addbsie, addbsil 1, flag_ec3_extension_type_a, complexity_index_type_a
        w.put(1, 1).put(6, 1).put(7, 0).put(1, u32::from(extension_a)).put(8, 16);
        let mut out = w.bytes();
        out.resize(1024, 0);
        out
    }

    #[test]
    fn eac3_objects_and_matrix_surround() {
        let i = ac3_info(&eac3(7, 0, true)).unwrap();
        assert!(i.enhanced && i.objects && i.lfeon && !i.matrix_surround, "{i:?}");
        assert_eq!((i.acmod, i.dialnorm_db), (7, -27));
        assert!(!ac3_info(&eac3(7, 0, false)).unwrap().objects);
        let i = ac3_info(&eac3(2, 2, false)).unwrap();
        assert!(i.matrix_surround && !i.objects, "{i:?}");
    }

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

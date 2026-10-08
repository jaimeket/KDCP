//! SMPTE ST 429-6 track file encryption: AES-128-CBC essence encryption and the HMAC-SHA1
//! message integrity code (MIC), with the MIC key derived from the content key using the
//! FIPS 186-2 pseudo-random function (as specified by SMPTE and implemented by asdcplib).

use aes::Aes128;
use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use hmac::{Hmac, Mac};
use kdcp_core::Uuid;

/// Plaintext check value, encrypted as the first block of every frame.
pub const CHECK_VALUE: &[u8; 16] = b"CHUKCHUKCHUKCHUK";
const BLOCK: usize = 16;

/// A track file's AES-128 content key and its ID (the ID is what KDMs reference).
#[derive(Clone, PartialEq, Eq)]
pub struct ContentKey {
    pub id: Uuid,
    pub key: [u8; 16],
}

impl std::fmt::Debug for ContentKey {
    // Never print key material.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContentKey")
            .field("id", &self.id)
            .field("key", &"<redacted>")
            .finish()
    }
}

impl ContentKey {
    /// A fresh random key with a random key ID.
    pub fn generate() -> Self {
        ContentKey {
            id: Uuid::new_v4(),
            key: rand::random(),
        }
    }
}

/// Size of the encrypted source value for a frame of `len` bytes with `plaintext_offset`.
pub fn encrypted_len(len: usize, plaintext_offset: usize) -> usize {
    let ct = len - plaintext_offset;
    BLOCK + BLOCK + plaintext_offset + (ct / BLOCK + 1) * BLOCK
}

/// Encrypts one frame: IV, encrypted check value, optional plaintext prefix, then the rest
/// encrypted with CBC, padded with bytes 0, 1, 2, … (always at least one padding byte).
pub fn encrypt_frame(
    plain: &[u8],
    key: &[u8; 16],
    iv: [u8; 16],
    plaintext_offset: usize,
) -> Vec<u8> {
    let cipher = Aes128::new(&Array::from(*key));
    let mut out = Vec::with_capacity(encrypted_len(plain.len(), plaintext_offset));
    out.extend_from_slice(&iv);
    let mut prev = iv;
    let mut cbc = |block: &[u8; 16], out: &mut Vec<u8>| {
        let mut b = [0u8; 16];
        for i in 0..BLOCK {
            b[i] = block[i] ^ prev[i];
        }
        let mut arr = Array::from(b);
        cipher.encrypt_block(&mut arr);
        prev = arr.into();
        out.extend_from_slice(&prev);
    };
    cbc(CHECK_VALUE, &mut out);
    out.extend_from_slice(&plain[..plaintext_offset]);
    let ct = &plain[plaintext_offset..];
    let (blocks, rest) = ct.as_chunks::<BLOCK>();
    for b in blocks {
        cbc(b, &mut out);
    }
    let mut last = [0u8; 16];
    last[..rest.len()].copy_from_slice(rest);
    for (i, byte) in last.iter_mut().enumerate().skip(rest.len()) {
        *byte = (i - rest.len()) as u8;
    }
    cbc(&last, &mut out);
    out
}

/// Decrypts an encrypted source value. `source_len` is the original frame length.
/// Returns `None` if the check value doesn't match (wrong key).
pub fn decrypt_frame(
    esv: &[u8],
    key: &[u8; 16],
    plaintext_offset: usize,
    source_len: usize,
) -> Option<Vec<u8>> {
    if esv.len() != encrypted_len(source_len, plaintext_offset) {
        return None;
    }
    let cipher = Aes128::new(&Array::from(*key));
    let mut prev: [u8; 16] = esv[..BLOCK].try_into().ok()?;
    let mut decrypt = |block: &[u8]| -> [u8; 16] {
        let mut arr = Array::from(<[u8; 16]>::try_from(block).expect("16-byte block"));
        cipher.decrypt_block(&mut arr);
        let mut out: [u8; 16] = arr.into();
        for i in 0..BLOCK {
            out[i] ^= prev[i];
        }
        prev = block.try_into().expect("16-byte block");
        out
    };
    if &decrypt(&esv[BLOCK..2 * BLOCK]) != CHECK_VALUE {
        return None;
    }
    let mut out = Vec::with_capacity(source_len);
    out.extend_from_slice(&esv[2 * BLOCK..2 * BLOCK + plaintext_offset]);
    for block in esv[2 * BLOCK + plaintext_offset..]
        .as_chunks::<BLOCK>()
        .0
        .iter()
    {
        out.extend_from_slice(&decrypt(block));
    }
    out.truncate(source_len);
    Some(out)
}

/// The MIC key: x1 of the FIPS 186-2 PRF seeded with the content key (ST 430-6 §7.10).
pub fn mic_key(content_key: &[u8; 16]) -> [u8; 16] {
    // b = 160 bits (the 128-bit key is padded up to the SHA-1 output size).
    const B: usize = 20;
    let mut xkey = [0u8; 64];
    xkey[..16].copy_from_slice(content_key);

    let x0 = sha1_compress_block(&xkey);
    // XKEY = (1 + XKEY + x0) mod 2^b, on the first b bits of XKEY as a big-endian integer.
    let mut carry = 1u16;
    for i in (0..B).rev() {
        let sum = xkey[i] as u16 + x0[i] as u16 + carry;
        xkey[i] = sum as u8;
        carry = sum >> 8;
    }
    let x1 = sha1_compress_block(&xkey);
    x1[..16].try_into().expect("20-byte digest")
}

/// MIC over the encrypted source value and the integrity pack header (track file ID and
/// 1-based frame sequence number), exactly as written in the triplet.
pub fn mic(mic_key: &[u8; 16], esv: &[u8], track_file_id: Uuid, sequence: u64) -> [u8; 20] {
    let mut mac = <Hmac<sha1::Sha1>>::new_from_slice(mic_key).expect("HMAC accepts any key size");
    mac.update(esv);
    mac.update(&integrity_pack_header(track_file_id, sequence));
    mac.finalize().into_bytes().into()
}

/// BER(16) TrackFileID BER(8) SequenceNumber BER(20) — the integrity pack up to the MIC value.
pub fn integrity_pack_header(track_file_id: Uuid, sequence: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(4 + 16 + 4 + 8 + 4);
    v.extend_from_slice(&[0x83, 0, 0, 16]);
    v.extend_from_slice(track_file_id.as_bytes());
    v.extend_from_slice(&[0x83, 0, 0, 8]);
    v.extend_from_slice(&sequence.to_be_bytes());
    v.extend_from_slice(&[0x83, 0, 0, 20]);
    v
}

/// SHA-1's compression function applied to one 64-byte block with the standard initial
/// state, with no padding: the "G" function of FIPS 186-2 Appendix 3.3.
fn sha1_compress_block(block: &[u8; 64]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let mut w = [0u32; 80];
    for (i, c) in block.as_chunks::<4>().0.iter().enumerate() {
        w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
    }
    for i in 16..80 {
        w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = h;
    for (i, wi) in w.iter().enumerate() {
        let (f, k) = match i {
            0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
            20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
            _ => (b ^ c ^ d, 0xCA62_C1D6),
        };
        let t = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(*wi);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = t;
    }
    for (hi, v) in h.iter_mut().zip([a, b, c, d, e]) {
        *hi = hi.wrapping_add(v);
    }
    let mut out = [0u8; 20];
    for (o, hi) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        o.copy_from_slice(&hi.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compression_matches_sha1_of_abc() {
        // "abc" padded to one block: the compression output is SHA-1("abc").
        let mut block = [0u8; 64];
        block[..3].copy_from_slice(b"abc");
        block[3] = 0x80;
        block[63] = 24;
        let out = sha1_compress_block(&block);
        assert_eq!(hex(&out), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn encrypt_decrypt_round_trip_all_lengths() {
        let key = [7u8; 16];
        for len in [1usize, 15, 16, 17, 31, 32, 1000] {
            for pto in [0usize, len.min(5)] {
                let plain: Vec<u8> = (0..len).map(|i| i as u8).collect();
                let esv = encrypt_frame(&plain, &key, [9; 16], pto);
                assert_eq!(esv.len(), encrypted_len(len, pto), "len {len}");
                assert_eq!(
                    decrypt_frame(&esv, &key, pto, len).as_deref(),
                    Some(&plain[..])
                );
                assert_eq!(
                    decrypt_frame(&esv, &[8; 16], pto, len),
                    None,
                    "wrong key detected"
                );
            }
        }
    }

    #[test]
    fn padding_is_counting_bytes() {
        // 13 575-byte frame (from the asdcplib reference): ESV is 13 616 bytes.
        assert_eq!(encrypted_len(13_575, 0), 13_616);
        assert_eq!(
            encrypted_len(32, 0),
            16 + 16 + 48,
            "full block of padding when aligned"
        );
    }

    /// Known answer from asdcplib (see `testdata/mxf/README.md`).
    #[test]
    fn matches_asdcplib_decryption_and_mic() {
        let esv = include_bytes!("../../../testdata/mxf/asdcplib_encrypted_frame0.esv");
        let key: [u8; 16] = std::array::from_fn(|i| (i as u8) * 0x11);
        let plain = decrypt_frame(esv, &key, 0, 13_575).expect("check value matches");
        assert_eq!(
            &plain[..4],
            &[0xff, 0x4f, 0xff, 0x51],
            "a JPEG2000 codestream"
        );
        let track_file = Uuid::parse_str("44444444-4444-4444-8444-444444444444").unwrap();
        let value = mic(&mic_key(&key), esv, track_file, 1);
        assert_eq!(hex(&value), "58dd517e5b7b5a7aeee12b657e8d8261096fbb1c");
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
}

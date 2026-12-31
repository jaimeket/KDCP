//! Pure-Rust JPEG2000 main-header parser and DCI conformance check.
//!
//! Reads the SIZ and COD markers and checks them against the DCI profile, so every encoded
//! frame can be verified without a second decoder (plan Phase 1; reused by the DCP verifier).

use crate::{Error, J2kParams, Profile, Result};

/// The header fields that matter for DCI conformance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodestreamInfo {
    pub rsiz: u16,
    pub width: u32,
    pub height: u32,
    pub components: u16,
    /// Bit depth of each component (12 for DCI).
    pub precision: Vec<u8>,
    pub signed: Vec<bool>,
    /// Sub-sampling of each component, (across, down).
    pub subsampling: Vec<(u8, u8)>,
    pub tiles_x: u32,
    pub tiles_y: u32,
    /// 0 LRCP, 1 RLCP, 2 RPCL, 3 PCRL, 4 CPRL.
    pub progression: u8,
    pub layers: u16,
    pub mct: bool,
    pub decomposition_levels: u8,
    pub codeblock_width: u32,
    pub codeblock_height: u32,
    /// Code-block style (SPcod): mode switches such as arithmetic-coding bypass.
    pub codeblock_style: u8,
    /// True for the irreversible 9/7 wavelet.
    pub irreversible: bool,
    /// QCD guard bits (Bv2.1: 1 for 2K, 2 for 4K).
    pub guard_bits: u8,
    pub size_bytes: usize,
}

const SOC: u16 = 0xFF4F;
const SIZ: u16 = 0xFF51;
const COD: u16 = 0xFF52;
const QCD: u16 = 0xFF5C;
const SOT: u16 = 0xFF90;

pub fn parse(cs: &[u8]) -> Result<CodestreamInfo> {
    let bad = |m: &str| Error::BadCodestream(m.to_string());
    let u16_at = |i: usize| -> Result<u16> {
        cs.get(i..i + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]))
            .ok_or_else(|| bad("truncated"))
    };
    let u32_at = |i: usize| -> Result<u32> {
        cs.get(i..i + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or_else(|| bad("truncated"))
    };
    if u16_at(0)? != SOC {
        return Err(bad("missing SOC marker"));
    }

    let mut siz = None;
    let mut cod = None;
    let mut qcd = None;
    let mut pos = 2;
    loop {
        let marker = u16_at(pos)?;
        if marker == SOT {
            break;
        }
        let len = u16_at(pos + 2)? as usize;
        let body = pos + 4;
        match marker {
            SIZ => siz = Some(body),
            COD => cod = Some(body),
            QCD => qcd = Some(body),
            _ => {}
        }
        pos += 2 + len;
    }
    let s = siz.ok_or_else(|| bad("no SIZ marker"))?;
    let c = cod.ok_or_else(|| bad("no COD marker"))?;

    // SIZ: Rsiz, Xsiz, Ysiz, XOsiz, YOsiz, XTsiz, YTsiz, XTOsiz, YTOsiz, Csiz, then Ssiz…
    let (width, height) = (
        u32_at(s + 2)? - u32_at(s + 10)?,
        u32_at(s + 6)? - u32_at(s + 14)?,
    );
    let (tile_w, tile_h) = (u32_at(s + 18)?, u32_at(s + 22)?);
    let components = u16_at(s + 34)?;
    let mut precision = Vec::new();
    let mut signed = Vec::new();
    let mut subsampling = Vec::new();
    for i in 0..components as usize {
        let ssiz = *cs.get(s + 36 + i * 3).ok_or_else(|| bad("truncated SIZ"))?;
        precision.push((ssiz & 0x7F) + 1);
        signed.push(ssiz & 0x80 != 0);
        let step = |n: usize| cs.get(s + 36 + i * 3 + n).copied();
        subsampling.push((
            step(1).ok_or_else(|| bad("truncated SIZ"))?,
            step(2).ok_or_else(|| bad("truncated SIZ"))?,
        ));
    }

    // COD: Scod, then SGcod (progression, layers, MCT), then SPcod (levels, xcb, ycb, style, wavelet).
    let byte = |i: usize| cs.get(i).copied().ok_or_else(|| bad("truncated COD"));
    Ok(CodestreamInfo {
        rsiz: u16_at(s)?,
        width,
        height,
        components,
        precision,
        signed,
        subsampling,
        tiles_x: width.div_ceil(tile_w.max(1)),
        tiles_y: height.div_ceil(tile_h.max(1)),
        progression: byte(c + 1)?,
        layers: u16_at(c + 2)?,
        mct: byte(c + 4)? != 0,
        decomposition_levels: byte(c + 5)?,
        codeblock_width: 1 << (byte(c + 6)? + 2),
        codeblock_height: 1 << (byte(c + 7)? + 2),
        codeblock_style: byte(c + 8)?,
        irreversible: byte(c + 9)? == 0,
        guard_bits: byte(qcd.ok_or_else(|| bad("no QCD marker"))?)? >> 5,
        size_bytes: cs.len(),
    })
}

/// Lists every way `info` breaks the DCI profile for `params`. Empty means conformant.
pub fn dci_violations(info: &CodestreamInfo, params: &J2kParams) -> Vec<String> {
    let mut v = Vec::new();
    let profile = params.profile;
    if info.rsiz != profile.rsiz() {
        v.push(format!("Rsiz {} (expected {})", info.rsiz, profile.rsiz()));
    }
    let (max_w, max_h) = profile.max_size();
    if info.width > max_w || info.height > max_h {
        v.push(format!(
            "{}×{} exceeds {max_w}×{max_h}",
            info.width, info.height
        ));
    }
    if info.components != 3 {
        v.push(format!("{} components (expected 3)", info.components));
    }
    if info.precision.iter().any(|&p| p != 12) || info.signed.iter().any(|&s| s) {
        v.push(format!(
            "components must be unsigned 12-bit, got {:?}",
            info.precision
        ));
    }
    if (info.tiles_x, info.tiles_y) != (1, 1) {
        v.push(format!(
            "{}×{} tiles (expected a single tile)",
            info.tiles_x, info.tiles_y
        ));
    }
    if info.progression != 4 {
        v.push(format!(
            "progression order {} (expected CPRL = 4)",
            info.progression
        ));
    }
    if info.layers != 1 {
        v.push(format!("{} quality layers (expected 1)", info.layers));
    }
    if !info.mct {
        // DCI profile: the irreversible component transform is applied to X'Y'Z' (libdcp's
        // verifier rejects MCT = 0).
        v.push("multiple-component transform flag must be 1".into());
    }
    let levels_ok = match profile {
        Profile::Cinema2K => (1..=5).contains(&info.decomposition_levels),
        Profile::Cinema4K => (1..=6).contains(&info.decomposition_levels),
    };
    if !levels_ok {
        v.push(format!(
            "{} decomposition levels",
            info.decomposition_levels
        ));
    }
    if (info.codeblock_width, info.codeblock_height) != (32, 32) {
        v.push(format!(
            "code blocks {}×{} (expected 32×32)",
            info.codeblock_width, info.codeblock_height
        ));
    }
    if !info.irreversible {
        v.push("wavelet must be the irreversible 9/7".into());
    }
    // The cinema profiles allow no mode switch (no bypass, reset, termination, …).
    if info.codeblock_style != 0 {
        v.push(format!(
            "code-block style {:#04x} (DCI requires 0: no mode switches)",
            info.codeblock_style
        ));
    }
    if info.size_bytes > params.max_codestream_bytes() {
        v.push(format!(
            "{} bytes exceeds the {} byte budget",
            info.size_bytes,
            params.max_codestream_bytes()
        ));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_codestreams() {
        assert!(parse(b"").is_err());
        assert!(parse(b"\x89PNG\r\n").is_err());
        assert!(parse(&[0xFF, 0x4F, 0xFF, 0x51]).is_err(), "truncated SIZ");
    }
}

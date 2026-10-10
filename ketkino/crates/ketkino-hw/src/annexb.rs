//! Helpers for NAL unit streams.

/// Splits a length-prefixed buffer into NAL units; `None` if the lengths don't add up.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn nal_units(data: &[u8], length_size: usize) -> Option<Vec<&[u8]>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let len_bytes = data.get(i..i + length_size)?;
        let len = len_bytes.iter().fold(0usize, |a, &b| a << 8 | b as usize);
        i += length_size;
        out.push(data.get(i..i.checked_add(len)?)?);
        i += len;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::nal_units;

    #[test]
    fn splits_length_prefixed_nals() {
        let d = [0, 0, 0, 2, 0x65, 1, 0, 0, 0, 1, 0x41];
        assert_eq!(nal_units(&d, 4).unwrap(), vec![&[0x65u8, 1][..], &[0x41][..]]);
        assert!(nal_units(&d[..9], 4).is_none());
        assert_eq!(nal_units(&[], 4).unwrap().len(), 0);
    }
}

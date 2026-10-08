# kdcp-mxf

Clean-room MXF writer and reader for SMPTE DCP track files (ST 429-3/4/6, ST 377-1, ST 382).

## How the layout was derived and verified

Behaviour matches **asdcplib 2.13.3** (BSD licence; the reference implementation used by most DCP
tools). The method:

1. Wrap known frames with `asdcp-wrap -L` and dump them with `klvwalk -r`.
2. Implement each partition, primer entry, set, property order and value from those dumps and
   the SMPTE structure.
3. Compare our output for the same frames. `crates/kdcp-testkit/tests/mxf_oracle.rs` checks
   automatically that:
   - the file size is identical,
   - the `klvwalk` structure is identical (except IDs, dates and product strings),
   - `asdcp-unwrap` returns byte-identical frames,
   - `asdcp-unwrap -k … -m` decrypts our encrypted files while verifying every MIC.

The encryption maths was read from asdcplib's source (BSD, compatible with our MIT licence): the
check value, padding, IV handling, FIPS 186-2 MIC key derivation, and the integrity pack.
`crypto::tests::matches_asdcplib_decryption_and_mic` is a known-answer test against a frame
encrypted by asdcplib (`testdata/mxf/`).

## Layout of a file we write

| Offset | Content |
|---|---|
| 0 | Closed-complete header partition, primer, header metadata, fill; exactly 16 384 bytes |
| 16 384 | Closed-complete body partition (BodySID 1), then one KLV / encrypted triplet per edit unit |
| footer | Complete footer partition, index table segment(s) (IndexSID 129), random index pack |

Pictures use a VBE index (one entry per frame, segments of up to 4096 entries). Sound uses a
CBE index (constant edit-unit size).

## Not yet implemented

- Interop (MXF Interop labels).
- Timed-text (subtitle) track files (ST 429-5): Phase 3, with `kdcp-subs`.
- Stereoscopic (ST 429-10): Phase 7.
- MCA audio labels (Bv2.1).

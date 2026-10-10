# Vendored FilmCraft crates

Source: https://github.com/storytold/filmcraft (MIT OR Apache-2.0), commit `7b6c134`
(copied from `~/.local/kdcp-tools/src/filmcraft`). Taken under the MIT option; see `LICENSE-MIT`,
`LICENSE-APACHE` and `NOTICE` in this directory.

Crates are in `vendor/filmcraft-<name>/`: bitstream, frame, color, time, isobmff, matroska, mxf,
mpegts, ogg, h264, hevc, av1, vp9, prores, dnx, mpeg2v, aac, opus, ac3, h264enc, testkit.
Not vendored yet: apv, codecs, media, platform (reference only), gpu.

Edits to vendored code are marked `// ketkino:`. Adapters live in `crates/`, not here.

## Sync log
| Date | Upstream | Notes |
|---|---|---|
| 2026-10-10 | `7b6c134` | Initial copy, unmodified |

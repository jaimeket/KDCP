# Attribution

Ketkino is MIT-licensed (see `LICENSE`).

## FilmCraft
`vendor/filmcraft-*` are copied from FilmCraft (https://github.com/storytold/filmcraft),
Copyright (c) 2026 ArtCraft Team and the FilmCraft contributors, used under its MIT licence
(`vendor/LICENSE-MIT`). Upstream is dual MIT OR Apache-2.0; the crates' `Cargo.toml` inherit this
workspace's `license = "MIT"`. Pinned commit: see `vendor/UPSTREAM.md`.

## FFmpeg
No FFmpeg code is used. FFmpeg/ffprobe are test oracles only and are never linked (ketkino.md §3).

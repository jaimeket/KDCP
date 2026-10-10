#!/bin/sh
# Ketkino's checks (ketkino.md §0 rule 5). Run from anywhere. KETKINO_REQUIRE_ORACLES=1 makes
# missing ffmpeg/ffprobe a failure instead of a skip.
set -eu
cd "$(dirname "$0")/.."
export FILMCRAFT_FFMPEG="${FILMCRAFT_FFMPEG:-$(command -v ffmpeg || echo /opt/homebrew/bin/ffmpeg)}"
export FILMCRAFT_FFPROBE="${FILMCRAFT_FFPROBE:-$(command -v ffprobe || echo /opt/homebrew/bin/ffprobe)}"
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Developing KDCP

[← KDCP](../../README.md)

The design and progress log are in [plan.md](../../plan/plan.md), and the JPEG2000 encoder's working log
is in [GPUa.md](../../plan/GPUa.md).

## Requirements

- Rust **1.88** or later (stable; edition 2024). `rust-toolchain.toml` pins the stable channel
  with `rustfmt` and `clippy`.
- Xcode Command Line Tools (for the Apple frameworks: VideoToolbox, AudioToolbox, Metal).
- Native arm64 Homebrew in `/opt/homebrew` for `pkg-config` (see `.cargo/config.toml`).

## Test tools (optional)

Tests that need a tool skip themselves when it is missing.

| Tool | Used for | Where KDCP looks |
|---|---|---|
| `ffmpeg`, `ffprobe` | Generating test media and as a decode oracle (never linked into the app) | `KDCP_FFMPEG`, `/opt/homebrew/bin` |
| `opj_decompress` | JPEG2000 decode oracle | `KDCP_OPJ_DECOMPRESS`, `/opt/homebrew/bin` |
| asdcplib (`asdcp-info`, `asdcp-wrap`, `klvwalk`, …) | MXF oracle | `~/.local/kdcp-tools/bin` |
| ClairMeta (wrapped as `kdcp-clairmeta`) | DCP checker | `~/.local/kdcp-tools/bin` |
| DCP-o-matic 2 Verifier (`dcpomatic2_verify_cli`) | libdcp's `dcpverify` | `/Applications/DCP-o-matic 2 Verifier.app` |
| `xmlsec1` | Signature oracle | `/opt/homebrew/bin` |
| Ketkino corpus | Sound and media format tests | `KETKINO_CORPUS`, `~/.local/kdcp-tools/ketkino-corpus` |

## Build and run

Get the code with the Ketkino submodule:

```bash
git clone --recursive https://github.com/jaimeket/KDCP.git
cd KDCP/src
```

All commands run from the `src/` folder.

```bash
cargo run --release -p kdcp          # open the app
cargo run --release -p kdcp -- help  # the command-line tool
cargo xtask ci                       # fmt check, clippy -D warnings, tests
cargo xtask package                  # dist/KDCP.app and dist/KDCP-<version>-aarch64.dmg
```

The screenshots in the documentation are rendered offscreen from the real app by a UI test, so they can
be remade after a UI change:
```bash
KDCP_SCREENSHOT=out.png KDCP_SCREENSHOT_PROJECT=<project folder> \
  KDCP_SCREENSHOT_CLICK="clip.mov   movie,Audio" \
  cargo test --release -p kdcp --test ui -- --ignored --exact screenshot
```
`KDCP_SCREENSHOT_DCP=<folder>` opens a DCP in the Player, and `KDCP_SCREENSHOT_MODE=batch|kdm`
switches mode.

`cargo xtask package` builds an ad-hoc-signed arm64 `KDCP.app` and a `.dmg`, and offers to link
`kdcp` into `/usr/local/bin`. Inside the bundle the binary is `KDCP.app/Contents/MacOS/kdcp`:
with no arguments it opens the app; with a subcommand it runs headless.

## Layout

Everything is under `src/` except Ketkino, the plans and the brand originals.
- `src/crates/`: the libraries:
  - the image, sound, JPEG2000, MXF, DCP, crypto, KDM, subtitles, project, pipeline, engine
    and playback crates;
  - the UI shell, and one crate per app mode.
- `src/apps/kdcp/`: the single `kdcp` binary (the app by default, the command-line tool with
  subcommands).
- `ketkino/`: Ketkino, the media engine (its own workspace), a git submodule of the shared
  [Ketkino](https://github.com/jaimeket/Ketkino) repository. Clone KDCP with
  `git clone --recursive`, or run `git submodule update --init` in an existing checkout.
- `src/assets/`: brand files, fonts and icons (the originals are in `image/`).
- `src/xtask/`: developer tasks (`ci`, `package`, `icons`).
- `src/docs/`: the feature guide, benchmarks, comparison and this file.
- `src/docs/charts/`: the benchmark charts, drawn by `python3 src/scripts/benchmark_charts.py`.
- `src/docs/screenshots/`: the images in the documentation.
- `plan/`: `plan.md` (the KDCP plan and progress log) and `GPUa.md` (the encoder's working log).

## Roadmap

The plan is in [plan.md](../../plan/plan.md) §8.

**Left to match easyDCP Creator+:**
- **HDR in IMF** (PQ and HLG, with mastering metadata).
- **A VP9 encoder for sign language video:** still an open question. The track itself is built,
  from a VP9 file.

Of what Creator+ has, KDCP then still lacks DTS:X aux data, CCAP, frame rates up to 120 fps
and entropy coding on the GPU.

**DaVinci Resolve plugin**
- Make a DCP straight from Resolve's Deliver page, with no intermediate file. A prototype comes first,
  to confirm what Resolve allows; it may need Resolve Studio.

**Other platforms**
- A universal (Intel + Apple Silicon) `KDCP.app`.
- Windows and Linux builds, and CI for each.

**Later, not ordered**
- **Distribution:**
  - Developer ID signing and notarization;
  - Finder "Open With" on a running app;
  - rendering in the background with the window hidden;
  - auto-update;
  - Spanish and English UI;
  - Edit-menu clipboard items.
- **Encoding:**
  - GPU entropy coding on larger Apple GPUs (Pro/Max/Ultra);
  - networked render nodes (`kdcp engine serve`);
  - calibrating the presets on more footage;
  - a bit-rate presets row;
  - an optional grok plugin.
- **QC:**
  - per-frame PSNR/SSIM against the source, with thumbnails of the worst frames;
  - PDF reports;
  - a QC button in the Editor and the Player;
  - an Interop 3D oracle run.
- **Player:**
  - GPU display conversion;
  - choosing the fullscreen display;
  - a 3D preview (anaglyph, side by side);
  - a waveform on the timeline;
  - several subtitle tracks;
  - SDI/HDMI output (DeckLink).
- **Editor:**
  - a subtitle font and appearance dialog;
  - CCAP closed captions;
  - HDR/PQ input with tone mapping;
  - a stereo → 5.1 upmixer;
  - DCP-o-matic project import.
- **Sound:** our own E-AC-3, HE-AAC and ALAC decoders for platforms without AudioToolbox, NEON
  work only if measured to pay, and writing `iTunSMPB` in exports.
- **Delivery:** emailing KDMs, and TMS upload (FTP/SCP).

**Manual QA still to do:** listen in the Player to 5.1 and 7.1 DCPs made from AC-3, E-AC-3 and
AAC 7.1.

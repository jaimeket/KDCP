<p align="center">
  <img src="src/assets/brand/logo.svg" alt="KDCP" width="320">
</p>

# KDCP — Ketcom DCP

KDCP is a free, open-source (MIT) suite for making and handling **Digital Cinema Packages**,
written in Rust for Apple Silicon Macs. One app has four modes:
- **Editor:** make DCPs from your media.
- **Player:** play and check DCPs, including encrypted ones.
- **Batch:** a queue for many projects.
- **KDM:** make keys for cinemas.

The same `kdcp` binary is also a full command-line tool.

It reads media through **Ketkino**, Ketcom's own Rust media engine (no FFmpeg inside the app),
encodes JPEG2000 with its own encoder, and writes SMPTE (Bv2.1) and Interop DCPs. Every output
is checked against three independent verifiers: ClairMeta, libdcp's `dcpverify` and KDCP's own.

**Version 1.0.0** (declared 2026-10-13), with the bit-rate work of October and the sound-input
work of December 2026 on top. The design and full roadmap are in [plan/plan.md](plan/plan.md); the
JPEG2000 encoder's working log is in [plan/GPUa.md](plan/GPUa.md). The original brief and
Ketkino's own plan are kept locally in `plan/` (`indea.md`, `ketkino.md`) and are not in the
repository.

![The Editor: a Tears of Steel clip fitted into a 2K Scope DCP, with the fit readouts, the timeline and live hints](src/docs/screenshots/editor.png)

---

## Contents

- [Requirements](#requirements)
- [Build and run](#build-and-run)
- [Features](#features)
  - [Picture](#picture)
  - [Sound](#sound)
  - [Subtitles](#subtitles)
  - [DCP output](#dcp-output)
  - [IMF output](#imf-output)
  - [Encryption and KDMs](#encryption-and-kdms)
  - [Player](#player)
  - [Batch](#batch)
  - [Verification and QC](#verification-and-qc)
  - [Working with existing DCPs](#working-with-existing-dcps)
  - [Export](#export)
  - [Command line](#command-line)
  - [The app](#the-app)
- [Improvements since 1.0](#improvements-since-10)
- [Benchmarks](#benchmarks)
- [Comparison with easyDCP and DCP-o-matic](#comparison-with-easydcp-and-dcp-o-matic)
- [Pending features](#pending-features)
- [Layout](#layout)
- [Licence](#licence)

---

## Requirements

**To run `KDCP.app`:**
- A Mac with **Apple Silicon** (M1 or later). Intel Macs are not supported yet (Phase 9).
- **macOS 13 Ventura** or later.
- 16 GB of RAM is what it is developed and measured on; 4K work is comfortable with 16 GB or more.
- Free disk space of about 1.5× the DCP's size while it is made (the frame cache plus the DCP).

**To build from source:**
- Rust **1.88** or later (stable; edition 2024). `rust-toolchain.toml` pins the stable channel
  with `rustfmt` and `clippy`.
- Xcode Command Line Tools (for the Apple frameworks: VideoToolbox, AudioToolbox, Metal).
- Native arm64 Homebrew in `/opt/homebrew` for `pkg-config` (see `.cargo/config.toml`).

**For the test suite (optional):** tests that need a tool skip themselves when it is missing.
| Tool | Used for | Where KDCP looks |
|---|---|---|
| `ffmpeg`, `ffprobe` | Generating test media and as a decode oracle (never linked into the app) | `KDCP_FFMPEG`, `/opt/homebrew/bin` |
| `opj_decompress` | JPEG2000 decode oracle | `KDCP_OPJ_DECOMPRESS`, `/opt/homebrew/bin` |
| asdcplib (`asdcp-info`, `asdcp-wrap`, `klvwalk`, …) | MXF oracle | `~/.local/kdcp-tools/bin` |
| ClairMeta (wrapped as `kdcp-clairmeta`) | DCP checker | `~/.local/kdcp-tools/bin` |
| DCP-o-matic 2 Verifier (`dcpomatic2_verify_cli`) | libdcp's `dcpverify` | `/Applications/DCP-o-matic 2 Verifier.app` |
| `xmlsec1` | Signature oracle | `/opt/homebrew/bin` |
| Ketkino corpus | Sound and media format tests | `KETKINO_CORPUS`, `~/.local/kdcp-tools/ketkino-corpus` |

---

## Build and run

All commands run from the `src/` folder (`cd src`).

```bash
cargo run --release -p kdcp          # open the app
cargo run --release -p kdcp -- help  # the command-line tool
cargo xtask ci                       # fmt check, clippy -D warnings, tests
cargo xtask package                  # dist/KDCP.app and dist/KDCP-<version>-aarch64.dmg
```

The screenshots in this file are rendered offscreen from the real app by a UI test, so they can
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

---

## Features

### Picture

**Inputs** (decoded by Ketkino):
- **Video codecs:** H.264, HEVC (8- and 10-bit), ProRes (all profiles, with alpha), DNxHD/DNxHR,
  MPEG-2, VP9, AV1 and MJPEG.
- **Containers:** MP4, MOV, MKV/WebM, MXF and MPEG-TS/PS.
- **Stills and sequences:** PNG, JPEG, TIFF and DPX, as single stills or numbered folders.
- **Hardware decode:** H.264 and HEVC go through Apple's media engines (VideoToolbox), and colour
  conversion and scaling run on the GPU. Everything else uses multi-core software decoders.
- **JPEG2000 as content:** a folder of `.j2c` files or a DCP picture MXF. Frames that already
  meet the DCI profile and the bit rate are **copied without re-encoding**; the rest are decoded
  and encoded again (`dcp.reencode = if_necessary | always | never`).

**Improved fitting.** This is KDCP's main change from DCP-o-matic's workflow:
- **Proportional scaling in percentages**, with the aspect ratio locked by default.
- **Fit** (letterbox/pillarbox, the default), **Fill** (covers the container and crops the
  excess), **Custom %** (10–400%, where 100% is Fit and the Fill value is shown), and Stretch
  (hidden under Advanced, with a warning).
- **Live readouts:** the image size in pixels, how much of the container's width and height it
  fills, how much of the source is cropped, and the effective aspect.
- **Position offsets** of −100% to +100% on each axis, and a container overlay on the preview.
- **The preview runs the same image code as the encoder**, so what you see is what goes into
  the DCP.

![The same 2.40:1 clip fitted into a Flat container: letterboxed, "Fills 100.0% of the container width, 77.0% of its height"](src/docs/screenshots/fit.png)

**Image controls:**
- Crop (left, right, top, bottom).
- Fades in and out.
- Colour conversion presets: Rec.709, sRGB, Rec.2020, P3 and Rec.1886, plus custom gamma,
  primaries and white, with Bradford white-point adaptation.
- Full or video range.
- A frame-rate override for mis-detected files.
- 25 → 24 fps and similar changes adjust the runtime and the sound's pitch without drift.

**DCP picture:**
- **Containers:** Flat (1998×1080 / 3996×2160), Scope (2048×858 / 4096×1716) and Full
  (2048×1080 / 4096×2160).
- **2K and 4K**, at 24, 25, 30, 48, 50 and 60 fps.
- **3D** (SMPTE ST 429-10): left/right, top/bottom, alternate, or left/right files.

**The native JPEG2000 encoder** (pure Rust, the default):
- **2.1× OpenJPEG at 2K** and **2.6× at 4K** on an M1, with PSNR within 0.1 dB of OpenJPEG
  (see [Benchmarks](#benchmarks)).
- It follows the DCI profile (including MCT = 1), the per-frame limit and the per-component
  limit. `dcpverify` checks the component limit, which our own verifier and ClairMeta missed
  at first.
- **Quality presets:**
  - **Standard** (the default) encodes to a constant quality, matched to easyDCP's file size
    on real footage.
  - **High** keeps more detail.
  - **Maximum** fills the bit budget.
- **Bandwidth up to 250 Mbit/s** (the DCI maximum, and the default ceiling). An opt-in
  "higher bit rates" setting allows up to 500 Mbit/s, which is not DCI-compliant: `make`,
  `verify` and `qc` warn about it.
- **A resumable frame cache:** each frame is keyed by a BLAKE3 hash of its inputs. A cancelled
  make resumes where it stopped, and a re-make after a metadata change takes about 5% of the
  original time.
- OpenJPEG is kept as an alternative backend.

### Sound

**Inputs:** every common sound format, decoded and mapped automatically.
| Format | Containers | Decoder |
|---|---|---|
| PCM 8/16/24/32-bit, float | WAV/BWF, RF64, AIFF/AIFF-C, CAF, MOV/MP4, MXF, MKV | Ketkino |
| MP3 (MPEG-1/2/2.5, mono/stereo, free format) | `.mp3`, MP4, MKV | Ketkino (nanomp3), gapless |
| AAC LC, HE-AAC v1, HE-AAC v2 (stereo to 7.1) | MP4/M4A, MOV, ADTS `.aac`, CAF, MKV, TS | Apple AudioToolbox |
| ALAC | MP4/M4A, CAF | Apple AudioToolbox |
| AC-3 (every channel layout, including 1+1) | `.ac3`, MP4, MKV, TS | Ketkino |
| E-AC-3 (5.1 and 7.1) | `.ec3`/`.eac3`, MP4, MKV, TS | Apple AudioToolbox |
| FLAC, Opus, Vorbis | `.flac`, Ogg, MKV/WebM | Ketkino |

- **Exact length and sync.** Encoder delay and padding come from MP4 edit lists, iTunes
  `iTunSMPB`, LAME headers and the CAF `pakt` chunk. Damaged packets become silence of the right
  length, so the sound stays in sync, and the make reports them.
- **Automatic channel mapping by speaker layout.** Mono goes to C, stereo to L/R, 5.1 to L R C LFE
  Ls Rs, and 7.1's back pair to Lrs/Rrs (ST 428-12 channels 11/12) in a 16-channel DCP.
  "Quad" and "5.0 (back)" files put their back pair on the surrounds instead of on C/LFE.
- **AC-3/E-AC-3 for cinema:**
  - Dynamic-range compression is off.
  - Dialnorm is shown but not applied, so you set the level with the gain.
  - Matrix-encoded stereo (Lt/Rt) is flagged.
  - Two mono programs (1+1) use the first program, with a warning.
  - E-AC-3 object audio (JOC) decodes to its 5.1/7.1 bed, with a warning.
- **Examining a file** shows each stream's codec and profile (for example "HE-AAC v2"), its
  layout, rate and channel count, and notes (dialnorm, Lt/Rt, dual mono, objects).
- **Mapping matrix:** inputs × up to 16 DCP channels, with dB gains, a gain control, a delay
  (ms) and a per-stream picker.
- **Resampling** to 48 kHz or 96 kHz with a high-quality resampler, and LUFS measurement.

**Measured against ffmpeg's decode of the same file** (each sync-test file → DCP sound track;
beeps on the same sample, lengths exact):
| Source | SNR |
|---|---|
| PCM (WAV, MOV, CAF), ALAC | 158–160 dB (bit-exact) |
| MP3 48 kHz / 44.1 kHz / 22.05 kHz (resampled) | 126 / 100 / 81 dB |
| AAC (ffmpeg-made / Apple-made) | 83 / 123 dB |
| HE-AAC stereo / 5.1 | 88 / 85 dB |
| AC-3 / E-AC-3 | 75.0 / 77.9 dB |

![An AC-3 5.1 file: codec, layout and the dialnorm note, mapped automatically to L R C LFE Ls Rs](src/docs/screenshots/audio.png)

### Subtitles

- **Inputs:** SRT, ASS/SSA and DCP subtitle XML (SMPTE and Interop).
- **As a DCP subtitle track:** SMPTE ST 428-7 timed-text MXF (encrypted along with the DCP when
  asked), or Interop `DCSubtitle` XML plus the font, split per reel.
- **Burned into the picture**, with the bundled Liberation Sans.
- **Placement and style:** X/Y offset and scale, line spacing, fade in and fade out (written as
  `FadeUpTime`/`FadeDownTime`, and applied when burning in).
- **Converter:** `kdcp subs in.srt -o out.xml|out.mxf` with the standard, frame rate, language,
  size, fades and offset.
- **Player:** subtitles from the DCP, and external subtitle files added for a check.

![Spanish SRT subtitles burned in, previewed in the Editor](src/docs/screenshots/subtitles.png)

### DCP output

- **SMPTE** (Bv2.1) and **Interop**.
- Correct CPL, PKL, ASSETMAP and VOLINDEX, signed with an ST 430-2 certificate chain made on
  first use.
- **ISDCF names** built from the settings (content type, version, languages, territory, rating,
  audio, resolution, studio, facility, date, standard, OV/VF). The audio field follows what is
  actually mapped: `71` only when something plays from the back surrounds.
- **MCA sound labels** (5.1, 5.1 + HI/VI-N, 7.1DS), matching the CPL's
  `MainSoundConfiguration`.
- **Markers:** FFOC/LFOC are automatic. FFEC/FFMC are required for features, and FFTC, LFTC,
  FFOI, LFOI, LFEC and LFMC are also available.
- **Reels:** a single reel, one per content item, or by size (GB of picture).
- **Metadata:** ratings, content versions, the Bv2.1 composition metadata, and luminance.
- **VF (version file)** over an OV, also encrypted, and **3D**.
- **Server compatibility switches:** Interop AnnotationText, and a plain 5.1 layout label
  instead of MCA for old servers.

![DCP settings: the ISDCF name built live, SMPTE/Interop, 3D, VF, encryption and reels](src/docs/screenshots/dcp.png)

### IMF output

`kdcp make <project> --imf`, or "Output: IMF" in the Editor and Batch, makes an IMF package
(SMPTE ST 2067, Application 2E) from the same project:
- **Picture:** HD, UHD, 2K or 4K; 4:2:2 10-bit, or RGB 4:4:4 at 10 or 12 bits; Rec. 709 or
  Rec. 2020; JPEG2000, lossy at a chosen bandwidth or **lossless**. Content in another colour space
  is converted.
- **Frame rates:** 24, 25, 30, 50 and 60 fps, and exact 23.976, 29.97 and 59.94.
- **Sound:** stereo, 5.1 or 7.1DS with MCA labels, plus separate hearing-impaired and narration
  tracks when sound is mapped to them.
- **Subtitles:** one IMSC1 text track per language, or burned in.
- **Supplemental packages:** set "Version of" to an original IMF, and only the new sound and
  subtitles are written.
- `kdcp info` and `kdcp verify` read IMF packages too (`--with <original>` for a supplemental one).
- **Not supported:** HDR (PQ, HLG), encryption, signing, 3D, and subtitle fades. The Player opens
  DCPs only.

### Encryption and KDMs

- **Encrypted DCPs** (SMPTE ST 429-6): AES-128 per track file, with the keys kept in the
  project.
- **KDMs and DKDMs** in every formulation (Modified Transitional 1, Multiple MT1, DCI Any, DCI
  Specific), with forensic marking options.
- The output is one XML per screen, named from a template, optionally in a folder or ZIP per
  cinema.
- **Cinemas and screens database:** certificates are imported and checked for role and chain;
  it imports and exports JSON.
- Validity windows have presets and warnings when the window falls outside the recipient
  certificate's validity.
- **DKDMs** for our own certificate, and KDMs made later from them. **Self-KDMs** let our own
  Player open a DCP.
- KDMs are accepted by DCP-o-matic. Cross-mode flows: Editor → Make KDMs, and Player → Make KDM
  for this DCP.

![KDM mode: what to unlock, validity, formulation, output naming and the cinemas database](src/docs/screenshots/kdm.png)

### Player

- Plays **DCPs we make and DCPs we receive**, a single MXF, OV + VF, and **encrypted DCPs** with
  a KDM for the Player's own certificate. It shows the KDM's validity and refuses keys outside
  the window.
- **Frame-parallel decode** with a look-ahead ring. When a 4K frame can't keep up, it drops to
  half resolution. The sound clock is the master.
- XYZ → Rec.709 or Display P3 display conversion. The sound is downmixed to stereo, or played
  as 5.1/7.1 on multichannel devices. Per-channel meters.
- Subtitles drawn over the picture; external subtitles can be added for a check.
- **Transport:** frame stepping, a scrub bar with reel marks, jump to timecode, loop,
  fullscreen on a separate window, and a 1:1 zoom.
- An info panel (CPL metadata, reels, assets, encryption, KDM keys) and **Verify DCP**.

![The Player playing a DCP made by KDCP, with its Spanish subtitle track and sound meters](src/docs/screenshots/player.png)

### Batch

- One queue for every job in the app, whichever mode started it.
- Reorder, pause, resume and cancel. Jobs can be added as project folders or dropped in.
- **Survives a quit or crash:** unfinished jobs come back as "paused (interrupted)", and the
  frame cache makes resuming cheap.
- Apply a template to many projects, or turn many files into one DCP each (ads, trailers).
- Verify after making, with a notification when done. `kdcp batch run` does the same headless.

![Batch mode with a DCP being made](src/docs/screenshots/batch.png)

### Verification and QC

- **`kdcp verify`:**
  - Structure, hashes and signatures.
  - The JPEG2000 profile and bit rates.
  - Bv2.1 text rules (AnnotationText, picture sizes).
  - Speakers placed off their ST 428-12 channel.
  - VF + OV checks.
- **`kdcp qc`:**
  - Picture bit rate (mean and peak) against the limit.
  - Sound levels, LUFS, silence and phase.
  - Picture and sound length.
  - HTML and JSON reports; exit status 1 when something is wrong; encrypted DCPs with a KDM.
- **Tested against three verifiers.** The test suite runs ClairMeta, libdcp's `dcpverify` and
  asdcplib on outputs:
  - 2K and 4K, Flat and Scope;
  - several reels, encrypted, Interop and 3D;
  - every sound format;
  - all bit-rate settings.

### Working with existing DCPs

- **Editing a DCP without its source**, in the Editor ("Edit DCP…", or "Edit…" in the Player) or
  with `kdcp edit`. The result is always a new DCP; the original doesn't change.
  - **Trim** the start and end, **split and join** reels, or cut reels to a fixed length.
  - **Encrypt, decrypt or re-key**, with the DCP's KDM. An encrypted result comes with a DKDM.
  - **Encode the picture again:** bit rate, quality, 2K ↔ 4K. It stays in X'Y'Z', so no colour is
    lost to a trip through RGB.
  - **Subtitles:** add, replace or remove them.
  - **Metadata:** title, content kind, ratings and markers.
  - It works on SMPTE, Interop, 3D and version files (kept as VF, or flattened with their OV).
  - Frames are copied without decoding unless the picture is encoded again, and track files that
    don't change are hard links, which take no space. Trims and metadata work on encrypted DCPs
    without their KDM.
  - An edit is a project like any other: it can be saved, undone, queued in Batch, cancelled and
    resumed. Immersive audio is kept in step. A DCP with closed captions is refused,
    because the edit would lose them.
- **`kdcp merge`:** join compositions into one, reel by reel. Different 2K/4K and 2D/3D parts
  are allowed (with a warning), and nothing is decoded.
- **Copy modes:** a DCP's picture MXF or a `.j2c` folder can be content; conforming frames are
  copied, not re-encoded.

### Export

- `kdcp export`, and Export in the app: a DCP → **MP4 (H.264 + AAC)** or **ProRes MOV**, for
  screeners.
- Options: half resolution, burned-in subtitles, choice of composition, and encrypted DCPs with
  a KDM.
- H.264 and AAC are encoded by Apple's VideoToolbox and AudioToolbox.

### Command line

One binary, `kdcp`; every app feature is scriptable.
```
kdcp new <dir> --name X [--template T]     create a project
kdcp add <project> <media...>              examine and add media (prints codec, layout, notes)
kdcp set <project> key=value...            e.g. dcp.container=scope dcp.quality=high audio.channels=16
kdcp make <project> [-o DIR] [--imf]       make the DCP or IMF (prints fps, mean/peak bit rate, verify)
kdcp verify <dcp|imf> [--with ORIGINAL]    structure, hashes, signatures, J2K, Bv2.1
kdcp qc <dcp> [--kdm k.xml] [--html r.html]
kdcp info <project|dcp|imf|mxf>                describe it
kdcp edit <dcp> -o OUT [--trim-start 2s] [--split-at 20m] [--join 1-2] [--encrypt|--decrypt|--rekey]
          [--kdm k.xml] [--bandwidth 100] [--resolution 2k] [--add-subs es.srt] [--dry-run] …
kdcp merge A B:1 -o OUT
kdcp subs in.srt -o out.mxf [--fade-in 0.1]
kdcp export <dcp> -o screener.mp4 [--kdm k.xml]
kdcp kdm --project P --cert screen.pem --from now --to +1w [--formulation dci-any]
kdcp dkdm …  |  kdcp certs init|show|export  |  kdcp batch run <projects…>
```

Example:
```
$ kdcp add film sound_71.ts
added sound_71.ts: sound
      audio 1: E-AC-3, 7.1 (8 ch), 48000 Hz
        note: dialnorm -31 dB (not applied; use the gain)
```

### The app

- **One window, four modes** (Editor · Player · Batch · KDM; ⌘1–⌘4). Each mode keeps its state
  when hidden, so switching never loses work.
- A dark, FilmCraft-style pro-editor look in KDCP's colours.
- **Editor:**
  - the content list and settings, a preview monitor with overlays and the timeline;
  - **live hints** (frame-rate changes, loudness, long subtitle lines, Bv2.1 rules, name
    length, sound warnings);
  - a jobs panel, undo and redo, templates and Preferences.
- **macOS:**
  - a native menu bar, drag and drop onto the window or the Dock icon, and a single instance;
  - a Dock progress badge and notifications;
  - document types for projects, DCPs and KDMs.

---

## Improvements since 1.0

**Phase 8: bit rate and quality (October 2026)**
- Quality presets (Standard, High, Maximum). Standard matches easyDCP's file size on real
  footage and is faster than it at both 2K and 4K.
- A 250 Mbit/s ceiling by default, and an opt-in up to 500.
- **A real conformance bug fixed:** `dcpverify` rejected frames where one colour component held
  most of the data. The encoder now enforces the DCI per-component limit.
- `kdcp qc --limit-mbps`; `kdcp make` prints the mean and peak bit rate.
- Competitive features: JPEG2000 copy modes, `kdcp merge`, subtitle fades and the `kdcp subs`
  converter, server compatibility switches, and trimmed track files.

**Phase 15: immersive audio packaging (December 2026)**
- **Immersive audio (IAB):** `kdcp set <project> immersive_audio=<track.mxf> audio.channels=16`
  puts a finished, unencrypted IAB track file (SMPTE ST 429-18) in the DCP next to its 5.1 or 7.1
  sound, with the sync signal on channel 14 and its own key in KDMs. KDCP doesn't make or play the
  immersive mix. Tested with synthetic tracks only; try the DCP on a real processor first.

**Phase 13: parity with easyDCP Creator+ (December 2026)**
- **IMF output** ([details](#imf-output)). Netflix Photon 5.0.1 reports no errors on the test
  packages, and asdcplib unwraps every track file to exactly the essence that went in.
- **Lossless, 12-bit and 4:2:2 JPEG2000** in our own encoder, for IMF. Lossless frames decode
  bit-exact in OpenJPEG. A DCP can't use them.
- **Visual weighting:** `dcp.visual_weighting=cinema`, or a distance in picture heights. On a
  grainy scan at 25–100 Mbit/s it gained 0.1–0.9 VMAF; clean footage and animation showed no
  difference.
- **Sign language video** (ISDCF Document 13): `kdcp set <project> sign_language=<file.webm>`, then
  `sign_language.language=<tag>`, with `audio.channels=16`.
  - The file is checked first: VP9, 480×640, 24 fps, 1 Mbit/s, a key frame every 2 seconds. An
    error comes with an `ffmpeg` command that makes a suitable one.
  - The Player shows the signer over the picture, trims keep it in sync, and its KDMs keep
    forensic marks out of the channel.

**Phase 14: picture preparation on the GPU (December 2026)**
- Resize, colour conversion and the wavelet transform run on the Mac's GPU: **real makes are
  41–69% faster at 2K and 52–66% at 4K** (M1). The rest of the encoder stays on the CPU.
- The picture is the same to within 0.005 dB, not byte for byte.
- On by default when a short test finds the GPU faster. Preferences › Front end, or
  `KDCP_J2K_FRONTEND=cpu`, turns it off. Fades, burnt-in subtitles and IMFs use the CPU.
- Makes, exports, examining, the Player and the Editor's preview now stop themselves when the computer is
  running out of memory. If one can't stop, KDCP closes; while the Editor is on screen, unsaved
  changes are first copied to a `Recovered` folder in the project.
- **Fixed:** a subtitle that crosses a reel edge no longer fades at the join or leaves a piece under
  15 frames, and reels without subtitles no longer cause warnings in ClairMeta and dcpverify.
- **Fixed:** in some H.264 and HEVC files, a make that started part-way in could use the wrong
  frames, or fill the computer's memory. Remake DCPs made from trimmed files of these kinds if
  their picture or sync looks off.

**Encoder speed, round 3 (December 2026)**
- Our own Lanczos3 resize, and a faster colour conversion: **real makes +11% (2K) and +10%
  (4K)**.
- λ estimates for High and Maximum (+3–9%), and a tuned Standard early stop (+9%, same size).
- GPU entropy coding (Tier-1) was measured again on the M1 and kept off: the serial MQ coder alone takes
  longer on the GPU than the whole Tier-1 stage does on the CPU.

**Phase 11: every common sound format (December 2026)**
- **MP3:**
  - Trimmed MP3 sources used to give silent DCP sound. MP3 now decodes through nanomp3,
    matching ffmpeg at 128 dB.
  - Exact trims, free-format files, MPEG-2/2.5 and mono.
- **AAC, HE-AAC v1/v2, ALAC and E-AC-3** decode through Apple's AudioToolbox.
  - **New readers:** raw `.aac` (ADTS), CAF, and raw AC-3/E-AC-3.
  - **AudioToolbox's undocumented quirks are handled:** E-AC-3 start-up samples, its remixing
    of 2.1/quad/5.0 layouts, and E-AC-3 7.1 packets.
- **AC-3 for cinema:** no dynamic-range compression, dialnorm shown, Lt/Rt flagged, and 1+1
  handled.
- **Never a silent track:** undecodable sound stops the make with the reason; damaged sound is
  concealed and reported; silent sound gets a warning.
- **Layouts:** mapping by speaker layout (WAVE channel masks, quad, 5.0 back, 7.1), and the BWF
  time reference.
- **Codec, profile, layout and notes** shown in `kdcp add`, `kdcp info` and the Audio tab.
- **7.1 fixes:**
  - The MCA labels and `MainSoundConfiguration` now put Lrs/Rrs on ST 428-12 channels 11/12,
    where the sound is. Before, they named 9/10, and none of ClairMeta, `dcpverify` or our
    verifier noticed; `kdcp verify` now checks this.
  - The ISDCF audio field follows the mapping.
  - The Player plays the back pair on multichannel devices.

---

## Benchmarks

Apple **M1 Mac mini (8 cores, 16 GB)**, macOS 15. Footage: *Tears of Steel* (Blender
Foundation, CC BY 3.0).

**JPEG2000 encoder alone** (`bench_encoders`, 48 frames from three points of the film, 3 runs,
OpenJPEG in the same session):
| Encoder | 2K Scope, 150 Mbit/s | 4K Scope, 250 Mbit/s | PSNR |
|---|---|---|---|
| KDCP native | **38.0 fps** | **14.1 fps** | −0.07 / −0.08 dB vs OpenJPEG |
| OpenJPEG 2.5 | 17.9 fps | 5.4 fps | reference |
| Speed-up | **2.12×** | **2.6×** | |

**Real makes, picture prepared on the CPU and on the GPU** (2026-12-31; 20 s of film at 2K, 8 s at
4K, no verification):
| | CPU | GPU | |
|---|---|---|---|
| 2K Scope, 150 Mbit/s, Standard | 35.0 fps | **59.0 fps** | +69% |
| 2K, Maximum | 29.4 fps | **41.5 fps** | +41% |
| 4K Scope, 250 Mbit/s, Standard | 9.4 fps | **15.6 fps** | +66% |
| 4K, Maximum | 9.6 fps | **14.6 fps** | +52% |

**Against easyDCP Creator+ 4.3.5.**

> **Note: these are older runs, from 16–17 October 2026.** They used KDCP 1.0 with the Phase 8
> rate control, before encoder round 3 and the GPU front end (both December), which made real
> makes much faster. easyDCP is not installed on this machine now, so they were not re-run; the numbers
> come from the progress log in [plan/plan.md](plan/plan.md) §14. easyDCP ran as the demo, CPU encoder,
> 8 cores, force re-encode, SMPTE 24 fps. Every output is a full make, from source file to a
> verified DCP.

*Run 1 (2026-10-16), synthetic clip:* 60 s of `testsrc2`, 2048×858 ProRes 422 HQ, stereo, 2K
Scope. This was before KDCP had constant-quality rate control: it encoded toward its bit
budget rather than to a quality level.
| | Time | Picture |
|---|---|---|
| KDCP 1.0 (150 Mbit/s budget, the default then) | 40.1–41.1 s (5 cold runs) | 708 MB (94.4 Mbit/s mean) |
| easyDCP (250 setting) | 36–37 s (internal SSD); 54 s to an external SSD | 357 MB (about 47.6 Mbit/s) |

KDCP was about 10% slower and wrote twice the picture data. That started the Phase 8 work:
easyDCP's "250 Mbit/s" is a ceiling, and it encodes to a quality level.

*Run 2 (2026-10-17), real footage:* 60 s of Tears of Steel from 6:00, ProRes 422 HQ 1920×800,
2K Scope.
| | Time | Picture | Mean / peak Mbit/s |
|---|---|---|---|
| **KDCP Standard** (the default since then) | **50.0 s** (28.8 fps) | 439 MB | 58.7 / 115.1 |
| KDCP High | 61.7 s (23.3 fps) | 790 MB | 105.4 / 172.1 |
| KDCP Maximum (fills 250) | 83.3 s (17.3 fps) | 1868 MB | 249.2 / 249.3 |
| KDCP at a 100 / 50 Mbit/s budget (before the presets) | 56.6 s / 58.0 s | 745 / 371 MB | 99.3 / 49.5 (mean) |
| easyDCP (250 setting) | 60 s | 426 MB | 56.8 / 103.8 |

Sound was the same in both (51,885,646 bytes). At the same size, **KDCP Standard is 17%
faster**. Standard vs Maximum: 55.8 dB PSNR, SSIM 0.9979.

*Run 3 (2026-10-17), 4K:* 30 s (720 frames) of Tears of Steel 4K, ProRes 422 HQ 3840×1714,
into a Flat 4K container (3996×2160), which is what easyDCP chose.
| | Time | Picture | Mean / peak Mbit/s | `dcpverify` |
|---|---|---|---|---|
| **KDCP Standard** | **94.2 s** | 743 MB | 198.2 / 248.1 | 0 errors, 146 "close to the limit" warnings |
| KDCP High | 98.8 s | 905 MB | | |
| easyDCP (250 setting) | 123 s | 739 MB | 197.0 / 248.4 | 0 errors, 101 warnings |

The same size, and **KDCP is 23% faster at 4K**. ClairMeta and `kdcp verify` pass on every
KDCP output.

Picture quality was not compared directly: the two tools handle colour differently, and the
demo puts a watermark on the picture (Phase 10 has a colour-managed comparison task).

**Against DCP-o-matic 2.16.8, run on 2026-12-10**, in the same session on the same machine.
The job is the 60 s 2K Scope clip at 150 Mbit/s; DCP-o-matic fills the bandwidth, so KDCP used
Maximum to fill it too:
| | Time | fps | Picture |
|---|---|---|---|
| **KDCP 1.0** (native encoder) | **126.5 s** | **11.4** | 1120 MB (149.3 Mbit/s mean) |
| DCP-o-matic 2.16.8 (`dcpomatic2_cli`, OpenJPEG) | 696.4 s | 2.1 | 1124 MB |

KDCP is **5.5× faster** on this run, for the same file size. Two caveats:
- The DCP-o-matic build here is Intel, running under Rosetta. On 2026-10-08, with a quiet
  machine, KDCP was 3.2× faster on a 30 s clip (19.7 vs 6.2 fps).
- The machine was running other apps on 2026-12-10, and these absolute times are about 1.7×
  the clean runs. OpenJPEG ran at 10.5 fps against its logged 17.9. The comparison holds
  because both tools ran under the same conditions; the clean figures above are the reference.
  In the same session, KDCP Standard took 88.9 s for the 60 s clip.

**Sound decode:**
- AudioToolbox decodes AAC and E-AC-3 in a few milliseconds per second of sound, which is not
  measurable in a make.
- MP3 decoding used to cost 7 s of a 28 s make (failing packets). It now costs nothing
  measurable.

---

## Comparison with easyDCP and DCP-o-matic

Compared with **easyDCP Creator+ 4.3.5** (Fraunhofer IIS; inspected and benchmarked here) and
**DCP-o-matic 2.16**. "Separate" means the feature exists as another product or app from the
same maker. The other tools' columns come from their manuals, from running them here, and from
the inspection logged in plan.md. "Not checked" means we haven't confirmed it either way.

| Feature | KDCP 1.0 | easyDCP Creator+ | DCP-o-matic 2 |
|---|---|---|---|
| **Licence / price** | MIT, free | Commercial (demo watermarks output) | GPL, free |
| **Platforms** | macOS, Apple Silicon native | macOS, Windows | macOS, Windows, Linux (the macOS build tested here is Intel, under Rosetta) |
| **JPEG2000 encoder** | Own, pure Rust (2.1–2.6× OpenJPEG) | Kakadu (commercial) | OpenJPEG |
| **GPU encoding** | Partly: resize, colour and wavelet (entropy coding was slower on the M1) | CUDA, Windows only | NVIDIA via grok, recent versions |
| **Network render nodes** | No (planned) | No | Yes (encode servers) |
| **Constant-quality rate control** | Yes (Standard/High/Maximum) | Yes | No (fills the bandwidth) |
| **Higher than 250 Mbit/s** | Opt-in, up to 500 | Yes | Advanced setting |
| **Lossless, 12-bit 4:4:4, 4:2:2** | Yes, in IMF packages | Yes (Standalone Transcoder) | No |
| **Visual weighting** | Yes, by viewing distance (off by default) | Yes | No |
| **Fit in %, aspect locked, live readouts** | **Yes** | Scale settings | Fit to container / custom size |
| **SMPTE / Interop** | Both | Both | Both |
| **3D** | Yes | Yes | Yes |
| **Encryption** | Yes | Yes | Yes |
| **KDM / DKDM creation** | **Built in** (all formulations, cinemas DB) | Separate (KDM Generator) | Built in, plus a separate KDM Creator app |
| **Player with KDM** | **Built in** | Separate (easyDCP Player) | Separate app (DCP-o-matic Player) |
| **Batch queue** | Built in, survives crashes | Yes | Separate app (Batch converter) |
| **QC report** (bit rate, LUFS, phase, silence) | **Yes**, HTML/JSON | Not checked | Verifier only |
| **Verifier** | Built in, ClairMeta- and `dcpverify`-tested | Yes | Separate app (`dcpverify`) |
| **Export to MP4/ProRes** | Yes | Yes | Yes |
| **Sound: MP3, AAC/HE-AAC, ALAC, AC-3, E-AC-3, FLAC, Opus** | **All**, natively decoded | Not checked | All (FFmpeg) |
| **Sound mapping by speaker layout** | Yes (incl. 7.1, quad, 1+1) | Not checked | Yes |
| **Upmixer (stereo → 5.1)** | No (planned) | No | Yes |
| **Immersive audio (IAB) packaging** | Yes, from a finished track; not yet tried in a cinema | Yes (aux data) | Yes |
| **Closed captions (CCAP)** | No | Yes | Yes |
| **Sign language video (ISDCF Doc 13)** | Yes, from a VP9 file (no VP9 encoder) | Yes | Not checked |
| **Subtitles: SRT/ASS/XML in, burn-in, fades** | Yes | Yes | Yes |
| **VF / OV** | Yes, also encrypted | Yes | Yes |
| **Edit an existing DCP without the source** | **Yes:** trim, reels, encryption, re-encode, subtitles, metadata, merge | Yes (full editing) | Re-make with the DCP as content, combiner |
| **IMF output** | Yes: Application 2E, SDR; no HDR | No (a separate product, IMF Studio) | No |
| **Command line** | Full (`kdcp …`) | Not checked | Yes (`dcpomatic2_cli`, `dcpomatic2_create`) |
| **Speed, 60 s of 2K real footage** | **50 s** (Standard, Oct 2026) | 60 s (Oct 2026) | 5.5× slower than KDCP at 150 Mbit/s (measured) |

**Where KDCP is ahead:**
- KDMs, DKDMs, Player, Batch and QC are all in one app.
- Constant-quality encoding at easyDCP's size and faster.
- Native Apple Silicon.
- Sound formats are decoded natively, with exact sync.
- The fitting tools.
- Open source.

**Where it is behind:**
- Other platforms.
- Network rendering, and entropy coding on the GPU.
- CCAP tracks.
- HDR in IMF.
- Sign language video needs a VP9 file made elsewhere.

---

## Pending features

The plan is in [plan/plan.md](plan/plan.md) §8.

**Left from Phase 13 (parity with easyDCP Creator+):**
- **HDR in IMF** (PQ and HLG, with mastering metadata).
- **A VP9 encoder for sign language video:** still an open question. The track itself is built,
  from a VP9 file.

Of what Creator+ has, KDCP then still lacks DTS:X aux data, CCAP, frame rates up to 120 fps
and entropy coding on the GPU.

**Phase 9: other platforms**
- A universal (Intel + Apple Silicon) `KDCP.app`.
- Windows and Linux builds, and CI for each.

**Phase 10: later, not ordered**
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

---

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
- `src/docs/screenshots/`: the images in this file.
- `plan/`: `plan.md` (the KDCP plan and progress log) and `GPUa.md` (the encoder's working log).

## Licence

MIT. See [LICENSE](src/LICENSE) and [ATTRIBUTION.md](src/ATTRIBUTION.md). Screenshots show *Tears of
Steel* (© Blender Foundation, mango.blender.org, CC BY 3.0).

# KDCP: Implementation Plan

> **Read this whole file before you write any code.** It is the source of truth for the project.
> It is written so that any agent (human or Claude) can pick up the work cold. The original
> brief is in [indea.md](indea.md) (kept locally, not in git). When this plan and the brief disagree, this plan wins, unless
> the user says otherwise.

KDCP (Ketcom DCP) is a free, open-source, fast and reliable **Digital Cinema Package (DCP)**
suite written in Rust. It is **one macOS app, `KDCP.app`**, with four modes (Editor, Player,
Batch Converter, KDM Creator). All four modes share one render engine. Branding is in §2.5.

**Status: version 1.1.0, released on 2026-12-31; 1.0.0 was declared on 2026-10-13.** Phase 8 (bitrate control) was reopened and closed on 2026-10-16/17, Phase 11 (sound
inputs) on 2026-12-10, Phases 12 (editing existing DCPs) and 13 (parity with easyDCP) on 2026-12-31.
Phase 15 (immersive audio) is built, and open until a real track has been tried. Open work, in order:
Phase 14 (Metal acceleration test) closed the same day: the GPU front end is on by default. Next: Phase 10 and Phase 9 (other platforms), §8.

---

## 0. How to use this plan (rules for agents)

1. **Working directory is `./src`** (`/Users/jaimerodriguez/Developer/KDCP/src`). All code,
   `Cargo.toml`, tests and assets live under `src/`. Run every `cargo` command from `src/`.
   `README.md` and `image/` (the original brand files) stay at the repo root. The plans live in
   `plan/`: this file, `GPUa.md` (the encoder log), and the gitignored `indea.md` (the brief) and
   `ketkino.md` (Ketkino's plan).
2. Phases 0–8 and 11–14 are closed. Phase 15 (immersive audio) waits for a real track (I6). Phase 16 (DaVinci
   Resolve plugin) is planned for a future version.
   New work comes from Phase 9 or Phase 10 in §8. Phase 10 is not ordered, so agree the
   next item with the user.
3. When you finish a task, change `- [ ]` to `- [x]` **in this file**. Then add a dated line to
   §14, *Progress log*. Keep the log honest: say what was done, what was skipped, and what is
   broken.
4. If you must change a design decision, edit the relevant section and record the change and
   the reason in §13, *Decision log*. Don't silently diverge from this plan.
5. Before you mark a phase done, run `cargo fmt --all`, `cargo clippy --workspace -- -D warnings`
   and `cargo test --workspace`. All three must be clean.
6. Never commit secrets, private keys or real KDMs. Test certificates are generated at test time
   or live in `src/testdata/certs/`, clearly marked as test-only.
7. **Do not copy code from DCP-o-matic, libdcp or asdcplib.** They are GPL/BSD C++ projects; see
   §2.3. Use them only as **behavioural references** (field names, UX, defaults) and as
   **validation oracles**. Implement from the SMPTE specs listed in §3.
8. Commit after each completed task with a clear message (`phase-N: <task>`).
9. **`ketkino/` is a git submodule of the shared Ketkino repository**
   (`github.com/jaimeket/Ketkino`, used by KDCP and Kicoder since 2026-12-10). Ketkino's rules
   and plan are `ketkino/PLAN.md`. To change Ketkino: work inside `ketkino/` on a branch, keep the
   change generic (no KDCP-only behaviour), merge it into Ketkino's `main` with its tests passing,
   then move KDCP's pin forward in a KDCP commit (`git -C ketkino pull`, then commit `ketkino`).
   Before moving the pin, KDCP's own tests must pass on the new Ketkino. Log the change in
   Ketkino's `PLAN.md` progress log; `ketkinoChanges.md` is no longer needed for new work.

---

## 1. Goals and non-goals

### Goals
- Create **SMPTE-compliant** DCPs (Interop as a secondary target) from any media Ketkino can
  decode: 2K/4K, 2D first then 3D, 24/25/30/48/50/60 fps, 5.1/7.1 and up to 16 audio channels,
  subtitles, and optional encryption.
- Match DCP-o-matic 2's Editor workflow and fields, so DCP-o-matic users feel at home.
- **Improve image fitting.** Scaling is proportional and uses percentages. Aspect ratio is
  locked by default. There are Fit, Fill and Custom % modes, and a live overlay of the container
  (see §7.3).
- Play DCPs we make and DCPs we receive, including encrypted ones when we hold a valid KDM.
- Batch-convert many projects through a shared render engine.
- Create KDMs and DKDMs for screens and cinemas.
- Be **fast**: frame-parallel JPEG2000 encoding on every core, a resumable encode cache, and a
  bounded-memory pipeline.
- Ship **one macOS app, `KDCP.app`**, with Editor, Player, Batch and KDM as modes of the same
  window (§7.0).
- Use a FilmCraft-style UI (egui + wgpu, dark "pro editor" look) in KDCP's own brand colours.
  See §2.2 and §2.5.

### Non-goals (for v1)
- Rewriting FFmpeg: done differently, see Ketkino (`plan/ketkino.md`). Decoding sits behind a trait (§5.3).
- Network encoding servers (DCP-o-matic has them). This is planned for after v1 (Phase 8+).
- Windows and Linux builds (after v1; keep the code portable).
- Immersive audio (a finished track can be packaged since Phase 15), Dolby Vision, closed captions beyond the basics.
- Emailing KDMs (planned for after v1).

---

## 2. Key findings and technical advice

### 2.1 Does the system "work with FFmpeg"? Yes, but only partly.
DCP-o-matic uses FFmpeg **only to decode input media** (video, audio, image sequences). The
DCP-specific work is done by other libraries:

| Job | DCP-o-matic uses | KDCP will use |
|---|---|---|
| Decode input video/audio | FFmpeg (libav*) | **Ketkino** (our MIT media engine, `ketkino/`), behind a trait; FFmpeg was removed in K6 |
| JPEG2000 encoding (DCI profile) | OpenJPEG (also grok or Kakadu) | OpenJPEG via `openjpeg-sys`, behind a trait |
| MXF wrapping + AES encryption | asdcplib (C++) | **Our own pure-Rust `kdcp-mxf` crate** |
| CPL/PKL/ASSETMAP XML, signing | libdcp + libxml++ + xmlsec + OpenSSL | **Our own `kdcp-dcp` + `kdcp-crypto`** (RustCrypto) |
| Audio files | libsndfile | Ketkino decode + `rubato` resample |
| UI | wxWidgets | egui + eframe + wgpu |

FFmpeg alone **cannot** make a compliant DCP. Its JPEG2000 encoder and MXF muxer don't produce
DCI-profile codestreams, SMPTE 429 track files, encryption, or a signed CPL/PKL. So the advice
is: **use a media engine for decoding only**, and build the DCP layer ourselves in Rust. (Done: the engine is Ketkino and KDCP no longer links FFmpeg, see §14, 2026-10-10, K6.)

The "FFmpeg in Rust" goal was met by Ketkino, built on FilmCraft's pure-Rust (MIT/Apache)
decoders and shipped in 1.0 (see `plan/ketkino.md`).

### 2.2 Look and feel: FilmCraft (ArtCraft team)
The brief says "Artcraft" and links [storytold/filmcraft](https://github.com/storytold/filmcraft).
FilmCraft is the ArtCraft team's Rust Premiere Pro clone. Facts we rely on:
- Pure Rust, Cargo workspace (`crates/*`, `apps/*`, `xtask`), edition 2024, egui/eframe 0.36,
  wgpu, `unsafe_code = "forbid"`.
- **License: MIT OR Apache-2.0.** We **may** reuse code with attribution. The "ArtCraft" name
  and logos are trademarks, so we must not use them.
- Design tokens live in `crates/ui-egui/src/theme.rs` as a `Tokens` struct with Dark, Medium
  and Light themes, measured from Premiere's "Darkest" theme. Key values:
  - Background `#000000` (gaps between panels); panels, header and tabs `#1D1D1D`
  - Text `#D1D1D1`, dim text `#B0B0B0`, faint text `#6E6E6E`
  - Accent `#2F6BDF`, accent hover `#3F7CE8`, focus ring `#5794EC`, hot-text and timecode
    `#4096F3`
  - Fields `#0E0E0E` with border `#303030`; hover `#2C2C2C`; pressed `#4B4B4B`; selected row
    `#333333`
  - Danger `#DC513D`; render status colours red `#E34850`, yellow `#F0F04F`, green `#2D9D78`
  - Corner radius 0 (small radius 4), gap 4 px, tab height 32 px
  - Fonts: **Inter** (UI) and **JetBrains Mono** (numbers, timecode), both OFL
- Other patterns to copy: dockable panels (`dock.rs`), scrubby "hot-text" numeric fields, an
  `i18n` module, and a command registry that drives the UI, the CLI and a JSON control channel.

**Plan:** port `theme.rs`'s token approach into `kdcp-ui`: the `Tokens` struct, the layout
metrics, and the neutral greys. Add attribution in `src/ATTRIBUTION.md`. Replace FilmCraft's
blue accent with the **KDCP brand palette** in §2.5. Build our own widgets on top.

### 2.3 Licensing (decided: MIT)
- **KDCP is licensed MIT** (user confirmed 2026-10-08). The workspace uses `license = "MIT"`
  and a single `LICENSE` file at `src/LICENSE`, with "Ketcom" as the copyright holder.
- FilmCraft is `MIT OR Apache-2.0`. We take its code under the MIT option and keep its
  copyright notice in `ATTRIBUTION.md` and in any file we vendor.
- DCP-o-matic, libdcp and libsub are **GPL-2.0+**, so they're incompatible with MIT
  distribution. We stay **clean-room** with respect to them: we read DCP-o-matic's manual and
  UI for behaviour, but never read and translate its source. asdcplib is BSD-style and OpenJPEG
  is BSD-2; we use them as oracles or libraries, and both are MIT-compatible.
- KDCP ships **no FFmpeg** since K6: Ketkino is MIT and nothing in the bundle needs an LGPL
  notice or source offer. (Before K6: a dynamically linked LGPL build.) Homebrew's FFmpeg is
  still used by tests as an oracle and to make test clips; it is never linked or shipped.
- Bundled fonts (Inter, JetBrains Mono) are OFL. Include their licence files.

### 2.4 Performance strategy
- The bottleneck is JPEG2000 encoding (about 0.1–0.5 s per 2K frame per core with OpenJPEG).
  We encode frames in parallel: a rayon pool of N workers, with a bounded queue so memory stays
  flat.
- Encoded frames (`.j2c`) are cached per project, keyed by a hash of the frame's inputs and
  settings. Re-making a DCP after a metadata-only change is nearly instant, and cancelled jobs
  resume. (DCP-o-matic does the same.)
- Image scaling uses `fast_image_resize` (SIMD). The colour conversion to XYZ uses a
  precomputed 3×3 matrix and LUTs for the gamma curves.
- **Our own CPU encoder is the default** (Phase 2.5 and 8): the native pure-Rust encoder, about
  2× OpenJPEG. GPU encoding was tried and parked (slower than the CPU on the M1). easyDCP
  Creator+ on a Mac also encodes on the CPU only (Kakadu); its GPU encoder is CUDA on Windows.
- **Constant-quality rate control** (Phase 8): the default `Standard` quality stops coding when
  extra bytes no longer pay, so the bandwidth (default 250 Mbit/s, the DCI maximum) is a ceiling.
  Measured on the M1 with 1.1.0 (2026-12-31), 60 s of Tears of Steel, 2K scope: Standard 29 s and
  437 MB, against easyDCP 4.3.5's 59 s and 412 MB. `Maximum` fills the budget: 41 s and 1120 MB at
  150 Mbit/s, against DCP-o-matic 2.18.53's 100 s and 1124 MB (native arm64).
  Always benchmark on real footage: a synthetic test pattern compresses far below the budget.
- **The GPU prepares the picture** (Phase 14): crop, resize, colour, ICT, DWT and quantisation run in
  wgpu, and the CPU reads the coefficients in place for Tier-1. Real makes on the M1: +41–69% at 2K,
  +52–66% at 4K. `FrontEnd::Auto` uses it when a 0.2 s test finds it worthwhile.
- Later options: the grok encoder (AGPL, so only as an optional plugin) and remote encode
  servers.

### 2.5 Branding (from `./image`, supplied by the user)
**Source files** (repo root `image/`). Copy them to `src/assets/brand/` and treat `image/` as
the original; don't edit it. There are **two identities**, and they must not be mixed up:

| Identity | Source file | Copy in `src/assets/brand/` | Use for |
|---|---|---|---|
| **KDCP, the app** | `image/Icon Logo KDCP.svg` (13280×13280: black KDCP mark on a yellow rounded square) | `kdcp-icon.svg` (no spaces in the name) | The **app icon** everywhere macOS shows it: Dock, Finder/Applications, ⌘-Tab, Launchpad, the window icon, the `.dmg` volume icon, notifications. Also KDCP's own in-app identity: the header-bar glyph and empty states. |
| **Ketcom, the creator** | `image/logo.svg` (black mark on a yellow circle) and `image/logo-simple.svg` (mark only, black on transparent) | `logo.svg`, `logo-simple.svg` (already copied) | **Creator credit only:** the About dialog ("KDCP by Ketcom"), the credits/licences page, the splash screen's "made by" line, the `.dmg` background credit, and the README/website. **Never** the app icon. |

- `image/color.md`: the palette (shared by both identities).
- **KDCP mark** (`src/assets/brand/kdcp-mark.svg`): the black path from `kdcp-icon.svg` on a
  transparent background, cropped to its bounds. We generate it from the icon (`cargo xtask
  icons`) and never edit it by hand. It's for small in-UI uses (header glyph, toolbar,
  favicon-sized spots). On dark UI, recolour its fill to `#EFC041` or white at render time;
  it must never be black on black.
- **Current state of the code (2026-10-09):** switched.
  - The window icon is `generated/icon-256.png`, the header glyph the tinted `kdcp-mark.svg`,
    and empty states show `kdcp-icon.svg`.
  - `KETCOM_LOGO_SVG` / `KETCOM_LOGO_SIMPLE_SVG` in `kdcp-ui::brand` are kept for About and
    credits only.
  - `apps/kdcp` has `[package.metadata.bundle]` pointing at `KDCP.icns`, for `cargo bundle`.

**Brand palette:**

| Token | Hex | Use |
|---|---|---|
| `brand_yellow` (main) | `#EFC041` | Accent: primary buttons, active mode tab, focus ring, playhead, selection highlight, hot-text and timecode, progress bars, logo glyph |
| `brand_black` | `#1A171B` | Panel and header backgrounds; text on yellow buttons |
| `brand_white` | `#FFFFFF` | Titles, active tab text, wordmark |

**How the brand maps onto the FilmCraft token set in `kdcp-ui::theme::Tokens`** (Dark theme is
the default and the only one required for v1):
- **Backgrounds:** `app_bg` `#0F0D10` (gaps between panels; a darker shade of brand black).
  `panel_bg`, `header_bg` and `tab_bg` are `#1A171B`. `field_bg` is `#0F0D10` with border
  `#2E2A2F`. `separator` is `#2E2A2F`. `hover` is `#29252A`, `pressed` is `#3A353B`, and
  `row_alt` is `#1E1B1F`.
- **Accent:**
  - `accent`, `focus`, `playhead`, `hot_text` and `timecode` are `#EFC041`.
  - `accent_hover` is `#F2CD67` (20% white mix) and `accent_pressed` is `#D6A92E`.
  - `row_selected` is `#3A321C` (yellow-tinted dark).
- **Text:** `text` `#D1D1D1`, `text_dim` `#B0B0B0`, `text_faint` `#6E6E6E` (FilmCraft greys),
  and `text_strong` `#FFFFFF`. **Text on accent is always `#1A171B`**, never white, because
  white on yellow fails contrast.
- **Status colours:** `danger` `#E8664F` (FilmCraft's `#DC513D` is only 4.47:1 on brand
  black, so it was lightened), success `#2D9D78`. The warning colour is `#F0A93B`,
  an orange chosen so warnings don't blend with the yellow accent.
- **Contrast:** `#EFC041` on `#1A171B` is about 10:1, and `#1A171B` on `#EFC041` is too. Both
  pass WCAG AA. A unit test in `kdcp-ui::theme` enforces 4.5:1 for text. Status colours are
  checked on base backgrounds only, because selected rows use normal text colours. Faint
  (disabled) text must reach 3:1.
- **Header bar:** on the left, the **KDCP mark** (`kdcp-mark.svg`) tinted `#EFC041` at 20 px, then the
  wordmark "KDCP" in Inter SemiBold, white. In the centre, the four **mode tabs** (§7.0); the
  active tab gets a yellow underline. On the right, the job progress mini-indicator.

**Icon pipeline (`cargo xtask icons`):**
1. Source: **`kdcp-icon.svg`** (the KDCP app icon). Never use the Ketcom logo here.
2. **Apple icon grid:** the source is full-bleed (the rounded square fills the canvas).
   - macOS 11+ app icons put the rounded square at 824×824 inside a 1024×1024 canvas (about
     100 px transparent margin), so full-bleed icons look oversized in the Dock.
   - Scale the artwork to 80.5% and centre it on a transparent canvas before rasterising.
   - Keep the yellow square as-is; add no extra shadow unless the user asks.
3. Rasterise with `resvg` at 16, 32, 64, 128, 256, 512 and 1024 px (`icon_16x16.png` …
   `icon_512x512@2x.png` in an `.iconset`), then build `KDCP.icns` with `iconutil -c icns`.
4. Emit a 256 px PNG (same grid) embedded as the eframe window icon (`include_bytes!`), and a
   `.dmg` volume icon from the same `.icns`.
5. Generate `kdcp-mark.svg` (see above) for in-UI use, rasterised at runtime with `resvg` and
   tinted by the token colour.
6. The About dialog renders the Ketcom `logo.svg` at runtime (`resvg`); it isn't part of the
   icon set.

Commit the generated icons to `src/assets/brand/generated/` so builds don't need the xtask.

---

## 3. Standards reference (implement from these)

| Spec | Topic |
|---|---|
| SMPTE ST 429-2 | DCP operational constraints (overall rules) |
| SMPTE ST 429-3 | Sound and picture track file (MXF) |
| SMPTE ST 429-4 | MXF JPEG2000 application |
| SMPTE ST 429-6 | MXF track file essence encryption (AES-128-CBC, HMAC-SHA1 MIC) |
| SMPTE ST 429-7 | Composition Playlist (CPL) |
| SMPTE ST 429-8 | Packing List (PKL) |
| SMPTE ST 429-9 | Asset Map (ASSETMAP) + VOLINDEX |
| SMPTE ST 429-10 | Stereoscopic picture track file |
| SMPTE ST 428-1 | DCDM image: XYZ, 12-bit, gamma 2.6, 48 cd/m² white |
| SMPTE ST 428-7 | D-Cinema subtitle XML |
| SMPTE ST 429-5 | Timed text track file |
| SMPTE ST 430-1 | Key Delivery Message (KDM) |
| SMPTE ST 430-2 | D-Cinema certificates (X.509 profile) |
| SMPTE ST 430-3 | Extra-Theater Message (ETM), the KDM envelope |
| SMPTE ST 377-1 / 379 / 382 / 422 | MXF core, generic container, AES3/BWF sound, JPEG2000 mapping |
| ISO/IEC 15444-1 + Amd (Profiles 3/4) | JPEG2000 core, CINEMA2K / CINEMA4K profiles |
| SMPTE RDD 52 (Bv2.1) | ISDCF practical DCP application profile |
| ISDCF Digital Cinema Naming Convention | DCP folder and CPL naming |
| W3C XML-C14N 1.0, XMLDSig | Canonicalization and signatures in CPL, PKL and KDM |

The **validation oracles** are only used in tests and CI, never at runtime:
- **ClairMeta** (`pip install clairmeta`; `python3 -m clairmeta.cli check -type dcp <dir>`), the
  main conformance checker.
- **dcpverify** (from libdcp) or DCP-o-matic's verifier.
- **asdcplib** tools `asdcp-info` and `asdcp-test` for MXF structure and decryption checks.
- **DCP-o-matic Player**, used manually to open our DCPs and our KDMs.
- `opj_decompress` (OpenJPEG) for codestream checks. `xmlsec1 --verify` for signatures.

---

## 4. DCP technical constants (cheat sheet)

**Containers (2K, then 4K):**
- Flat (1.85): `1998×1080` → `3996×2160`
- Scope (2.39): `2048×858` → `4096×1716`
- Full (1.90): `2048×1080` → `4096×2160`

**Picture:**
- JPEG2000 Part 1, Profile CINEMA2K (`Rsiz=3`) or CINEMA4K (`Rsiz=4`)
- 3 components X'Y'Z', 12-bit, irreversible 9/7 wavelet, **MCT/ICT on** (`tcp_mct = 1`;
  libdcp's verifier rejects MCT = 0)
- One tile per image, code blocks 32×32, precincts default (except LL band). Decomposition
  levels: ≤5 for 2K and 6 for 4K. Progression: CPRL for 4K; LRCP is allowed for 2K, but use
  CPRL for both for simplicity.
- Max codestream: 1,302,083 bytes per 2K frame at 24 fps (250 Mbit/s), 1,041,666 bytes per
  component. Default target: **150 Mbit/s**.
- Max 250 Mbit/s overall. HFR and 3D have their own per-frame limits.
- Encode with OpenJPEG: `rsiz = OPJ_PROFILE_CINEMA_2K/4K`, `max_cs_size`, `max_comp_size`,
  `tcp_numlayers=1`, `cp_disto_alloc`.

**Colour (DCDM):**
1. Source R'G'B' (Rec.709 / sRGB / P3 / Rec.2020)
2. Linearise with the source EOTF (BT.1886 2.4, sRGB, gamma 2.6, PQ later)
3. Multiply by the 3×3 RGB→XYZ matrix for the source primaries and white
4. Encode: `CV = round(4095 * clamp((48 * v) / 52.37, 0, 1) ^ (1/2.6))` for v ∈ {X, Y, Z},
   with Y=1 meaning peak white
5. Write 12-bit values. Test vectors in `kdcp-image::colour` were verified with numpy:
   Rec.709 white → (3883, 3960, 4092); Rec.709 red → (2817, 2183, 868); DCI-P3 white (or
   709 white Bradford-adapted to DCI white) → (3794, 3960, 3890).

**Sound:**
- Linear PCM, 24-bit, 48 kHz (96 kHz optional), little-endian, up to 16 channels in one MXF
  (SMPTE 382 / 429-3). Frame-wrapped: 1 edit unit equals 1 video frame, which is 2000 samples
  at 24 fps and 1920 at 25 fps.
- Channel order (SMPTE 428-12 / Bv2.1): 1 L, 2 R, 3 C, 4 LFE, 5 Ls, 6 Rs, 7 HI, 8 VI-N,
  9 –, 10 –, 11 BsL, 12 BsR, 13 Motion data, 14 Sync signal, 15 Sign language, 16 –. Bv2.1
  requires an MCA labels sub-descriptor.

**Frame rates:** 24, 25, 30, 48, 50, 60 for 2D. 3D at 24/25/30 is written as 48/50/60 edit
units per second, left and right interleaved. Optional: 23.976 is not allowed, so content is
retimed to 24 (DCP-o-matic does the same and offers "change speed").

**Encryption:** AES-128-CBC per frame (ST 429-6). The integrity check is an HMAC-SHA1 MIC per
frame. Every encrypted track file has a random 128-bit key and a key ID (UUID). Keys are stored
in the project, and they are what KDMs carry.

**KDM:** an XML ETM (ST 430-3), signed with XMLDSig (RSA-SHA256, C14N 1.0) by the signer chain.
The content keys are encrypted with RSA-OAEP (SHA-1 MGF) to the recipient's leaf certificate.
Each `CipherValue` plaintext block is 138 bytes (Interop 134) and contains: structure ID,
signer thumbprint, CPL UUID, key type (`MDIK`, `MDAK`, `MDSK`, …), key ID, not-valid-before,
not-valid-after, and the AES key.

**ISDCF naming:** `Title_ContentType-Ver_Aspect_Lang-SubLang_Territory-Rating_Audio_Res_Studio_YYYYMMDD_Facility_Standard_Package`.
Example: `MYFILM_FTR-1_F_EN-XX_US-13_51_2K_KET_20261008_KET_SMPTE_OV`.

---

## 5. Architecture

### 5.1 Big picture

KDCP ships as **one binary, `kdcp`**, bundled as `KDCP.app`. With no arguments it opens the GUI.
With a subcommand it runs headless as the CLI (§7.6). Both paths use the same engine.

```
┌──────────────────────── apps/kdcp  (KDCP.app, single binary) ─────────────────────────┐
│  GUI shell (kdcp-ui): header bar · mode tabs · shared jobs indicator · preferences    │
│  ┌──────────────┬──────────────┬──────────────┬──────────────┐   ┌──────────────────┐ │
│  │ mode-editor  │ mode-player  │ mode-batch   │ mode-kdm     │   │ CLI subcommands  │ │
│  └──────┬───────┴──────┬───────┴──────┬───────┴──────┬───────┘   └────────┬─────────┘ │
└─────────┼──────────────┼──────────────┼──────────────┼────────────────────┼───────────┘
          └──────────────┴──── EngineClient trait (LocalEngine in v1) ──────┘
                ┌───────────────────────────▼───────────────────────────────┐
                │ kdcp-engine: commands, job queue, scheduler, progress,    │
                │ cancel, persisted queue (one shared render engine)        │
                └──┬──────────┬──────────┬──────────┬──────────┬────────────┘
         ┌─────────▼──┐ ┌─────▼─────┐ ┌──▼──────┐ ┌─▼──────┐ ┌─▼────────┐ ┌──────────────┐
         │ kdcp-      │ │ kdcp-     │ │ kdcp-   │ │ kdcp-  │ │ kdcp-kdm │ │ kdcp-playback│
         │ project    │ │ pipeline  │ │ dcp     │ │ subs   │ │          │ │              │
         └────────────┘ └──┬───┬────┘ └─┬───┬───┘ └────────┘ └────┬─────┘ └──────────────┘
          ┌────────────────┘   │        │   └──────────┐          │
     ┌────▼─────┐ ┌──────▼─┐ ┌─▼──────┐ ┌▼─────────┐ ┌─▼──────────▼┐
     │kdcp-media│ │kdcp-   │ │kdcp-   │ │kdcp-mxf  │ │ kdcp-crypto │
     │(Ketkino) │ │image   │ │audio   │ │          │ │             │
     └──────────┘ └───┬────┘ └────────┘ └──────────┘ └─────────────┘
                  ┌───▼────┐
                  │kdcp-j2k│ (OpenJPEG)
                  └────────┘
          all depend on kdcp-core (types, time, ids, errors)
```

**Principles:**
- **One app, four modes.** Editor, Player, Batch and KDM are *modes* (workspaces) of one
  window, switched with header tabs (§7.0). Each mode is its own crate (`kdcp-mode-*`) that
  implements a `Mode` trait from `kdcp-ui`. This keeps compile times down and lets agents work
  on modes in parallel. Modes talk to each other only through `AppContext::navigate(...)`
  requests, for example "open this DCP in the Player" or "open KDM mode with this CPL".
- **The engine is a library first, and there is exactly one per app instance.** Every feature
  is an engine command or job. The modes are thin views. The CLI can do everything the GUI can,
  which makes testing and automation easy (this is FilmCraft's approach). The engine runs on
  background threads inside the app. This is the brief's "render engine that all apps are
  connected to": every mode submits to and watches the same queue.
- **`EngineClient` trait.** v1 has one implementation, `LocalEngine` (in-process). The trait is
  serde-friendly so a `RemoteEngine` (IPC/network) can be added later for encode servers and a
  headless daemon (Phase 8+) without touching the modes.
- **Background rendering.** Closing the window while jobs are running asks the user to choose
  between "Quit and cancel jobs" and "Keep rendering in the background". The second hides the
  window and keeps the Dock icon with a progress badge (standard macOS app behaviour). The job
  queue is persisted, so jobs resume after a relaunch.
- **Single instance.** Opening a `.kdcp` project or a DCP folder from Finder while KDCP is
  running focuses the existing window and routes the file to the right mode.
- **Pure-Rust DCP layer.** C dependencies are limited to OpenJPEG (J2K decode, and
  optional encode). Media decode and encode is Ketkino (pure Rust). Both sit behind traits.
- **Deterministic and testable.** UUIDs and timestamps are injectable in tests. We keep golden
  files for XML output.

### 5.2 Workspace layout (all under `src/`)

```
src/
├── Cargo.toml                 # [workspace], shared deps, lints
├── rust-toolchain.toml        # stable, edition 2024
├── ATTRIBUTION.md             # FilmCraft theme tokens (MIT), fonts (OFL), Ketkino (MIT), etc.
├── LICENSE                    # MIT, © Ketcom
├── README.md
├── assets/
│   ├── brand/                 # kdcp-icon.svg (app icon), kdcp-mark.svg (in-UI glyph), logo.svg + logo-simple.svg (Ketcom, About only), color.md, generated/ icons
│   ├── fonts/                 # Inter, JetBrains Mono (OFL)
│   └── icons/                 # UI icons (Lucide, ISC licence, MIT-compatible)
├── crates/
│   ├── kdcp-core/             # Rational, FrameRate, Timecode, DcpTime, Uuid helpers, errors, logging
│   ├── kdcp-project/          # Film model (all DCP-o-matic fields), content, serde, schema versioning, undo
│   ├── kdcp-media/            # MediaSource trait; Ketkino backend; probe/examine; image-sequence source
│   ├── kdcp-image/            # Image buffers, crop, fit/scale math, resize, colour → XYZ, burn-in compositing
│   ├── kdcp-audio/            # resample (rubato), channel mapping matrix, gain/delay, 24-bit pack, analysis (peak/LUFS)
│   ├── kdcp-j2k/              # J2kEncoder/J2kDecoder traits; OpenJPEG backend; DCI parameter presets; codestream checks
│   ├── kdcp-mxf/              # MXF writer and reader: J2K picture, PCM sound, timed text; AES/HMAC encryption
│   ├── kdcp-crypto/           # cert chain gen/parse (x509), RSA, AES, XML C14N + XMLDSig sign/verify
│   ├── kdcp-dcp/              # CPL/PKL/ASSETMAP/VOLINDEX write+read, ISDCF naming, DCP model, verifier
│   ├── kdcp-subs/             # SRT/ASS/SSA/WebVTT/Interop/SMPTE XML import; DCP subtitle XML + PNG; burn-in render
│   ├── kdcp-pipeline/         # The transcoder: Film → frames → encode → MXF → DCP (uses all of the above)
│   ├── kdcp-kdm/              # KDM/DKDM build + parse, cinemas/screens DB, formulations, output naming
│   ├── kdcp-engine/           # Commands, jobs, queue, scheduler, progress events, persisted queue, EngineClient
│   ├── kdcp-playback/         # DCP reader → decrypt → decode → frame ring + audio out (cpal) + A/V clock
│   ├── kdcp-ui/               # App shell pieces: theme tokens + brand, fonts, widgets, dock, monitor (wgpu), Mode trait, AppContext
│   ├── kdcp-mode-editor/      # Editor mode (DCP-o-matic-2-style)
│   ├── kdcp-mode-player/      # Player mode
│   ├── kdcp-mode-batch/       # Batch converter mode (view over the engine queue)
│   ├── kdcp-mode-kdm/         # KDM creator mode
│   └── kdcp-testkit/          # test media generators, cert fixtures, oracle runners (ClairMeta, asdcp)
├── apps/
│   └── kdcp/                  # THE app: main.rs → GUI (eframe) by default, CLI (clap) with subcommands
├── testdata/                  # tiny fixtures only (< 5 MB total); large media generated at test time
└── xtask/                     # cargo xtask: ci, fetch-fonts, icons, oracle checks, package (KDCP.app + .dmg)
```

Crate naming: package names are `kdcp-*` and library names are `kdcp_*`. There is **one binary,
`kdcp`**. The app bundle is `KDCP.app` with bundle ID `co.ketcom.kdcp`.

### 5.3 Core traits (contracts between crates)

```rust
// kdcp-media
pub trait MediaSource: Send {
    fn info(&self) -> &MediaInfo;                        // streams, duration, fps, SAR, colour tags
    fn seek(&mut self, t: SourceTime) -> Result<()>;
    fn next_video(&mut self) -> Result<Option<VideoFrame>>; // RGB48/RGBA64 planar or packed, with pts
    fn next_audio(&mut self) -> Result<Option<AudioBlock>>; // f32 interleaved, native rate + layout
}
pub trait MediaBackend { fn open(&self, path: &Path) -> Result<Box<dyn MediaSource>>; }
// impls: KetkinoBackend (ketkino), ImageSequenceBackend (image crate: PNG/TIFF/JPEG/DPX/EXR),

// kdcp-j2k
pub trait J2kEncoder: Send + Sync {
    fn encode(&self, xyz: &Xyz12Image, p: &J2kParams) -> Result<Vec<u8>>; // returns a .j2c codestream
}
pub trait J2kDecoder: Send + Sync {
    fn decode(&self, j2c: &[u8], reduce: u8) -> Result<Xyz12Image>;
}

// kdcp-engine
pub trait EngineClient: Send + Sync {
    fn submit(&self, job: JobSpec) -> Result<JobId>;
    fn cancel(&self, id: JobId) -> Result<()>;
    fn jobs(&self) -> Result<Vec<JobStatus>>;
    fn subscribe(&self) -> Receiver<EngineEvent>;   // progress, log lines, done/failed
    fn command(&self, cmd: Command) -> Result<CommandResult>; // examine content, verify, etc.
}

// kdcp-ui: every mode crate implements this; apps/kdcp owns the list of modes
pub enum ModeId { Editor, Player, Batch, Kdm }
pub trait Mode {
    fn id(&self) -> ModeId;
    fn title(&self) -> &'static str;                          // "Editor", "Player", "Batch", "KDM"
    fn ui(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext); // draw the mode's dock/panels
    fn menus(&mut self, ui: &mut egui::Ui, ctx: &mut AppContext); // mode-specific menu items
    fn on_navigate(&mut self, req: &NavRequest, ctx: &mut AppContext) {} // e.g. OpenDcp(path)
    fn can_close(&self) -> bool { true }                      // unsaved-changes guard
}
pub struct AppContext {           // shared by all modes
    pub engine: Arc<dyn EngineClient>,
    pub config: Config, pub tokens: Tokens,
    pub nav: Vec<NavRequest>,      // push to switch mode + hand over data
}
pub enum NavRequest {
    OpenProject(PathBuf), OpenDcp(Vec<PathBuf>), MakeKdms { project: PathBuf, cpl: Uuid },
    ShowJob(JobId), SwitchTo(ModeId),
}
```

### 5.4 Transcode pipeline (inside `kdcp-pipeline`)

```
[Decode thread(s)] → bounded ch → [Process pool: crop → fit/scale → place in container →
burn subs → RGB→XYZ 12-bit] → bounded ch → [J2K encode pool (rayon, N = cores)] →
reorder buffer → [MXF picture writer] → hash
[Audio: decode → resample 48k → channel map matrix → gain/delay → 24-bit] → [MXF sound writer]
[Subs: parse → timing → XML/PNG] → [MXF timed-text writer] (SMPTE) or XML files (Interop)
→ reels assembled → CPL → PKL (hashes) → ASSETMAP + VOLINDEX → sign → verify
```

- Bounded channels (`crossbeam-channel`, capacity about 2×cores) keep RAM flat.
- **Encode cache:** `<project>/cache/j2c/<reel>/<frame>.j2c` plus `<hash>.meta`. The key is the
  BLAKE3 hash of (content identity, frame index, every image-affecting setting, encoder
  version). On re-run, cached frames are reused.
- Cancelling is cooperative through a `CancelToken` checked between frames. Progress events
  carry `frames_done`, `total`, `fps` and `eta`.
- Reels: single reel, by content, or by length (DCP-o-matic's options). Each reel gets its own
  picture, sound and subtitle MXFs.

### 5.5 Project format
- A project is a folder (like DCP-o-matic):
  ```
  MyFilm/
  ├── project.kdcp        # JSON, `schema_version` field, serde with defaults for forward-compat
  ├── keys.kdcp           # (only if encrypted) content keys: JSON, file mode 0600, never logged
  ├── cache/j2c/…         # encode cache (safe to delete)
  ├── cache/audio/…       # analysis (peaks, LUFS)
  └── log/kdcp.log
  ```
- The output DCP goes to `<project>/<ISDCF name>/` by default, or to a user-chosen output folder.
- Global config lives in `dirs::config_dir()/kdcp/`: `config.toml` (preferences),
  `certs/` (signer chain and decryption chain, generated on first run), `cinemas.json`
  (KDM recipients), `templates/`, `dkdms/`, and `jobs.json` (the persisted engine queue). On
  macOS this is `~/Library/Application Support/kdcp/`.
- Nice to have (Phase 3+): import a DCP-o-matic `metadata.xml` project into a `project.kdcp`.

---

## 6. Dependencies (initial pins; check crates.io for latest at implementation time)

| Purpose | Crate |
|---|---|
| UI | `egui`, `eframe` (wgpu backend), `egui_extras`, `egui_dock` (or our own dock), `rfd` (file dialogs) |
| GPU | `wgpu` (comes through eframe); custom shaders for XYZ→RGB in the player |
| Media decode and encode | Ketkino (path dependency, `ketkino/`). FFmpeg was removed in K6; the `ffmpeg` binary remains only as a test oracle |
| JPEG2000 | `openjpeg-sys` (builds OpenJPEG from source, static) |
| Image | `image`, `fast_image_resize` |
| Audio | `rubato` (resample), `cpal` (playback), `hound` (WAV test I/O), `ebur128` (loudness) |
| XML | `quick-xml` (write and read, serde), `roxmltree` (read and verify) |
| Crypto | `rsa`, `sha1`, `sha2`, `hmac`, `aes`, `cbc`, `rand`, `x509-cert`, `der`, `spki`, `pem`, `rcgen` (cert generation), `base64` |
| IDs/time | `uuid` (v4), `time` (or `chrono`) with timezone offsets for KDM windows |
| Hashing | `sha1` (PKL hashes are SHA-1 base64), `blake3` (cache keys) |
| Concurrency | `rayon`, `crossbeam-channel`, `parking_lot` |
| App shell (macOS) | `single-instance` (or a lock file + `interprocess` socket for "open file in running app"), `objc2-app-kit` (Dock badge, open-file events; only if eframe/winit lacks them), `notify-rust` or `mac-notification-sys` (job-done notifications) |
| Branding | `resvg` + `tiny-skia` (SVG logo → textures and icon PNGs) |
| CLI | `clap` (derive), with subcommands in the same `kdcp` binary |
| Errors/log | `thiserror`, `anyhow` (apps only), `tracing`, `tracing-subscriber`, `tracing-appender` |
| Config | `serde`, `serde_json`, `toml`, `dirs` |
| Subtitles | `ab_glyph` or `cosmic-text` (render), `png` |
| Tests | `insta` (golden snapshots), `proptest`, `tempfile`, `egui_kittest` (UI tests) |

System setup on macOS (this machine: Apple M1, 8 cores):
```bash
rustup update stable                                      # done: rustc 1.99
/opt/homebrew/bin/brew install ffmpeg pkgconf openjpeg    # ffmpeg is only a test oracle and clip maker since K6
/opt/homebrew/bin/brew install libxmlsec1 mediainfo sox cmake    # done (Phase 2 oracles)
```
**Oracle tools for tests (installed 2026-10-08, all outside the repo):**
- **Netflix Photon 5.0.1** (Apache 2.0, needs Java) in `~/.local/kdcp-tools/photon`, run through
  the wrapper `~/.local/kdcp-tools/bin/kdcp-photon <folder>`: checks IMF packages.
- **asdcplib 2.13.3**, built from source at `~/.local/kdcp-tools/src/asdcplib`
  (`cmake -DCMAKE_POLICY_VERSION_MINIMUM=3.5 -DWITHOUT_XML=ON` against Homebrew openssl@3),
  installed to `~/.local/kdcp-tools/bin` (asdcp-wrap, asdcp-unwrap, asdcp-info, klvwalk…).
- **ClairMeta 1.6.2**, in a venv at `~/.local/kdcp-tools/venv` (Anaconda Python 3.10). Run it
  through the wrapper `~/.local/kdcp-tools/bin/kdcp-clairmeta`, which puts asdcplib, sox and
  mediainfo on its PATH.
- **xmlsec1 1.3.12**: `/opt/homebrew/bin/xmlsec1`.
- **libdcp `dcpverify` 1.10.58**:
  `/Applications/DCP-o-matic 2 Verifier.app/Contents/MacOS/dcpomatic2_verify_cli`. DCP-o-matic
  2 (Player, KDM Creator, etc.) is installed in /Applications for manual cross-checks.
- `kdcp-testkit::Tool` finds all of these: env var, then `~/.local/kdcp-tools/bin`, `PATH`,
  `/opt/homebrew/bin`, then the DCP-o-matic bundle. Tests skip cleanly when a tool is
  missing.
**Two Homebrews on this Mac.** `/usr/local` is the Intel (Rosetta) Homebrew and comes first in
the user's PATH. Its x86_64 libraries **cannot** link into our arm64 build, so KDCP uses the
native `/opt/homebrew` instead. `src/.cargo/config.toml` sets `PKG_CONFIG`,
`PKG_CONFIG_PATH`, `KDCP_FFMPEG` and `KDCP_OPJ_DECOMPRESS` to `/opt/homebrew`, so `cargo`
commands work without changing the user's shell. Always install new native dependencies with
`/opt/homebrew/bin/brew`. The JPEG2000 encoder doesn't need system OpenJPEG at all
(`openjpeg-sys` vendors 2.5.3); the brew OpenJPEG only provides the `opj_*` checking tools.

**Target platform: macOS only for v1.** Support macOS 13 Ventura and later, Apple Silicon
first. A universal binary (adding `x86_64-apple-darwin`) is a packaging task in Phase 7.
Windows and Linux are after v1. Keep platform-specific code behind `#[cfg(target_os = "macos")]`
in `kdcp-ui::platform` so the port stays possible.

---

## 7. Feature specifications

### 7.0 App shell (single app, four modes)
- **One window** (`eframe`, wgpu). From top to bottom:
  - The **header bar**, branded as in §2.5. Logo and "KDCP" on the left; the mode tabs
    **Editor · Player · Batch · KDM** in the centre; the jobs mini-indicator and the
    Preferences button on the right.
  - The active mode's dock area.
  - A thin status bar (engine state, CPU threads in use, free disk space on the output volume).
- **Mode switching:** click a tab or press ⌘1–⌘4. Each mode keeps its own state while hidden,
  so switching never loses work. The last active mode and each mode's dock layout are restored
  on launch.
- **Shared things** (owned by the shell, used by every mode): the engine (one queue), Config
  and Preferences (one dialog, with a section per mode), the certificate store, the cinemas
  DB, the recent files list, and the log viewer.
- **Cross-mode flows** (through `NavRequest`):
  - Editor "Make DCP" runs the job and shows it in the jobs indicator. When it's done, it
    offers **Play** (opens Player mode with the DCP) and **Make KDMs…** (opens KDM mode with
    the CPL).
  - Editor "Make DCP in batch" adds the job to the queue and switches to Batch mode.
  - Batch "Open project" switches to Editor. Batch "Play result" switches to Player.
  - Player "Make KDM for this DCP" switches to KDM mode (when we hold the keys or a DKDM).
- **macOS integration:**
  - A native menu bar with app menu, File, Edit and Window menus. Mode-specific menus are
    contributed through `Mode::menus`.
  - Drag and drop onto the window or the Dock icon routes the item to the right mode: media →
    Editor, DCP folder or `.mxf` → Player, KDM `.xml` → Player (load the KDM), screen
    certificate → KDM mode.
  - Single instance and Finder "Open With".
  - A Dock progress badge, and a notification when a job finishes.
- **Mode crates never depend on each other.** Only `apps/kdcp` depends on all four mode crates.

### 7.1 Editor (mirrors DCP-o-matic 2)
**Mode layout** (inside the shell from §7.0): a FilmCraft-style dock with the KDCP dark theme.
- **Left:** the *Content* panel (list and buttons), then the *Content settings* tabs below it.
- **Right/centre:** the *Preview monitor* with transport, timecode and an overlay toggle.
- **Bottom:** the *Timeline* (reels, content blocks, subtitles), then the *Jobs/Hints* panel.
- **Second tab group:** the *DCP* settings tabs.

**Menus** (same as DCP-o-matic, contributed to the shared menu bar while Editor mode is
active; "batch converter", "KDMs" and "Show DCP" items navigate to the other modes): File (New, Open, Recent, Save, Save as template, Close),
Edit (Copy/Paste settings, Preferences), Jobs (Make DCP, Make DCP in batch converter, Make
KDMs…, Make self-KDM, Export video file, Send DCP to TMS, Show DCP), View (Timeline, Hints,
Closed captions), Tools (Version file, Restore defaults, Manage templates), Help.

**New Film dialog:** name, create-in folder, template, and "use same folder for output".

**Content panel:** Add file(s), Add folder (image sequence), Add DCP (for VF/supplemental),
Remove, Earlier/Later, Timeline… After content is added, we run an `ExamineContent` job that
probes the media, measures audio levels and detects the frame rate.

**Content settings tabs (per selected content item):**
- **Video:** Use video; type (2D, 3D L/R, 3D T/B, 3D alternate, 3D left only, 3D right only);
  crop L/R/T/B (px) with "auto-crop black borders"; fade in/out; **Scale/Fit** (the improved
  version, §7.3); colour conversion (presets: Rec.709, sRGB, Rec.2020, P3, Rec.1886, plus a
  custom input gamma, primaries and white, and an "adjust white point" Bradford option); video
  range (full/video); filters (deinterlace yadif, rotate, denoise — Phase 3+).
- **Audio:** Use audio; gain (dB) with "calculate…" from LUFS; delay (ms); the **channel
  mapping matrix** (inputs × 16 DCP outputs, with dB gains); a per-stream picker; the
  processor (none, mid-side, stereo→5.1 upmix — later).
- **Timed text:** Use; burn into image; type (subtitles or closed captions); language; X/Y
  offset (%); X/Y scale (%); line spacing; fonts (load TTF/OTF); colours, outline and shadow
  (appearance dialog); "View subtitles" list.
- **Timing:** Position (timecode); Full length (frames or still duration); Trim start/end;
  Play length; Video frame rate override (to fix mis-detected rates).

**DCP settings tabs (whole film):**
- **DCP:** Name; "Use ISDCF name" plus a Details dialog (content type, version number,
  audio/subtitle language, territory, rating, studio, facility, temp version, pre-release,
  red band, chain, 2D version of 3D, mastered luminance, …); Copy as name; Content type
  (FTR/SHR/TLR/TST/XSN/RTG/TSR/POL/PSA/ADV/CLP/EPS/PRO/STR/TRN); Encrypted; Reels (single /
  by content / by length + GB); Standard (SMPTE / Interop); Markers (FFOC, LFOC, FFTC, LFTC,
  FFOI, LFOI, FFEC, LFEC, FFMC, LFMC); Metadata (ratings, version file, facility, luminance,
  chain, distributor, …).
- **Video:** Container (Flat/Scope/Full); Resolution (2K/4K); Frame rate (with a "Best"
  button); 3D; JPEG2000 bandwidth (Mbit/s, default 150); Mark as reels at…
- **Audio:** Channels (2/6/8/10/12/14/16); Processor; Sample rate (48k/96k); Audio language
  (and MCA labels for Bv2.1).

**Preview monitor:** shows the processed frame (after crop, fit and container) with letterbox
bars. Overlays: container outline, safe areas, outline of the source image's active area. Has
play/pause, step, a jump-to-timecode field, and an audio meter. The preview goes **through the
same `kdcp-image` code** as encoding, without the J2K step, so preview equals output.

**Hints panel:** live warnings like DCP-o-matic's hints. Examples: "frame rate 23.976 will be
sped up to 24", "audio over -20 LUFS", "subtitle lines too long", "content extends past
container", "Bv2.1 requires …", "name too long", and "frame rate not compatible with 3D".

**Jobs panel:** a list of jobs with a progress bar, fps, ETA, cancel, and "show DCP" when done.

### 7.2 Batch Converter (mode)
- It is a view over the app's single engine queue, so **every** job appears here, whichever
  mode started it. It shows the queue (queued, running, paused, done, failed) and supports
  reordering, pause/resume, cancel, add project folder(s), and drag-and-drop.
- The Editor's "Make DCP in batch" submits `JobSpec::MakeDcp { project_path, overrides }` and
  switches to this mode.
- The queue persists in `jobs.json`. If the app quits or crashes, unfinished jobs come back as
  "paused (interrupted)" on the next launch, with a "Resume all" button. The encode cache
  makes resuming cheap.
- It runs one job at a time by default (each job already uses all cores). A configurable
  `max_parallel_jobs` setting is available.
- Bulk features: apply a template to many projects, and "Add many files → one DCP each" (for
  example, ads or trailers) using a chosen template.
- On completion it can optionally run Verify and notify (macOS notification).

### 7.3 Improved fitting (the brief's key improvement), exact spec
**Inputs:**
- Source active size after crop: `Ws × Hs` px
- Sample aspect ratio `p` (from SAR or a user override). Display aspect `As = Ws·p / Hs`.
- Container `Wc × Hc` (from the DCP container and resolution)

**Modes** (radio buttons; the default is **Fit**):
1. **Fit** (letterbox/pillarbox). `s = min(Wc / (Ws·p), Hc / Hs)`. The whole image is
   visible.
2. **Fill.** `s = max(Wc / (Ws·p), Hc / Hs)`. The container is completely filled and the excess
   is cropped (centred, adjustable with the position control).
3. **Custom %.** `s = s_fit × (P / 100)`. P is a scrubby percentage field (10%–400%). 100% means
   Fit. The UI also shows the P value that equals Fill. With the aspect lock **on** (the
   default), one P is used. With the lock off, separate `Px` and `Py` percentages are used (this
   is for deliberate anamorphic correction, and shows a warning).
4. **Stretch** (legacy DCP-o-matic behaviour: fill both axes and ignore aspect). Hidden under
   "Advanced" and shows a hint.

**Output size:** `Wo = round_to_even(Ws·p·s)`, `Ho = round_to_even(Hs·s)`.

**Position:** `x = (Wc − Wo)/2 + ox·(|Wc − Wo|/2)`, where `ox ∈ [−100%, +100%]`. The same
applies to `y`. Pixels outside the container are cropped. Areas inside the container that the
image doesn't cover are black.

**Readouts** shown live under the controls:
- Image size in px
- "Fills **X%** of container width, **Y%** of height"
- "**Z%** of the source is cropped"
- Effective aspect

**Presets:** "Fit to container", "Fill container", "100% (1:1 pixels)", and "Match DCP-o-matic"
(DCP-o-matic's own "fit to container" behaviour, for parity tests).

**Implementation:**
- `kdcp_image::fit::{FitMode, FitParams, compute_placement(&FitParams) -> Placement}`. This is a
  pure function with proptest invariants:
  - Fit never exceeds the container.
  - Fill always covers it.
  - The aspect error is less than 1 px when locked.
  - Sizes are even.
- The preview monitor draws the same `Placement`.

### 7.4 Player (mode)
- **Open:** a DCP folder (ASSETMAP / ASSETMAP.xml), or multiple folders (OV + VF). It lists
  CPLs; you choose one and it plays its reels in order. It also accepts a single MXF for quick
  checks.
- **KDM:** "Load KDM…" decrypts with the player's decryption certificate (in the config
  folder; it can be exported so that someone can make a KDM *for this player*). It shows the
  KDM validity window. It refuses keys outside the window and shows a clear error.
- **Decode:**
  1. The `J2kDecoder` (OpenJPEG) works on a frame-parallel prefetch ring (about 1–2 s ahead).
  2. If it can't keep up (4K on a laptop), it decodes at `reduce = 1` (half resolution).
  3. XYZ→RGB (DCI P3 or Rec.709 display, gamma) runs in a **wgpu shader**, not on the CPU.
- **Audio:** `cpal` output with downmix (16→2 or →5.1 if available). The **audio clock is
  master** and video frames are presented by PTS. Has a per-channel meter.
- **Subtitles:** renders SMPTE and Interop text/PNG subtitles over the image.
- **Transport:** play/pause, frame step, scrub timeline with reel markers, jump to TC, loop,
  fullscreen on a chosen display, and A/B 1:1 pixel zoom. Fullscreen uses a separate egui
  viewport (`ctx.show_viewport_immediate`), so the main window and the other modes stay
  usable on the first screen.
- **Info panel:** CPL metadata, reel list, assets, encryption state, and the KDM key list.
- **Verify:** runs `kdcp-dcp` verify (hashes, structure, signatures, J2K profile checks) as a
  job and shows a report.

### 7.5 KDM Creator (mode)
- **Signer chain:** generated on first run (root → intermediate → leaf, RSA-2048, SHA-256,
  ST 430-2 profile: the dnQualifier is the base64 SHA-1 of the public key, plus a role in the
  CN). You can import an existing chain or export it.
- **Screens DB:** Cinemas (name, email(s), notes, UTC offset) → Screens (name, certificate
  chain or leaf cert, trusted devices (thumbprints), notes). Import/export as JSON. Certificates
  can be added from a file (.pem/.crt), and we validate the role and chain.
- **Inputs:** a project (`project.kdcp` with `keys.kdcp`), or a DKDM we hold. The user picks a
  CPL.
- **Validity:** from and to (date, time, timezone). Presets: "1 week", "until …". Warnings when
  the window is outside the recipient certificate's validity.
- **Formulation:** Modified Transitional 1, Multiple Modified Transitional 1, DCI Any, DCI
  Specific. Options: disable forensic marking (picture and audio).
- **Output:** one XML per screen. The filename template defaults to
  `KDM_{film}_{cinema}_{screen}_{from}_{to}.xml`. Options: a folder per cinema, or a ZIP per
  cinema. Email is planned for after v1.
- **DKDM:** make a DKDM targeted at our own decryption cert, stored in `dkdms/`, and build KDMs
  from DKDMs later. Same format as KDM.
- **Self-KDM:** the Editor's "Make self-KDM" makes a KDM for our own player.

### 7.6 CLI (same `kdcp` binary)
`kdcp` with no arguments (or launched from Finder) opens the GUI. `kdcp <subcommand>` runs
headless, with no window. Inside the bundle the binary is `KDCP.app/Contents/MacOS/kdcp`.
`xtask package` offers to symlink it to `/usr/local/bin/kdcp`.
```
kdcp new <dir> --name X [--template T]
kdcp add <project> <media...>
kdcp set <project> <key>=<value>...                 # e.g. dcp.container=flat video.fit=fill:105%
kdcp make <project> [--output DIR] [--threads N]    # transcode → DCP
kdcp verify <dcp_dir> [--json]
kdcp info <dcp_dir|mxf>                             # CPLs, reels, assets, encryption
kdcp kdm --project P --cpl <uuid> --cert screen.pem --from ... --to ... [-o out.xml]
kdcp dkdm ... | kdcp certs init|show|export
kdcp batch run <project...>                         # headless queue: make each project in order
kdcp gui [--mode editor|player|batch|kdm] [path]    # explicit GUI launch, optionally opening a file
```

---

## 8. Phased roadmap

**KDCP 1.0 was declared on 2026-10-13** (user decision). Phases 0–8 are closed: what they built
is summarised below, and everything they left open or half done now lives in **Phase 10**. The
full task-by-task text of the old phases is in git history (before the 1.0 commit); the
progress log (§14) keeps the dated details. Phase 9 (other platforms) is unchanged.

### What 1.0 contains (Phases 0–8, closed)
| Phase | Delivered |
|---|---|
| 0 Bootstrap | Workspace in `src/`, crate scaffolding, branded eframe shell, `kdcp-core`, `xtask ci`. |
| 1 Engine foundations | `kdcp-image` (crop/fit/resize/place, colour, DCDM), `kdcp-audio` (resampler, channel matrix, R128), `kdcp-j2k` (OpenJPEG + inspector), media sources, testkit. |
| 2 DCP writing core | `kdcp-mxf` (OP-Atom picture/sound, MCA, ST 429-6 encryption, reader), `kdcp-crypto` (ST 430-2 certs, C14N, XMLDSig), `kdcp-dcp` (CPL/PKL/ASSETMAP/VOLINDEX, ISDCF names, reader, verifier). |
| 2.5 + 8 Fast J2K encoder | Native pure-Rust Part 1 encoder, the default: **2.0× OpenJPEG at 2K (36–37 fps), 2.25× at 4K (13.7 fps)** on the M1, PSNR within 0.1 dB. GPU Tier-1 code kept behind the `gpu` feature. |
| 3 Pipeline, project, CLI | `kdcp-project` (Film, playlist, reels, audio delay), `kdcp-pipeline` (BLAKE3 frame cache, markers, MCA, encryption), `kdcp-subs` (SRT/ASS/XML in, ST 428-7 out, burn-in), CLI `new/add/set/make/verify/info`. ≈3.2× DCP-o-matic. |
| 4 Engine + Editor | `kdcp-engine` (persisted queue, scheduler), `kdcp-ui` (tokens, widgets, monitor), shell, Editor mode with improved fit UI, undo/redo, kittest UI tests. |
| 5 Player | `kdcp-playback` (reel sequencer, decode ring, KDM decryption, audio-clock master), Player mode, player decryption cert. |
| 6 KDM | `kdcp-kdm` (all formulations, DKDM, cinemas DB, output templates), KDM mode, cross-mode KDM flows, CLI `kdm/dkdm/certs`. Accepted by DCP-o-matic. |
| 7 Batch + polish + packaging | Batch mode, full Preferences, Interop DCPs (incl. subtitle tracks), 3D (ST 429-10), VF/OV (incl. encrypted VFs and VF + OV verify), export to MP4/ProRes, `xtask package` (ad-hoc-signed arm64 `KDCP.app` + `.dmg`), native menu bar, single instance, Dock badge, notifications. Manual QA (§10) passed. |
| 8 (shipped parts) | Verifier Bv2.1 checks (annotation, hashes, picture sizes); `kdcp qc` (bitrate, audio levels, LUFS, phase; HTML/JSON); `kdcp edit` (metadata edit without the source); Player external subtitles and channel meters; Ketkino replaced FFmpeg (no FFmpeg in the app). |

**Lessons worth keeping** (from the closed phases):
- DCI JPEG2000 needs **MCT = 1**. Bv2.1 needs FFOC/LFOC always and FFEC/FFMC for features. The
  CPL `MainSoundConfiguration` must match the MXF MCA labels.
- Run all three oracles (ClairMeta, libdcp `dcpverify`, asdcplib); each caught bugs the others
  missed.
- Test media: FFmpeg's `-colorspace bt709` only *tags* a file; `generate_clip` converts with an
  explicit BT.709 matrix.
- dcpverify warns above about 230 Mbit/s per frame.
- DCP-o-matic 2 here is an Intel build under Rosetta and can wedge on abort: its oracle test is
  opt-in (`--ignored`) and runs under a timeout.
- Keep `target/` small (line-table debug info, no incremental) and delete scratch DCPs.

### Phase 8 — Bitrate control (reopened 2026-10-16 after the easyDCP benchmark; closed 2026-10-17)
**Delivered** (details in §14 and git history, commits `e609763` … this phase):
- **Default bandwidth 250 Mbit/s** (the DCI maximum) with a hard cap of 250, and an opt-in
  **"Enable higher bit rates"** (`dcp.higher_bitrates`, up to 500, like easyDCP): not
  DCI-compliant, so `make` warns (`j2k-over-dci`) and `verify`, `qc` and `dcpverify` still flag it.
  Native encoder only (the OpenJPEG backend stops at 250 and refuses it).
- **A real bug fixed:** `dcpverify` rejected every frame at 230–250 Mbit/s when one component
  held most of the energy (the per-component rate loop fell short and was never checked). Now it
  bisects on the component's own hulls, uses the absolute DCI component limit (1,041,666 bytes at
  24 fps) and errors if it still can't comply. Regression test:
  `luma_only_noise_stays_under_the_component_limit` (ignored, `--release`).
- **Constant-quality rate control** (`dcp.quality = standard | high | maximum`, default
  **standard**): a λ floor in rate control and in Tier-1's early stop. Standard was calibrated to
  easyDCP's output size on real footage: 439 MB in 50 s vs easyDCP's 426 MB in 60 s (60 s of
  Tears of Steel, 2K scope, M1); High 790 MB / 62 s; Maximum 1868 MB / 83 s. `dcpverify` 0
  errors and ClairMeta success on Standard output (2K and 4K). **4K** Standard is calibrated too
  (flat 3996×2160, 30 s of Tears of Steel 4K): 743 MB in 94 s against easyDCP's 739 MB in 123 s.
- **UI and CLI:** Editor DCP tab (Bandwidth, Quality, Higher bit rates with a warning, a size
  ceiling hint), Preferences defaults (bandwidth, quality), `kdcp set dcp.quality=…
  dcp.higher_bitrates=true`, `kdcp info`, `kdcp make` prints the achieved mean and peak,
  `kdcp qc --limit-mbps`, and the job summary shows mean and peak.
- **Encode cache version 2** (the encoder output changed).

**Lessons worth keeping**
- easyDCP's "250 Mbps" is a ceiling: it wrote 57 Mbit/s on real footage. A fill-the-budget
  default makes files 4× larger and 30% slower for no visible gain.
- Our own verifier and ClairMeta passed frames that DCP-o-matic's `dcpverify` rejected. Run all
  the oracles after any rate-control change, on hard content (luma-only noise found the bug).
- OpenJPEG itself stops at about 200 Mbit/s on such frames (component limit 1,041,666 bytes).
- Synthetic clips compress far below the budget; benchmark on real footage.
- Visual weighting (experiment, reverted): down-weighting the finest bands gave no measurable
  gain at 50, 25, 10 or 5 Mbit/s (PSNR, SSIM, MS-SSIM and VMAF within ±0.01 of plain MSE
  control, on an H.264-source clip). Not shipped; see Phase 10.

### Phase 9 — Other platforms (created 2026-10-10 at the user's request; not started)
- [ ] macOS Intel (x86_64) build and a universal `KDCP.app`: needs an Intel build host (or
      cross-compiled Ketkino and libs); then `lipo` the binaries.
- [ ] Windows build and installer (portable code behind `cfg`, wgpu DX12).
- [ ] Linux build and package (AppImage or .deb; wgpu Vulkan).
- [ ] Per-platform CI, config/cert paths via `dirs`, and platform equivalents of the macOS shell
      integration (menu bar, single instance, file association).

### Phase 10 — After 1.0 (created 2026-10-13; everything open from Phases 2.5–8, not ordered)
`[~]` marks items that are partly built; the note says what exists.

**Distribution and macOS shell**
- [ ] Developer ID signing and notarization (needs the Ketcom Apple Developer account, §12).
- [ ] Finder "Open With" / double-click on a running or fresh app (an Apple Event, not argv; the
      Info.plist document types are in place).
- [ ] "Keep rendering in background" with the window hidden.
- [~] Menu bar follow-ups (the native menu bar exists, `apps/kdcp/src/menu.rs`):
  - ⌘Z in a focused text field undoes the film instead of the field.
  - Cut/Copy/Paste in the Edit menu.
  - Per-mode `Mode::menus` from §7.0 (film items live in fixed menus today).
- [ ] Auto-update, i18n (es/en first).

**Encoding**
- [~] **GPU encoding.** Exists: `kdcp_j2k::gpu::GpuT1` (WGSL Tier-1, byte-identical to the CPU
      coder) and `GpuEncoder` (CPU/GPU split per frame), 7.4 fps on the M1 vs 16+ on the CPU
      (GPUa.md, "GPU Tier-1 spike"). Next ideas:
  - A cooperative kernel (one SIMD group per code block, MQ coder sequential), flag words in
    threadgroup memory, GPU ICT/DWT.
  - Benchmark on Pro/Max/Ultra GPUs; enable only when its self-benchmark beats the CPU.
  - **The GPU front end (ICT/DWT and the colour/resize before it) is Phase 14** (2026-12-11).
  - Then the old 2.5f/2.5g items: frames in flight, auto stage placement, `--encoder` flag and
    Preferences "Encoder: Auto / GPU / CPU / OpenJPEG", oracle tests per encoder, and
    `cargo xtask bench-encoders` for bigger Macs.
- [ ] Native encoder speed, round 3 (optional): Tier-1 context-modelling redesign, T2/rate-control
      remainder, a λ estimate for the first frames in flight. **Paused 2026-12-09:** Tier-1
      modelling is the only idea left and its payoff is uncertain; Phase 11 (sound) comes first.
- [ ] Optional grok encoder plugin (AGPL, separate download).
- [ ] `RemoteEngine` + headless `kdcp engine serve` (IPC over local or network sockets) so
      several KDCP nodes share frames.

**Verification and QC**
- [~] Verifier: QCD/quantisation checks, and a side-by-side dcpverify vs our verifier run on
      several real DCPs (the last attempt from the portable SSD didn't finish in 10 minutes).
- [~] **QC report** (`kdcp qc` exists). Still open: per-frame PSNR/SSIM against the source or a
      second DCP, worst frames with thumbnails, PDF export, and a QC button in the Editor (after
      Make DCP) and the Player.
- [ ] Interop 3D oracle run (ClairMeta/dcpverify on an Interop stereo DCP).

**Bitrate and quality (left over from Phase 8)**
- [ ] **Colour-managed quality comparison against easyDCP:** feed both encoders the same XYZ
      16-bit TIFF sequence (easyDCP's Standalone Transcoder with colour transform None) and
      compare decoded XYZ with PSNR/SSIM. Phase 8 matched easyDCP's size and speed, not its
      picture quality (colour handling differs, so decodes can't be compared directly).
- [ ] **Calibrate Standard/High on more material:** one source (Tears of Steel, H.264) was
      used at 2K and at 4K. Try a clean master, a grainy film scan and animation. (4K was
      calibrated on 2026-10-17, see §14: Standard λ 1380 at 4K vs 1024 at 2K. On 2026-12-09
      Standard's early-stop margin went 0.5 → 0.7 and λ was re-matched to the same sizes:
      990 at 2K, 1150 at 4K; High stays 256 / 345. GPUa.md round 3.)
- **Visual weightings** and **lossless, 12-bit and 4:2:2:** moved to **Phase 13** on
  2026-12-10.
- [ ] **Presets row** (250 / 150 / 100 / 50) in the Editor and Batch; a `dcpverify` oracle test
      (opt-in) on a noise clip at the default bandwidth.

**Editing existing DCPs:** moved to **Phase 12** (the current focus) on 2026-12-10.

**Player**
- [~] Display: the XYZ → RGB monitor conversion on a wgpu shader (CPU today, about 8 ms per 2K
      frame), choosing the fullscreen display, custom output colour conversion (Rec.709 and
      Display P3 exist).
- [ ] 3D preview: anaglyph / side-by-side (the Player shows the left eye today).
- [ ] An audio waveform on the timeline; a list of several subtitle/caption tracks.
- [ ] Professional output: Blackmagic DeckLink / UltraStudio SDI/HDMI (Desktop Video SDK), and
      10-bit DisplayPort/HDMI where macOS supports it.

**Editor and content**
- [ ] Subtitle font picker and appearance dialog (burn-in uses the bundled Liberation Sans with a
      fixed style today).
- [ ] CCAP closed captions, HDR/PQ input with tone mapping in the DCP
      path, an audio upmixer.
- [ ] DCP-o-matic project import.
- [ ] The Audio tab's mapping matrix is too narrow for 16 channels: the Lrs/Rrs columns (11/12) are
      cut off on the right, so a 7.1 source's back pair looks unmapped (found 2026-12-10 while
      taking README screenshots). Scroll horizontally or wrap.

**Audio codecs: innovate** (added 2026-12-09; only after Phase 11 ships on the native path)
- [ ] **Measure first:** audio decode as a share of `kdcp make` time (`bench_audio`, real makes).
      AAC/E-AC-3 decode is a few ms per second of sound, so the expected answer is **leave
      AudioToolbox as it is**. Go on only if the numbers show a real cost or a quality/feature gap.
- [ ] If it pays: NEON (Rust `core::arch::aarch64` intrinsics, or assembly where they fall short)
      in our own decoders' hot loops (IMDCT, SBR QMF banks, the AC-3/E-AC-3 transform), each
      checked against AudioToolbox and ffmpeg.
- [ ] Our own decoders for platforms without AudioToolbox (Phase 9): E-AC-3 from ETSI TS 102 366,
      HE-AAC SBR/PS, ALAC. Needs the AAC licence question answered again for those platforms.

**Delivery**
- [ ] Emailing KDMs (`lettre`); TMS upload (FTP/SCP).

**Competitive gaps vs easyDCP Creator+ 4.3.5** (found 2026-10-16 from its manual, changelog and
Standalone Transcoder; built 2026-10-17 except where marked)
- [x] **No-re-encode modes:** `dcp.reencode` = `if_necessary` (default) / `always` / `never`. A
      `.j2c`/`.j2k` folder or a DCP picture MXF is content (`Examined.j2k`); each frame whose
      codestream passes `inspect::dci_violations` for the DCP's profile and bit rate, whose piece
      is the container's size with no crop, offset, scale, fade or burned-in subtitle, is copied
      into the new MXF. Others are decoded (XYZ → P3 RGB) and encoded again; `never` stops with
      the reason instead. "Copy MXF" is the same path (frames are read and rewritten, so the DCP
      gets new keys and reels); reusing a whole existing DCP's track files is `kdcp edit` /
      `kdcp merge`. Encrypted or 3D source MXFs are refused with a pointer to those.
- [x] **Trim track files:** a trim only ever encoded (or copied) the frames the composition uses;
      now tested for copied J2K as well.
- [ ] **Standalone J2K transcoder:** *not built, by decision.*
- **Non-DCP outputs (IMF, 12-bit, 4:2:2):** decided against on 2026-10-17, then **reversed by the
  user on 2026-12-10**; now Phase 13.
- **Immersive audio (Atmos, IAB) tracks:** **Phase 15**, 2026-12-31.
- [ ] **DTS:X aux data tracks:** not built. Needs a real file: whether it is an IAB track like
      any other (then Phase 15 covers it) or its own format isn't settled by public documents.
- **Sign Language Video track (RDD 52):** moved to **Phase 13** on 2026-12-10.
- [x] **Mixed 2K/4K and 2D/3D in one DCP:** make each part as its own DCP, then `kdcp merge`
      (reels keep their own picture size and 2D/3D flag; the merge warns about the mix; our
      verifier passes it). Per-clip resolution inside one project is not supported.
- [x] **Merge CPLs, and an encrypted DCP as the basis of a new one:** `kdcp merge A B:1 -o OUT`
      (`kdcp_pipeline::merge`). Nothing is decoded, so encrypted DCPs merge and edit without
      their KDMs.
- [~] **Server compatibility switches:** done: `dcp.compat.interop_annotation_text` and
      `dcp.compat.wild_audio` (off writes a 5.1 layout label instead of MCA and drops the Bv2.1
      metadata). Not done: "CPL standalone attribute" (its meaning in easyDCP is unconfirmed).
- [x] **SRT converter:** fade-in and fade-out (`text.fade_in/out`, in SMPTE and Interop
      `FadeUpTime`/`FadeDownTime` and in burn-in), and `kdcp subs in.srt -o out.xml|out.mxf`.
- [ ] **Windows with GPU encoding (CUDA)** is easyDCP's GPU story; ours is Phase 9 and the
      parked `gpu` feature. Only revisit if CPU speed stops being enough.
- Where we are ahead (keep it that way): KDM and DKDM creation, batch queue and watch
  folders, QC reports, MP4/ProRes export, native arm64 without a demo watermark, open source.

### Phase 11 — Sound inputs: every common format (created 2026-12-09; closed 2026-12-10)
Every common sound source must work in a DCP: MP3, MP4/M4A, WAV, AAC and Dolby AC-3/E-AC-3. The
user chose this over more encoder speed on 2026-12-09. Tier-1 context-modelling is the only
encoder idea left, and its payoff is uncertain (GPUa.md round 3), so it waits (Phase 10). Decoding
lives in Ketkino (`ketkino/`, its own rules in `ketkino/PLAN.md`); KDCP-side work is in `kdcp-media`,
`kdcp-audio`, `kdcp-pipeline` and the Editor. Clean-room as always: implement from the specs. Don't
translate FFmpeg (LGPL), fdk-aac or the 3GPP/ISO reference code (non-MIT licences).

**Licences (checked 2026-12-09, not legal advice):**
- **AC-3:** the patents expired in 2017. Decoding is in scope.
- **E-AC-3:** the last US patent (US7516064) appears to have expired on 2026-01-30. This rests on
  press and Google Patents, not on a statement from Dolby. Decoding is in scope; re-check before
  release.
- **The word "Dolby" and its logos are trademarks** and need a licence. The UI, CLI, docs and
  website say **"AC-3"** and **"E-AC-3"**, never "Dolby", "Dolby Digital (Plus)" or a Dolby logo.
- **On hold (licence needed):** Dolby TrueHD and Dolby Atmos. This covers Atmos objects carried
  inside E-AC-3 (JOC) and Atmos/IAB authoring. An E-AC-3 stream with JOC is decoded to its 5.1/7.1
  bed, with a warning. *Packaging* a finished IAB track needs only public SMPTE standards and is
  Phase 15; nothing in it decodes or makes the bitstream.
- **DTS:** not asked for; out of scope.
- **AAC (LC and HE-AAC):** patent-pooled (Via LA) until about 2028 (baseline) and 2031
  (extensions). **Decided 2026-12-09 (§12, §13): AAC decoding and encoding go through Apple's
  AudioToolbox on macOS** (native, licensed by Apple). Our own `filmcraft-aac` code stays out of
  the shipped macOS path: it is kept for tests and for Phase 9 platforms, which need their own
  decision.
- **Native first, everywhere it exists.** On this Mac (macOS 15) AudioToolbox also decodes ALAC,
  AC-3, E-AC-3 (`'ec-3'`), HE-AAC v1/v2 (`'aach'`/`'aacp'`) and MP3 (`afconvert -hf`). So ALAC and
  E-AC-3 go through AudioToolbox first as well, with Apple holding the licences. Our own decoders
  come later and only if the native path falls short (Phase 10, "Audio codecs: innovate"). AC-3
  keeps our working, patent-free decoder; AudioToolbox is its cross-check.

**Where we are and what is missing** (audited in the code on 2026-12-09):

| Format | Containers | Works today | Missing |
|---|---|---|---|
| PCM | WAV/BWF, RF64, AIFF/AIFF-C, MOV/MP4 (`lpcm`, `sowt`, `twos`, `in24`, `fl32`, `ipcm`), MXF, MKV | Demux and decode | Corpus coverage: 8-bit, 32/64-bit float, RF64 > 4 GB, WAVE_FORMAT_EXTENSIBLE channel masks, the BWF `bext` time reference |
| MP3 | `.mp3`, MP4, MKV | nanomp3 (about 128 dB vs ffmpeg), gapless LAME delay/padding, exact trims | MPEG-2/2.5 low sample rates, mono, free format, ID3/APE tags at either end; reporting frames replaced by silence |
| AAC | ADTS `.aac`, MP4/M4A, MOV, MKV, TS | AAC-LC in our own decoder (to be replaced by AudioToolbox) | **AudioToolbox decode** (LC, HE-AAC v1/v2, multichannel); gapless (edit list, `iTunSMPB`); **AudioToolbox encode** for export |
| ALAC | MP4/M4A, MOV, CAF | Sample entry parsed | **AudioToolbox decode** |
| AC-3 | `.ac3`, MP4 (`ac-3`), MKV, TS, MOV | Decode, 74.8 dB vs ffmpeg | Cinema defaults: DRC (`dynrng`) is applied today; it must be off. Dialnorm is read but not reported. Lt/Rt (`dsurmod`) is not flagged. The channel order to MCA needs a test |
| E-AC-3 | `.ec3`/`.eac3`, MP4 (`ec-3`), MKV, TS | Sample entry parsed; our decoder refuses bsid 16 | **AudioToolbox decode** (S7 below) |

Tasks, in order:
- [x] **S0. Corpus and oracle** (done 2026-12-09, see §14). 51 files in
      `ketkino/testdata/corpus.toml` (PCM, MP3, AAC LC/HE/HE v2, ALAC, AC-3 acmods, E-AC-3 from
      the FFmpeg FATE suite incl. 7.1/AHT/SPX, and the 10 s sync set). `{corpus}` in generate
      arguments lets an entry start from another. Tests:
      `ketkino-codec/tests/sound_inputs.rs` (decode vs ffmpeg; lossless compared in the
      decoder's own sample format) and `kdcp-testkit/tests/sound_inputs.rs` (`make_dcp` on the
      sync set: length, beep offset, channel order, SNR). Each file is `Works` or `Gap("task:
      reason")`. `known_gaps_still_fail` makes a fix update the table. `survey` (ignored)
      prints everything. Baseline: 17 of 50 decode, and 5 of 9 sync files make correct DCPs.
      The new gaps it found are listed under each task below.
- [x] **S1. No silent sound tracks** (done 2026-12-10, see §14). Examine decodes the first frame
      of every audio stream and stores `ExaminedAudio::problem`. A sound-only file that can't be
      decoded fails at `add`. A movie is added with the problem shown: the `add` warning names the
      `kdcp set` keys, and the Editor shows it in the list ("sound not supported"), the Audio
      tab and the hints. `make` (and VF) stops before encoding while that stream is used.
      Ketkino: AAC refuses HE-AAC (explicit, or implicit at the first packet). In lenient
      reading, an unsupported audio stream fails until it has decoded; after that it counts as
      damage. Rejected audio packets and timestamp gaps (≤ 10 s) become silence of their
      length, so sync holds. The raw MP3 demuxer keeps the place of frames lost to damage.
      Decoders count concealed samples (`Decoder::concealed_samples`, readers,
      `MediaSource::concealed_audio_samples`). `make` reports the seconds concealed
      (`MadeDcp::concealed_audio_seconds`), warns above 1% (`MadeDcp::warnings`, printed by the
      CLI and the engine's job summary), fails when a source's sound is entirely concealed, and
      warns on digital silence. `kdcp qc` reads finished DCPs, so it can't see this; the make
      report is where it shows.
- [x] **S2. PCM, WAV and AIFF hardening** (done 2026-12-10, see §14). RF64 and BW64 are sniffed.
      Ketkino's `AudioInfo::channel_mask` (WAVE_FORMAT_EXTENSIBLE convention) is filled from a
      WAV's `dwChannelMask` (when it names one speaker per channel). KDCP carries it into
      `ExaminedAudio::channel_mask`, names the layout from it ("quad", "5.0 (back)", "7.1"…), and
      builds the default mapping from it with `ChannelMap::for_layout` / `from_mask`, in the
      project, the Editor and the sound pass. **Change:** with no rear-surround slots (a 5.1 or
      8-channel DCP), the back pair of a 7.1 source now folds into Ls/Rs at −3 dB together with the
      sides; before, it was dropped. The Editor labels the matrix inputs by speaker ("In 3 Lb").
      The BWF time reference reaches `ExaminedAudio::time_reference_seconds`, and the Audio tab
      shows it as "BWF start 10:00:00.000 (time of day; not applied)". 64-bit float, u8, 7.1
      and > 4 GB RF64 (a sparse 5 GiB file, read to its last sample) are tested.
- [x] **S3. MP3 remainder** (done 2026-12-10, see §14). The S0 "no audio with a cover picture"
      was a bad test file (the recipe's `-frames:v 1` cut the output to 0.06 s), not a decoder
      bug. The real bug: **the last frame was dropped when a tag (ID3v1, APEv2) followed it**,
      because the scanner only keeps a frame followed by a frame header. Trailing ID3v1 (and
      `TAG+`) and APEv2 tags are now stripped before the scan, and tags between frames don't
      count as lost frames. **Free-format MP3** (LAME `--freeformat`; ffmpeg can't decode it)
      now works: the demuxer measures the frame length from the next header, and the decoder
      holds back two packets instead of one so nanomp3 can do the same. Exact length, 129.7 dB
      against `mpg123`. MPEG-2/2.5 and mono already worked; a 22.05 kHz MP3 makes a correct
      48 kHz DCP (81.3 dB, 0 samples offset).
- [x] **S4. AAC through AudioToolbox** (done 2026-12-10, see §14). `ketkino-hw::audio` wraps
      AudioConverter (the one `unsafe` crate, `// SAFETY:` on every block). AAC on macOS always
      decodes there: it is the platform's decoder, not "hardware", so `KETKINO_HW=0` doesn't
      apply. **Change from the plan:** there is no error when it can't open. Our AAC stays
      reachable only in debug builds (`KETKINO_NATIVE_AUDIO=0`) and on other systems. LC, HE-AAC
      v1/v2 at the SBR rate (explicit, backward-compatible and implicit signalling), 5.1/7.1 (the
      converter's layout is reordered to the WAVE speaker order), ADTS (new raw demuxer). Gapless
      from the edit list and from **`iTunSMPB`**, which Apple's own tools write instead of an
      edit list. Seeks pre-roll two packets (HE-AAC's SBR needs the second). Damaged packets
      that AudioToolbox silently skips are reported, so sync holds. Export AAC is encoded by
      AudioToolbox (priming 2112 in the edit list; afconvert decodes it starting from 0, no
      click). Not done: writing `iTunSMPB` (see §14).
- [x] **S5. ALAC through AudioToolbox** (done 2026-12-10, see §14). The same decoder as AAC
      (`AtDecoder`), with the ALAC cookie taken from any of its forms (bare, or inside
      `frma`/`alac` atoms). Bit-exact against ffmpeg (16-bit stereo, 24-bit 5.1, sync 5.1).
      **A CAF demuxer** (Logic, GarageBand and `afconvert` export CAF): big-endian and
      little-endian PCM, ALAC and AAC (priming and length from `pakt`), the speaker mask from
      `chan`. Corpus: `pcm24be_51.caf`, `alac_51.caf` and `aac_stereo.caf` made by `afconvert`.
- [x] **S6. AC-3 for cinema:** found in S0: **raw `.ac3` files can't be opened** (no demuxer; AC-3
      in MP4/MKV/TS works). Add a raw AC-3/E-AC-3 demuxer (sync word 0x0B77, frame size from the
      header; for E-AC-3, group an independent substream with its dependent ones into one
      packet), shared with S7. Then: DRC off by default (a cinema mix must not be compressed). Show
      dialnorm in the content's Audio tab, and leave the level to the user's gain. Flag Lt/Rt
      stereo ("matrix-encoded surround, mapped as L/R"). Test L R C LFE Ls Rs → MCA for 5.1 and
      for every `acmod`, including 1+1 (dual mono: use the first program, with a warning).
- [x] **S7. E-AC-3 through AudioToolbox** (the same module, format `'ec-3'`). Feed whole sync
      frames, with the independent and dependent substreams together, so 7.1 comes out as one
      8-channel block. The MP4 `dec3`, MKV and TS paths already reach the decoder. Set the
      converter's dynamic-range compression to none, as in S6. JOC/Atmos objects are not
      rendered: the bed comes out, with a warning. Acceptance: the S0 numbers on 5.1 and 7.1
      files at 3 common bit rates. Our own decoder (ETSI TS 102 366) is not built now; it is in
      Phase 10, "Audio codecs: innovate".
- [x] **S8. Editor and CLI:** the Audio tab and `kdcp info` show codec, profile, layout, rate
      and the warnings above. The automatic channel matrix uses the decoder's layout for every
      new format (5.1 and 7.1 to the DCP's MCA labels; stereo to L/R). A test does this per
      format.
- [x] **S9. Close** (done 2026-12-10, see §14): fmt, clippy `-D warnings` and the tests in
      `src/` and `ketkino/`. One DCP per format (21 files) is clean in ClairMeta, dcpverify and
      `kdcp verify` (`every_format_passes_the_verifiers`). **Found and fixed:** in a
      16-channel 7.1 DCP the MCA labels and `MainSoundConfiguration` put Lrs/Rrs on channels
      9/10 while the sound is on ST 428-12 channels 11/12; the name said `51`; the Player
      dropped the back pair on 5.1/7.1 devices. `kdcp verify` now warns about speakers off
      their ST 428-12 channel. Listening to 5.1 and 7.1 in the Player is in §10, still to do
      by hand. K7's sound formats are ticked in `plan/ketkino.md`.

### Phase 12 — Editing existing DCPs (created 2026-12-10; after Phase 14's Metal test)
Change a finished DCP without its source: re-encode it at another bit rate or resolution,
decrypt or encrypt it, trim it, split or join its reels, and add, replace or remove its
subtitles. The output is always a new DCP. The user chose this on 2026-12-10, after Phase 11
closed. It is easyDCP Creator+'s main lead over us after KDMs: its "DCP edit" re-encodes, trims,
re-wraps and re-keys.

**What exists** (audited 2026-12-10):
- `kdcp edit` (`kdcp_pipeline::edit`) writes a new composition over the same track files
  (hard-linked), with a changed title, kind, ratings or markers, re-hashed and re-signed. It is
  CLI only.
- `kdcp merge` joins compositions, reel by reel, over the same files. Nothing is decoded, so
  encrypted DCPs merge without KDMs.
- A DCP picture MXF can be **content** (`j2k_source`): each frame is copied when it passes the
  DCI checks, otherwise decoded (XYZ → P3 RGB) and encoded again. Encrypted and 3D track files
  are refused.
- `kdcp_mxf::reader` decrypts a frame with a 16-byte key; `kdcp-kdm` opens a KDM with our
  certificate; `kdcp export --kdm` already plays an encrypted DCP into MP4.
- The pipeline writes encrypted track files with new keys and makes DKDMs and KDMs.
- `kdcp-subs` reads SRT, ASS and DCP XML, and writes ST 428-7 XML and timed-text MXF.

**Decisions** (record changes in §13):
- **The edit's base is one composition** (a CPL, and its OV for a VF). The output is a new
  folder with new CPL and PKL ids. A track file the edit doesn't change is hard-linked
  (copied across volumes) and keeps its asset id. A track file that changes gets a new asset
  id: the bytes differ, so it is a new asset.
- **Nothing is decoded that doesn't have to be.** Trim, split and join copy frames into new
  MXFs: J2K codestreams and PCM blocks are not decoded. Only E5 decodes and encodes pictures,
  and sound is never re-encoded.
- **Trims and splits rewrite the track files.** A reel never points into the middle of a file
  that another reel also uses, even though the CPL allows it with EntryPoint, because some
  servers don't accept it. A head or tail trim with nothing else changed only needs a new
  EntryPoint and Duration: E3 does that and offers the rewrite as an option.
- **Keys:**
  - Decrypting needs a KDM for our certificate (or a DKDM), valid now, for this CPL.
  - Encrypting makes new keys and a DKDM for our certificate, as `kdcp make` does.
  - Editing an encrypted DCP without a KDM is allowed only where nothing is decoded or
    rewritten: metadata, merge, CPL-only trims. Anything else asks for the KDM and keeps the
    output encrypted with new keys, unless decryption was asked for.
- **Re-encode stays in XYZ.** 2K↔4K and bit-rate changes decode to XYZ 12-bit, resize in XYZ
  and encode again, with no XYZ → RGB → XYZ round trip. The P3 conversion in `j2k_source`
  stays for content that is not a DCP.
- **Upscaling 2K → 4K** is allowed with a warning ("no detail is added"). Downscaling 4K → 2K is
  the expected case.
- Clean-room, as always: easyDCP, DCP-o-matic and libdcp are behavioural references only.
- **Ketkino:** no work there is expected. If any turns up (for example XYZ resize kernels it
  could share), it goes into `ketkinoChanges.md` per §0.9.

**Tasks**
- [x] **E0. Fixtures and acceptance.** Build a test set with testkit: plain and encrypted
      SMPTE DCPs, 2K and 4K, 1, 2 and 3 reels, 5.1 and 7.1 sound, subtitles in SMPTE and
      Interop, a 3D DCP, a VF over an OV, and a DKDM/KDM for each encrypted one. Write the
      acceptance helper every later task uses: our verifier, ClairMeta and dcpverify clean;
      `kdcp verify` with the KDM; frame-exact checks, where untouched frames are byte-identical
      to the source; sound sample-exact. Survey what `kdcp edit` and `kdcp merge` refuse today.
- [x] **E1. Decrypt.** `kdcp edit <dcp> -o <out> --kdm k.xml --decrypt`. Check the KDM's CPL id
      and validity window and that every key id is present (name any that are missing). Write
      plain track files frame by frame, without decoding; HMACs and MICs are checked on read and
      dropped from the output. The output passes every verifier, its frames match the source's
      decrypted bytes, and the CPL loses its KeyIds.
- [x] **E2. Encrypt and re-key.** `--encrypt` on a plain DCP. `--rekey` (new keys) on an
      encrypted one with its KDM. Both make new keys and a DKDM for our certificate; the KDM
      mode accepts the result. Round trip: plain → encrypt → decrypt is byte-identical to the
      source frames. The output opens in our Player with a KDM and, opt-in (`--ignored`), in
      DCP-o-matic Player.
- [x] **E3. Trim.** `--trim-start <tc|frames>` and `--trim-end`, on the composition timeline,
      across reels: a reel trimmed to nothing is dropped, and a reel shorter than 1 s is refused
      with the reason. CPL-only by default when nothing else changes; `--rewrite` writes new
      track files. Markers move with the trim: FFOC/LFOC and FFEC/FFMC are recomputed, and a
      marker cut off by the trim is dropped with a note. Subtitles are cut and re-timed. Works
      on encrypted DCPs without a KDM in the CPL-only form.
- [x] **E4. Reels: split and join.** `--split-at <tc>…` and `--join <a>-<b>`, plus `--reels
      by-length=20m`. Frames are copied into new MXFs for picture, sound and subtitles
      (subtitle events split or merged at the boundary, with their times rebased). Sound is
      split on the frame boundary, sample-exact, with no click: it is the same samples, only
      re-wrapped. Needs the KDM when the DCP is encrypted, and writes new keys.
- [x] **E5. Re-encode the picture.** `--bandwidth <Mbit/s>`, `--quality standard|high|maximum`,
      and `--resolution 2k|4k`. Decode J2K → XYZ 12-bit → resize (the container sizes map Flat
      1998↔3996, Scope 2048×858↔4096×1716, Full 2048↔4096) → encode with our rate control. The
      frame cache is keyed on the source frame hash and the settings, so a cancelled job
      resumes. Sound and subtitles are hard-linked, or copied frame by frame when reels change.
      Acceptance:
      - same resolution at the source bit rate: PSNR ≥ 45 dB in XYZ against the source decode;
      - 4K → 2K: within 0.5 dB of making the 2K from the original source, where the fixtures
        have one;
      - the new bit rate is within the rate control's usual margin;
      - every verifier is clean;
      - speed is noted against `kdcp make` from the source (the decode is extra).
- [x] **E6. Subtitles.** `--add-subs file.srt|.ass|.xml --lang es`, `--replace-subs`,
      `--remove-subs <lang|track>`. Split by reel and written as ST 428-7 MXF (SMPTE) or XML
      (Interop), with fonts. Encrypted when the DCP is, which needs its KDM for the content key
      id, or new keys. The ISDCF name's subtitle field and the CPL metadata are updated. Burned-in
      subtitles are not offered here: they need E5 plus the burn-in pass, which is a later item.
- [x] **E7. 3D, VF and Interop.** All of E1–E6 on a stereo DCP (both eyes, frame-exact) and on an
      Interop DCP. On a VF: edit the VF's own tracks and keep the OV references, or flatten to
      an OV with `--flatten`, given the OV's folder. Merge (`kdcp merge`) keeps working on
      every result.
- [x] **E8. Editor and Batch.** "Open DCP to edit…" in the Editor, as a new project kind
      (`Film::base_dcp`):
      - the reels on the timeline, with trim handles and split/join;
      - the tracks (picture, sound, subtitle languages) with add, replace and remove;
      - the encryption state and the KDM chooser (reusing the KDM mode's import);
      - the re-encode settings (DCP tab: bandwidth, quality, resolution).

      An edit runs as an engine job with progress, cancel and resume, and can be queued in
      Batch. `kdcp edit` takes all the flags from E1–E7, and `kdcp info` shows what an edit
      project will change. kittest smoke tests for the panel.
      (Done as `edit.kdcp`, a project file of its own, not `Film::base_dcp`: see §13.)
- [~] **E9. Close** (done 2026-12-31 except watching the result in the two players, §10): fmt, clippy `-D warnings` and `cargo test --workspace`. One output per
      operation (and per combination of re-encode + trim + subtitles + encrypt) through
      ClairMeta, dcpverify and `kdcp verify`. Manual QA (§10): play an edited encrypted DCP in
      our Player and in DCP-o-matic Player. Then a §14 entry with the numbers (PSNR, speed,
      sizes).

### Phase 13 — Parity with easyDCP Creator+ (created 2026-12-10; after Phase 12)
The user wants KDCP on a par with easyDCP Creator+ 4.3.5 for every feature in the README's
comparison table where it is behind. Phase 12 already covers one of them, **editing an existing
DCP without its source**. This phase covers the rest:
- visual weighting;
- lossless, 12-bit and 4:2:2 JPEG2000;
- IMF output;
- the sign language video track (RDD 52).

**Order.** The user listed them as: sign language, editing, IMF, visual weighting, lossless /
12-bit / 4:2:2. They are built in dependency order instead:
- The encoder modes (Q1, Q2) come first, because IMF's JPEG2000 profiles need them.
- Sign language video comes last, because it needs a VP9 encoder, which is the largest open
  question (Q4).

The other remaining gaps stay in Phase 10, not here: Atmos/DTS:X aux data, CCAP and GPU
encoding.

**Decisions** (record changes in §13):
- **Parity means doing what easyDCP does, checked by an oracle.** It does not mean matching
  its look. Each feature ships with a validator run (dcpverify, ClairMeta, Photon or asdcplib)
  wherever one exists.
- **Clean-room as always.** Kakadu, OpenJPEG's encoder internals, libvpx's encoder and Netflix
  Photon are behavioural references only. Photon (Apache-2.0) runs as an oracle, never linked.
- **Visual weighting is an option, not the default,** unless Q1 measures a gain. Phase 8's
  band-weight experiment showed none at 5–50 Mbit/s.

**Tasks**
- [x] **Q0. Gap audit.** Go through easyDCP Creator+ 4.3.5's manual and changelog, and the
      Standalone Transcoder, feature by feature against KDCP after Phase 12. Turn every "Yes |
      No" row of the README's comparison table into a task here or a decision not to build it.
      Collect sample outputs and validators:
      - **IMF:** Netflix Photon, plus easyDCP IMF packages if the demo makes them.
      - **Sign language:** an RDD 52 DCP from easyDCP or DCP-o-matic.
      - **Lossless:** the easyDCP Transcoder's output.
      - **Done (2026-12-31), from Fraunhofer's and easyDCP's public pages, not the manual.** IMF
        is not part of Creator+: it is a separate product (IMF Studio). Creator+ also lists Atmos
        and DTS:X packaging and rates up to 120 fps, which KDCP has no task for.
- [x] **Q1. Visual weighting.** Implement JPEG2000 visual weighting from ISO/IEC 15444-1
      (Annex J, CSF-based weights per subband) for a stated viewing distance, as easyDCP
      offers it ("improves quality at low bit rates").
      - **Setting:** `dcp.visual_weighting = off | cinema | <distance in picture heights>`, in the
        Editor, the CLI and Batch.
      - **Measure** at 25–100 Mbit/s on three kinds of footage (clean master, grainy scan,
        animation), against plain MSE rate control: VMAF, MS-SSIM, and a blind A/B on the
        Player in a dark room.
      - **Default:** off unless it measurably wins. Either way, `dcpverify` must stay clean.
      - **Done (2026-12-31)** except the blind A/B in a dark room, which needs a person. Off by
        default: it only gains on grain.
- [x] **Q2. Lossless, 12-bit and 4:2:2 JPEG2000** (easyDCP's Transcoder modes):
      - **Lossless:** reversible 5/3 wavelet and RCT, with no rate control. Not DCI-compliant,
        so it is only for archival masters and IMF; the DCP path refuses it with the reason.
      - **Bit depth and sampling:** 12-bit (and 10-bit) RGB or YCbCr output, and 4:2:2
        subsampling, for IMF and J2K sequences.
      - **Encoder:** extend the native encoder (`kdcp-j2k`): the 5/3 lifting, the RCT, the
        subsampled components, and the profiles in ST 422 / ISO 15444-1 Amd for broadcast and
        IMF.
      - **Acceptance:** lossless decodes bit-exact through OpenJPEG; 12-bit and 4:2:2 decode
        correctly through OpenJPEG and Kakadu-free oracles; speed is noted against the DCI path.
      - **Done (2026-12-31)** for IMF. Exporting a loose J2K sequence isn't built.
- [x] **Q3. IMF output** (SMPTE ST 2067), Application 2E first:
      - **Package:** a CPL with segments and sequences, an OPL, and the PKL and ASSETMAP.
      - **Track files:** J2K picture track files (ST 2067-5 / -21) using Q2's lossless or
        high-bit-rate profiles, PCM sound (ST 2067-2, including MCA), and IMSC1 timed text from
        our subtitle inputs.
      - **Supplemental packages:** versions that reference an original's assets, like VF/OV.
      - **Where:** a new crate `kdcp-imf`, reusing `kdcp-mxf` and `kdcp-crypto`. In the UI,
        "Output: DCP | IMF" in the Editor and Batch; on the CLI, `kdcp make --imf`.
      - **Acceptance:**
        - Netflix Photon reports no errors;
        - asdcplib reads every track file;
        - a package round-trips through `kdcp info`;
        - optionally, an IMF player (for example easyDCP Player+ or DaVinci Resolve, if
          available) opens it.
      - **Done (2026-12-31).** SDR only. Not checked in an IMF player.
- [x] **Q4. Sign language video track** (ISDCF RDD 52):
      - **What it is:** a VP9 video of the signer, carried in DCP sound channel 15
        (`DcpChannel::SignLanguage`) and packed into the PCM per RDD 52, with its padding and
        timing rules.
      - **Open question for the user (§12):** the **VP9 encoder**. Ketkino decodes VP9 but can't
        encode it, and VideoToolbox has no VP9 encoder. The options:
        - a clean-room VP9 encoder in Ketkino: large;
        - libvpx (BSD-3) through FFI: needs an `unsafe` exception like `ketkino-hw`, and a C
          build;
        - an existing VP9 file as input: no encoding at all, only checks.

        Start with the last option (bring your own VP9, checked for the RDD 52 profile and frame
        size). Add encoding once the user decides.
      - **Content:** in the Editor, a "Sign language video" content type, shown in the Player as
        a picture-in-picture.
      - **Acceptance:** dcpverify (libdcp checks sign-language tracks) and ClairMeta are clean,
        and DCP-o-matic Player and ours show the video.
      - **Done (2026-12-31)** with existing VP9 files. It is a film setting, not a content type.
        Not checked: DCP-o-matic Player, and ISDCF's own encoder and decoder scripts.
- [x] **Q5. Close:**
      - fmt, clippy `-D warnings` and `cargo test --workspace` in both workspaces;
      - an oracle run for each feature;
      - the README's comparison table updated, with every row KDCP now matches marked;
      - a §14 entry with the measurements (Q1 visual-weighting results, Q2 lossless sizes and
        speed, Q3 Photon output).

### Phase 14 — Metal acceleration test (created 2026-12-11; **closed 2026-12-31: kept, on by default**)
A time-boxed test of whether Apple's GPU (Metal) can speed up `kdcp make`. The user asked for it
on 2026-12-11 after the NEON work of round 3 gave nothing. It is a **test with a go/no-go gate**,
not a commitment to ship: if the gate fails, the numbers go into GPUa.md and the phase closes.

**What has already been tried on Metal** (wgpu runs on Metal, so these *were* Metal tests; read
GPUa.md before starting):
- **GPU Tier-1, one thread per code block** (2026-10-08): byte-identical, but 7.4 fps against
  16+ on the CPU. Splitting blocks between the GPU and CPU was slower than the CPU alone.
- **Cooperative GPU Tier-1 / MQ on the GPU** (R3.3, 2026-12-09): no-go on the M1. The MQ floor
  alone is 64–83 ms per 2K frame, against ~16 ms of all-core CPU Tier-1.
- **Do not reopen Tier-1 on the GPU in this phase.** It stays closed on the M1 until
  `gpu_mq_probe` is run on a Pro/Max Mac (GPUa.md R3.3).

**What has never been tried: the front end on the GPU** (old step 2.5d; GPUa.md R3.2 "then, on
the GPU"):
- One 2K frame on one thread (`bench_frontend`, after R3.2) takes 112.8 ms:
  - crop, resize, place and colour: about 24 ms;
  - ICT and DWT, inside the encoder: about 10 ms;
  - Tier-1, rate control and T2: the rest.
- So **about 30% of a 2K frame's CPU time** could move to the GPU, and **about 40% of a 4K
  frame's** (resize 27, place 9, colour 44, DWT 37 ms).
- Pipeline workers are CPU-bound, so CPU time freed goes to Tier-1. The ceiling is **about 1.4×
  at 2K and 1.7× at 4K** if the GPU did that work for free. Expect a fraction of that.
- **The frame is already on the GPU:** Ketkino decodes through VideoToolbox and converts
  YUV→RGB on the GPU (`kdcp-media/src/ketkino.rs`, `KDCP_GPU`). It then reads the frame back
  and the CPU does the rest.
- **GPU load is no longer the obstacle.** R3.3 measured only 2–3% CPU slowdown with the GPU
  busy. The 2026-10 hybrid was hurt by GPU Tier-1, not by GPU load in general.

**Decisions** (record changes in §13):
- **wgpu first, native Metal only if measured to pay.** wgpu (WGSL) is already in the tree. It
  shares Ketkino's device (`GpuConverter::from_device`) and takes VideoToolbox frames without a
  copy (`MetalImporter`). Native Metal (MSL through `objc2-metal`) is tried only if M2 shows
  wgpu's buffer copies or readback cost more than the kernels. It would give shared-storage
  buffers with no copy on unified memory, and SIMD-group operations. It also needs an `unsafe`
  exception like `ketkino-hw`, which is the user's call.
- **Output is not byte-identical to the CPU path.** The GPU sums floats in a different order,
  so a few quantised coefficients can differ by one step. Accept on quality instead:
  - PSNR within 0.02 dB of the CPU path;
  - size within 0.5%;
  - zero findings from dcpverify, ClairMeta and our verifier;
  - every frame decodes in OpenJPEG.
- **Behind a switch, off by default** (`KDCP_J2K_FRONTEND=gpu|cpu`), until M4 passes the gate.
- **Every timing follows the benchmark rules:** `vm_stat` Swapouts flat during the run (reboot
  if the machine is swapping), interleaved A/B pairs, 3 runs, OpenJPEG in the same session
  (GPUa.md "Resume here" item 5).

**Tasks** (stop at any failed gate; log every number in GPUa.md, under a new "Round 4 log:
Metal front end"):
- [x] **M0. Baseline.** On a freshly booted machine, with swap checked:
      - `bench_frontend` (1 thread) and `bench_encoders` at 2K and 4K;
      - real `kdcp make`, 60 s of Tears of Steel, at 2K Scope 150 Mbit/s and 4K Scope
        250 Mbit/s, Standard and Maximum.

      Re-derive the share of CPU time the GPU could take over, and the ceiling, from these
      numbers.
      - **Done 2026-12-31** on 30 s (2K) and 15 s (4K), not after a reboot; Swapouts stayed flat.
- [x] **M1. Ceiling probe (go/no-go before any shader work).** Add a test-only switch that feeds
      the encoder ready-quantised coefficients precomputed in RAM, so the front end costs the
      worker nothing. Run the real `make` with it.
      - This is the best any GPU front end can do.
      - **Gate:** under +15% at both 2K and 4K, stop here: log it and close the phase as a
        no-go.
      - **Passed 2026-12-31:** +65% / +42% at 2K (Standard / Maximum), +81% / +94% at 4K.
- [x] **M2. Kernel probe (one frame, no pipeline).** A new `kdcp-j2k` module `gpu::frontend`,
      behind the existing `gpu` feature. In WGSL:
      - the crop and Lanczos3 resize (port of our own CPU resize from R3.2) and placement in the
        container;
      - RGB→XYZ, gamma 2.6 and 12-bit (DCDM, matching `kdcp-image/src/colour.rs`);
      - the ICT, the 9/7 lifting DWT (all levels; 2K 5 levels, 4K 6), and quantisation with
        our QCD step sizes;
      - read back only the quantised code-block data, laid out as the encoder's gather expects.

      Add an encoder entry point that takes quantised coefficients and skips its own ICT, DWT
      and quantisation. A new example, `bench_gpu_frontend`, compares this path with the CPU one
      on ToS frames and reports:
      - the coefficient mismatches (count and largest);
      - the decoded PSNR difference;
      - GPU ms per frame;
      - the CPU time the submitting thread spends (encoding, waiting, readback).

      **Gate:** the GPU takes at most 50 ms per 4K frame (the GPU must keep up with about
      20 fps), and the CPU spends at most 20% of the CPU front end's time per frame on
      submission and readback.
      If readback or copies cost more than the kernels, test native Metal shared buffers here
      (see Decisions) before failing the gate.
      - **Passed 2026-12-31** with wgpu: 23 ms per 4K frame, 4% of the CPU front end's time.
- [x] **M3. Pipeline integration (behind `KDCP_J2K_FRONTEND=gpu`).**
      - **Done 2026-12-31**, except the first item below, which was dropped: conversion and readback
        cost about 13 ms of CPU per 4K frame out of about 390, so at best 4%. Every source
        is uploaded. Frames with burnt-in subtitles or fades use the CPU front end.
      - **Hardware-decoded sources:** the VideoToolbox surface goes through `MetalImporter` into
        the GPU front end, on Ketkino's wgpu device, with no readback of RGB.
      - **Software-decoded sources and still images:** upload once, then the same path.
      - **Frames in flight:** keep 2–3 frames on the GPU so its latency overlaps the CPU's
        Tier-1. The CPU workers do only gather, Tier-1, rate control and T2.
      - **Burnt-in subtitles:** composite on the GPU, or fall back to the CPU front end for
        those frames. Choose whichever is simpler, and say which.
      - **Encode cache keys:** must include the front-end kind, because the output differs.
      - **Fallback:** if there is no adapter, or any GPU error, use the CPU front end for the
        rest of the job, with a log line. A job never fails because of the GPU.
- [x] **M4. Measure and decide.** Real `kdcp make`, as in M0, run as A/B pairs. Also run a
      **sustained 5-minute make** with `powermetrics` running, to see thermal throttling when the
      GPU and CPU are both loaded (this matters on a fanless Mac). Then the oracles: dcpverify,
      ClairMeta, our verifier, OpenJPEG decode of every frame, and the PSNR and size limits from
      Decisions.
      - **Gate to keep it:** at least +10% on real `make` at both 2K and 4K, sustained, with every
        oracle clean.
      - **If it passes:** make it the default when an adapter exists and a quick self-benchmark
        at start agrees, and keep `KDCP_J2K_FRONTEND=cpu` as the way out. Add "Front end:
        Auto / GPU / CPU" to Preferences.
      - **If it fails:** leave the code behind the switch, like `GpuEncoder`, and record why.
      - **Passed 2026-12-31** (GPUa.md, round 4). `powermetrics` was not used (it needs root): speed over
        time and `pmset -g therm` stood in for it, on a Mac mini, which has a fan. A
        fanless Mac is still untested.
- [x] **M5. Close:**
      - fmt, clippy `-D warnings` and `cargo test --workspace`, with the `gpu` feature on and
        off;
      - a new test: the GPU front end against the CPU front end within the quality limits, which
        skips when there is no adapter;
      - GPUa.md: the round 4 log, the Status table (2.5d) and "Resume here" updated;
      - §2.4 and the README's speed numbers updated if the default changed;
      - a §14 entry with the gate results.

**Possible next Metal test, not part of this phase:** the Player's XYZ→RGB display conversion on
a wgpu shader (Phase 10, Player; about 8 ms per 2K frame on the CPU today). It's lower risk and
lower payoff, so it's worth doing if M2's kernels work out.

### Phase 15 — Immersive audio (IAB) packaging (created and built 2026-12-31; open for I6)
Put a finished immersive mix (an Atmos master delivered as an IAB track file) in a DCP. The user
approved it on 2026-12-31, ahead of Phase 14. KDCP packages the track; it doesn't make, decode or
play it (§8 Phase 11, licence notes). **The UI, CLI and docs say "immersive audio (IAB)".** The
`www.dolby.com` strings in the code are identifiers that the SMPTE standards require.

**Standards:** ST 2098-2 (bitstream), ST 429-18 (track file), ST 429-19 (DCP operational
constraints), ST 430-12 (sync signal), ST 430-1 (KDM key type and flags).

**Tasks**
- [x] **I1. Track file** (`kdcp-mxf`): read and write ST 429-18, plain and encrypted. asdcplib is the
      oracle in both directions.
- [x] **I2. Sync signal** (`kdcp_mxf::sync`): channel 14 carries the sound file's id and the edit
      unit number. Any new sound file gets a new signal.
- [x] **I3. Make:** `immersive_audio=<MXF>` (or several, in order). The file's rate, length and frames are
      checked before any encoding; 16 channels, channel 14 free. One track per reel, its own `MDEK` key,
      `FSKSync` in the sound configuration, `-IAB` in the name, and KDMs that switch off sound marks above
      channel 12.
- [x] **I4. Edit, merge, version files:** the track stays in step through trims, splits, joins and
      changes of keys. A merge warns when only some reels have it.
- [x] **I5. Verifier, Editor, Player info, CLI.** The verifier reads the sync signal and compares it with the
      sound file's id. The Player says the DCP has the track, and plays the 5.1/7.1 sound.
- [ ] **I6. Real material (needs the user):**
      - a DCP from a real IAB track file (everything so far uses synthetic, silent frames);
      - that DCP on a cinema server with an immersive sound processor, before anyone sells it.

### Phase 16 — DaVinci Resolve plugin (created 2026-12-31 at the user's request; for a future version, not started)
Make a DCP straight from Resolve's Deliver page, with no intermediate file. easyDCP does it as a built-in part
of Resolve (`libfraunhoferdcp.dylib` in the app bundle, seen in 20.0.1), which isn't open to others. Our way in is
Resolve's **IO Encode Plugin SDK**.

**Design**
- **It lives in this repository,** so the plugin and the engine always have the same version, tests and release.
  Move it out only if someone else maintains it, or it needs another licence or release schedule.
- **Connector** (`src/plugins/resolve/`, C++): a `.dvcp.bundle` that adds KDCP and its settings to the Deliver page,
  and passes on frames and sound.
- **Live input** (a new crate in `src/crates/`): receives them and makes the DCP through the usual pipeline.
- **KDCP runs as its own process, never inside Resolve.** Its memory guard may close the program (Phase 14), which
  would take Resolve down with it.
- **The SDK's files stay out of git:** no licence was found in the headers searched. The build uses the copy that Resolve installs
  (`/Library/Application Support/Blackmagic Design/DaVinci Resolve/Developer/CodecPlugin`).

**Known from the SDK's files, not tried yet:** 8- and 16-bit RGB (interleaved or planar) and YUV; a plugin can add its
own container; colour primaries, transfer and range are passed as properties; plugins go in Resolve's `IOPlugins` folder.

**Tasks**
- [ ] **R0. Prototype, before anything else:** appears in the Deliver page, receives frames, and reports their format,
      bit depth, colour, range and order. It must answer:
      - does it need Resolve Studio? (forum posts and MainConcept's page say so; not confirmed for current versions);
      - how can the output be a DCP folder, when Resolve expects one file?
      - which colours arrive, and are the tags right?
- [ ] **R1. Live input** and the link between the two processes: cancelling, errors shown in Resolve, a slow encoder
      holding Resolve back, and memory limits.
- [ ] **R2. Deliver page settings:** container, 2K/4K, quality, bandwidth, content kind and title.
- [ ] **R3. Sound:** channel mapping from Resolve's tracks, up to 7.1.
- [ ] **R4. Checks:** the same timeline through the plugin and through ProRes gives the same picture; the usual
      verifiers; speed against Resolve's own easyDCP.
- [ ] **R5. Install and remove** from the KDCP app, and the documentation.

**If the plugin route fails** (no Studio, or R0 finds a blocker): a Resolve script that renders ProRes and hands it to
KDCP. Blackmagic's scripting guide is also written for Studio.

---

## 9. Testing strategy
- **Unit tests** in every crate. Pure functions (fit math, colour, ISDCF naming, CipherValue
  packing, C14N) are heavily tested, with proptests where invariants exist.
- **Golden files** (`insta`): CPL, PKL, ASSETMAP and KDM XML with fixed IDs and times. MXF
  header metadata dumps.
- **Oracle tests** (`kdcp-testkit::oracles`): if `clairmeta`, `asdcp-info`, `xmlsec1` or
  `opj_decompress` are on PATH, run them on outputs and assert success. If not, skip with a
  log message. CI installs them.
- **Integration and E2E:** generated media → DCP → verify → play (headless frame decode) →
  compare decoded frame N to the expected bars (PSNR > 40 dB after XYZ→RGB).
- **Performance:** `criterion` benches for J2K encode, resize and colour. Record numbers in the
  progress log at each phase end.
- **UI:** `egui_kittest` smoke tests, plus the manual QA checklist (§10).

## 10. Manual QA checklist (passed for 1.0 on 2026-10-10; rerun before each release)
- [x] Feature DCP from a 2-hour 1080p ProRes: completes, ClairMeta clean, plays in
      DCP-o-matic Player and in ours.
- [x] Scope 4K from a 2.39 source with Fill at 102%: no black edges, readouts correct.
- [x] 25 fps PAL source → 24 fps DCP: runtime and audio pitch handled, no drift.
- [x] 7.1 mapping from a 10-channel WAV with custom matrix.
- [x] SRT subtitles, both as a DCP subtitle track and burned in.
- [x] Encrypted DCP + KDM for DCP-o-matic Player + KDM for our Player.
- [x] Batch: 10 trailers queued overnight, KDCP quit mid-queue and relaunched, and the queue
      resumes.
- [x] Mode flows: Editor → Make DCP → Play (Player mode) → Make KDM (KDM mode), all in one
      window with no lost state when switching back to Editor.
- [x] Branding: the **KDCP icon** (`kdcp-icon.svg`, Apple grid) shows correctly in Finder, the
      Dock, ⌘-Tab, Launchpad and the `.dmg`. The Ketcom logo appears only in About and
      credits. The header logo is
      yellow on the dark background. No blue accents are left over from FilmCraft.
- [x] Cancel and resume a Make DCP: the cache is reused.
- [ ] Edited DCPs (Phase 12): an encrypted DCP trimmed, re-reeled, re-subtitled and
      re-encoded to 2K plays in our Player and in DCP-o-matic Player with a new KDM; reel joins
      are seamless, with no picture or sound glitch.
- [ ] Sound inputs (Phase 11): in the Player, listen to a 5.1 and a 7.1 DCP made from AC-3,
      E-AC-3 (`eac3_71.mp4`) and AAC 7.1. Every speaker in its place, the 7.1 back pair heard
      (folded into the surrounds on a 5.1 device, in the stereo downmix on headphones), no
      clicks at the start or at reel joins.

---

## 11. Risks and mitigations

| Risk | Mitigation |
|---|---|
| MXF details are subtle (ULs, index tables, partitions) | Implement from SMPTE docs. Vendor or adapt FilmCraft's clean-room MXF writer. Test every output with asdcp-info and ClairMeta early (Phase 2). |
| XML C14N/XMLDSig has no mature Rust crate | We control our output format (canonical by construction). Write a focused C14N with tests against `xmlsec1`. |
| OpenJPEG speed | Phase 2.5: our own native + GPU encoder, plus frame parallelism and the encode cache. |
| GPU Tier-1 slower than expected (research shows modest gains) | Per-stage CPU/GPU placement, chosen by self-benchmark; the hybrid fallback rule in Phase 2.5 bounds the effort. |
| Our encoder produces non-conformant or worse-looking codestreams | Bit-identical GPU↔native tests, OpenJPEG decode of every frame, three conformance oracles, PSNR gate against OpenJPEG. |
| Media decode coverage gaps in Ketkino (AVI, 10-bit H.264 4:2:2…) | Sound gaps (HE-AAC, ALAC, E-AC-3) are Phase 11; others are listed in `plan/ketkino.md` K7 and fixed as users report them; the `ffmpeg` binary can pre-convert in the meantime. A gap must fail loudly, never write a silent track (Phase 11 S1). |
| Patents and trademarks on audio codecs (AAC pool, Dolby) | Phase 11 licence notes: AC-3/E-AC-3 decode only, never the Dolby name or logo; TrueHD/Atmos on hold; AAC licensing is an open question (§12). |
| Real-time 4K playback on CPU | Adaptive `reduce`, a prefetch ring, and GPU colour conversion. |
| Licence contamination from DCP-o-matic | Clean-room rule (§0.7), behaviour-only reference, and this documented decision. |
| Spec documents are paywalled (SMPTE) | Use the public SMPTE drafts and RDD 52, the ISDCF docs, DCI spec v1.4.x (public), and ClairMeta's rule set as references. |

## 12. Questions for the user
**Answered on 2026-10-08:**
1. Licence: **MIT** (§2.3).
2. Packaging: **a single app** with all four parts as modes (§5.1, §7.0).
3. Platform: **macOS** by default (§6). Windows and Linux are after v1.
4. Standard: **SMPTE first, keep Interop** as a supported variant (Phases 2 and 6).
5. Branding: logos and colours are supplied in `./image` (§2.5).

**Still open** (ask when the relevant phase starts; until then the defaults apply):
- **Apple Developer account** for Developer ID signing and notarization (Phase 7). Default:
  ad-hoc signing.
- **Facility and studio codes** for ISDCF names (for example `KET`). Default: empty, set in
  Preferences.
- **Public repository** URL (GitHub org/name) for `Cargo.toml` `repository` and CI. Default:
  none.
- **AAC on Windows/Linux** (Phase 9): macOS uses AudioToolbox (answered 2026-12-09, below).
  Other platforms need their own answer (Media Foundation on Windows; Linux has no licensed
  system codec).

- **VP9 encoder for sign language video (Phase 13, Q4).** Choose one:
  - a clean-room VP9 encoder in Ketkino, which is large;
  - libvpx (BSD-3) through FFI, which needs an `unsafe` exception and a C build;
  - only accept VP9 files made elsewhere.

  Default until answered: accept existing VP9 files only.

**Answered on 2026-12-09:**
6. AAC patent licence: **use Apple's AudioToolbox** for AAC decode and encode on macOS. Native and
   licensed by Apple; improve later (NEON, own code) only if it pays (Phase 10).

## 13. Decision log
| Date | Decision | Reason |
|---|---|---|
| 2026-10-08 | Rust workspace in `./src`, egui/eframe/wgpu UI, FilmCraft-style tokens | Brief + FilmCraft is MIT/Apache and built the same way |
| 2026-10-08 | FFmpeg for decode only, behind `MediaBackend` | FFmpeg can't make compliant DCPs; keeps a path to pure-Rust decode |
| 2026-10-08 | OpenJPEG for J2K behind `J2kEncoder` | Same as DCP-o-matic, BSD licence, DCI profiles supported |
| 2026-10-08 | Own MXF/XML/crypto in Rust (no asdcplib/libdcp FFI) | Pure-Rust goal, licence cleanliness, C++ FFI cost |
| 2026-10-08 | Licence **MIT** (user confirmed); clean-room vs DCP-o-matic | User decision; MIT-compatible with FilmCraft (MIT option) |
| 2026-10-08 | **Single app** `KDCP.app` / one `kdcp` binary; Editor, Player, Batch and KDM are modes (`kdcp-mode-*` crates); GUI by default, CLI via subcommands | User decision |
| 2026-10-08 | One in-process engine per app (`LocalEngine`) shared by all modes; persisted queue; IPC/remote engine moved to Phase 8+ | Follows from single app; still satisfies brief item 5 (one render engine all parts connect to) |
| 2026-10-10 | Ketkino (FFmpeg replacement) lives in `ketkino/` at the repo root, outside `src/` | Shared with a future encoder app; an exception to rule 1 of §0 |
| 2026-12-10 | `ketkino/` becomes a submodule of `github.com/jaimeket/Ketkino`, shared with Kicoder | Agreed with the Kicoder side; one engine, one history. KDCP's Ketkino work up to phase-11 S8 is in it unchanged; Kicoder's changes were merged on top (see `ketkino/PLAN.md`) |
| 2026-10-08 | macOS-only v1 (13+, Apple Silicon first, universal binary at packaging) | User decision |
| 2026-10-08 | SMPTE primary, Interop kept as a variant | User decision |
| 2026-10-08 | `danger` token `#E8664F` instead of FilmCraft's `#DC513D` | Contrast test: 4.47:1 on brand black fails AA |
| 2026-10-08 | Use native `/opt/homebrew` (arm64) via `src/.cargo/config.toml` env, not the Intel `/usr/local` brew | x86_64 libs can't link into arm64 builds; don't change the user's shell |
| 2026-10-08 | FFmpeg 9.0.2 + `ffmpeg-next` 9; OpenJPEG vendored by `openjpeg-sys` (2.5.3) | Current versions; static OpenJPEG means no runtime dep for encoding |
| 2026-10-08 | Image buffers interleaved RGB, not planar | Matches FFmpeg output and `fast_image_resize`; fewer copies |
| 2026-10-08 | Default colour preset Rec.709 = inverse BT.709 OETF | Parity with DCP-o-matic's Rec.709 preset |
| 2026-10-08 | JPEG2000 encoded single-threaded per frame, frames in parallel (rayon) | Scales better than OpenJPEG's internal threads; matches DCP-o-matic |
| 2026-10-08 | MXF layout cloned from asdcplib behaviour (BSD source read for crypto details) | Reference implementation; byte-compatible output is the safest interoperability bet |
| 2026-10-08 | Certificates with RustCrypto `rsa` + `x509-cert` builder instead of `rcgen` | rcgen needs aws-lc/ring for RSA; pure Rust keeps the build simple |
| 2026-10-08 | XMLDSig: C14N (no comments) + SHA-1 digest + RSA-SHA256 signature; one X509Data per cert | Matches libdcp; required by ClairMeta |
| 2026-10-08 | JPEG2000 MCT = 1 (ICT on) | DCI profile; libdcp verifier rejects MCT = 0 (corrects plan §4) |
| 2026-10-08 | Interop writing deferred to Phase 7 | SMPTE first (user decision); reader already tolerates Interop |
| 2026-10-08 | Three independent oracles: ClairMeta, libdcp dcpverify, asdcplib | Each caught bugs the others missed (e.g. MCT only by dcpverify) |
| 2026-10-08 | Two identities: `Icon Logo KDCP.svg` is the app icon (Dock, Finder, window, header mark); Ketcom `logo.svg` is for About and credits only | User decision: Ketcom is the creator, KDCP is the product |
| 2026-10-08 | New Phase 2.5: GPU-accelerated JPEG2000 encoder for Apple Silicon (wgpu/Metal), with our own native Rust Part 1 encoder as reference and fallback | User decision; OpenJPEG gives about 5.9 fps on the M1, and no Metal J2K encoder exists to reuse |
| 2026-10-09 | Phase 2.5 re-scoped to a fast CPU encoder (≥2× OpenJPEG); GPU acceleration moved to Phase 8+ | User decision after the GPU spike measured slower than the CPU on the M1 |
| 2026-10-08 | Backlog: QC report, re-encode/edit existing DCPs, Player extras (external subtitles, waveform, Blackmagic/10-bit output) | Gaps vs EasyDCP; user approved |
| 2026-10-08 | Brand: yellow `#EFC041` accent, black `#1A171B` panels, white; logos from `./image`; replaces FilmCraft blue | User-supplied branding |
| 2026-10-10 | FFmpeg removed from KDCP (K6); `kdcp-export` and all decoding on Ketkino | Ketkino met the K3/K4 acceptance; one engine, no LGPL bundle, smaller DMG |
| 2026-10-13 | **KDCP 1.0.0.** Phases 0–8 closed and condensed in §8; open and partly done items moved to Phase 10 | User decision: the current build is 1.0 |
| 2026-10-17 | Default bandwidth 250 Mbit/s (DCI max), after fixing the per-component limit; the editor 230 warnings removed | User asked for the DCI standard; `dcpverify` showed 250 was unsafe until the encoder enforced the component limit |
| 2026-10-16 | Phase 8 reopened for bitrate control; default stays best quality, user may lower it | User decision after the easyDCP benchmark: KDCP wrote about 2× the picture bytes and ran about 10% slower |
| 2026-12-09 | New Phase 11, sound inputs (MP3, MP4/M4A, WAV, AAC incl. HE-AAC, ALAC, AC-3, E-AC-3), is the current focus; encoder Tier-1 modelling paused | User decision: payoff of more encoder work is uncertain; sound must handle every common source |
| 2026-12-09 | AAC decode and encode through AudioToolbox on macOS; ALAC and E-AC-3 too; our own codecs off the shipped macOS path, innovation (NEON, own decoders) later and only if measured to pay | User decision: "native and safe first, then innovate". AudioToolbox holds the AAC and Dolby licences and already decodes every format we need |
| 2026-12-09 | Dolby: AC-3 and E-AC-3 decoding in scope (patents expired 2017 / apparently 2026-01-30); TrueHD and Atmos (incl. JOC objects) on hold; never use the Dolby name or logo | User: "if Dolby needs a licence, hold it". Decoding the old formats needs none; the trademark and Atmos do |
| 2026-10-16 | Compete with easyDCP Creator+: visual weightings, higher-bitrate/lossless and a speed target added to Phase 8; feature gaps listed in Phase 10 | User decision after inspecting easyDCP (Kakadu on CPU, CUDA GPU on Windows only) |

| 2026-12-10 | New Phase 12, editing existing DCPs (re-encode, decrypt/encrypt, trim, reels, subtitles, Editor UI), is the current focus; Phase 11 closed | User decision after Phase 11; the Phase 10 "Editing existing DCPs" items move there |

| 2026-12-10 | New Phase 13, parity with easyDCP Creator+: visual weighting, lossless/12-bit/4:2:2, IMF output, sign language video (RDD 52); editing existing DCPs stays Phase 12. Reverses "IMF and non-DCI outputs: decided against" (2026-10-17) and "sign language: not built" | User decision: be on par with easyDCP on every row of the comparison |

| 2026-12-11 | New Phase 14, a time-boxed Metal acceleration test of the encode front end (resize, colour, ICT, DWT, quantise on the GPU; Tier-1 stays on the CPU), run before Phase 12 with go/no-go gates (M1 ceiling ≥ +15%, M4 real make ≥ +10% at 2K and 4K) | User request after NEON gave nothing; the front end is the only part of the encode never tried on the GPU, while GPU Tier-1 is closed on the M1 (R3.3) |
| 2026-12-31 | Phase 12 is built before Phase 14 (the Metal test), which is still to do | User asked for Phases 12 and 13, to be on par with easyDCP |
| 2026-12-31 | An edit project is `edit.kdcp`, a saved `EditJob`, not a `Film` with a `base_dcp` | An edit shares almost nothing with a film (no content, fit or sound map); the same struct drives the CLI, the queue and the Editor |
| 2026-12-31 | Every edit position (trim, split, marker) is a frame of the source composition, and `--join` counts source reels; new subtitle files are timed from the start of the edited one | A position means the same alone or combined; a new subtitle file is made against the finished cut |
| 2026-12-31 | An edit is written to a hidden folder next to the output and moved into place when it is complete | A failed or cancelled edit never leaves half a DCP or destroys the one it replaces; the re-encoded frames stay there to resume |
| 2026-12-31 | Compositions with closed captions or AuxData (Atmos) are refused by `kdcp edit` | Our CPL model can't carry them, and they used to be lost without a word |
| 2026-12-31 | Rewritten encrypted tracks get new keys, linked ones keep theirs; the DKDM next to the result has every key | A key must not cover two different files |
| 2026-12-31 | 4K codestreams have 2 guard bits (2K keeps 1) | Bv2.1 asks for it; dcpverify flagged every 4K DCP we made |
| 2026-12-31 | Frames before time zero are decoded but never shown, from the first read on; frame cache version v3 | Edit lists of trimmed MOV/MP4 files hide them; showing them put the picture ahead of the sound |
| 2026-12-31 | Visual weighting is off by default | VMAF gained 0.1–0.9 on grain at 25–100 Mbit/s, nothing on clean footage or animation |
| 2026-12-31 | Sign language video is a film setting (`sign_language`: file and language), not a content type | It covers the whole DCP, has fixed rules, and nothing on the timeline (fit, trims, gain) applies to it |
| 2026-12-31 | A sign language block's header part is the WebM start (EBML, Segment, Info, Tracks) and its segment part one cluster, with running times | Works for decoders that join both parts and for those that send the header once, as ISDCF's reference decoder does |
| 2026-12-31 | KDMs for a DCP with sign language video always carry DCI's "no audio marks above channel 12" flag; our DKDMs carry it too | Marks would corrupt the data; ISDCF Doc 13 requires the flag |
| 2026-12-31 | `kdcp-j2k` writes IMF's reversible profiles with sublevel 0 only | SMPTE has essence labels for no other sublevel |
| 2026-12-31 | IMF is an output format of the film (`output_format`, with its own `imf` settings), not another project type | Content, timeline, sound mapping and subtitles are the same; only size, colour, coding and packaging differ |
| 2026-12-31 | IMF timelines run at the exact rate (24000/1001…); at 29.97 and 59.94 the end is padded with black, and segments cut, on every fifth frame | A frame has 1601.6 samples there, and a segment has to end on a whole one |
| 2026-12-31 | The CPL names Application 2E of 2016, or of 2020 for Rec. 709 at 12 bits | Only the 2020 edition allows that combination; players know the 2016 one best |
| 2026-12-31 | Rec. 709 video goes into a Rec. 709 IMF unchanged; other conversions use gamma 2.4 (BT.1886), unlike the DCP path's camera curve | Lossless masters must keep the source's values, and IMF viewers show gamma 2.4 |
| 2026-12-31 | New Phase 15, packaging finished immersive audio (IAB), built before Phase 14; DTS:X stays out | User: "yes, add Atmos packaging to the plan and build it". The standards are public and asdcplib is an oracle; no DTS:X file or document settles its format |
| 2026-12-31 | The sync signal's CRC starts after the sync word, against the text of ST 430-12 (6.2.6), which counts it in; the reader takes both | asdcplib and libdcp both do so, and they are what DCPs in cinemas are made with. To confirm on a real processor (I6) |
| 2026-12-31 | The name says `IAB`, not `ATMOS` | The ISDCF registry has replaced the old code |
| 2026-12-31 | `kdcp edit` now keeps immersive audio; closed captions and other AuxData are still refused | The CPL model carries it since Phase 15 |
| 2026-12-31 | IMF has no HDR, encryption, signing, 3D or subtitle fades | HDR needs PQ/HLG handling and mastering metadata in the whole colour path; encryption is not part of App 2E deliveries; IMSC1 has no fades |
| 2026-12-31 | A make stops itself when the system's swap grows by more than half the RAM, and ends the process if it hasn't stopped 10 s later | A decoder leak panicked the Mac. Decoded surfaces belong to the kernel, so our own memory use doesn't show them |
| 2026-12-31 | The same guard (now `kdcp-core/src/memory.rs`) covers the Player, the Editor's previews and screener export. Playback and previews compare with the last 5 minutes, not the start | User's request. A film runs for hours, and other programs' swap must not add up to a false alarm |
| 2026-12-31 | KDCP ends itself only if swap is still growing 10 s after the alarm, and the Editor first copies unsaved changes to `Recovered` in the project folder | Stuck work that isn't growing is no danger, and ending the app loses changes |
| 2026-12-31 | After a seek to a picture that isn't an IDR, software helps VideoToolbox again (it reverses part of Ketkino 104c330) | Without it some seeks gave the wrong pictures. It costs time: about 0.5 s per random seek in a 4K open-GOP file |
| 2026-12-31 | The next release is **1.1.0**, not a new 1.0 | User decision. 1.0.0 was tagged on 2026-10-13, and two different apps must not share a number |
| 2026-12-31 | New Phase 16, a DaVinci Resolve plugin, for a future version; it lives in this repository and runs KDCP as a separate process | User asked for it after easyDCP's integration in Resolve. One repository keeps plugin and engine on the same version |

## 14. Progress log
_Append entries as `YYYY-MM-DD — phase/task — result — notes (benchmarks, known issues)`._

- 2026-10-08 — Phase "Define architecture" — done — plan.md written; nothing in `src/` yet.
  Machine: Apple M1, 8 cores, rustc 1.93; FFmpeg not installed.
- 2026-10-08 — Plan revised with the user's answers: MIT, single app with four modes,
  macOS-only v1, SMPTE + Interop, branding from `./image` (§2.5). Next step: Phase 0.
- 2026-10-08 — Phase 0 / git init — done — local repo on `main` with `.gitignore` and an
  initial commit. There is no remote yet: `gh` is not installed, and the private GitHub repo
  still needs creating (see the README or ask the user).
- 2026-10-08 — Phase 0 — **done** — toolchain updated to rustc 1.99.
  - The workspace has 20 crates, plus `apps/kdcp` and `xtask`.
  - `kdcp-core` covers Rational, FrameRate (incl. `best_for`), DcpTime, Timecode, IdGen
    (Random and Sequential) and tracing init, with 15 tests.
  - `kdcp-ui` has the brand Tokens with a contrast test, resvg logo rendering, the header bar
    with mode tabs, and the `Mode` trait, `AppContext` and `NavRequest`.
  - The four mode crates are placeholder empty states.
  - `kdcp` opens a branded window (header, mode tabs, ⌘1–⌘4, status bar, app icon), and
    `kdcp gui --mode <m>` works. `cargo xtask ci` passes (fmt, clippy -D warnings, tests).
  - Notes: egui 0.36 uses `App::ui(&mut self, ui, frame)` and `egui::Panel::top/bottom(..).show(ui, ..)`.
    Fonts are still egui defaults; Inter and JetBrains Mono come with `xtask fetch-fonts` in
    Phase 4. AppContext has no engine or config yet (Phase 4).
  - **Next:** Phase 1. Install FFmpeg first: `brew install ffmpeg pkg-config openjpeg`.
- 2026-10-08 — Phase 1 — **done** — 75 tests pass; `cargo xtask ci` is clean.
  - Crates built: `kdcp-image` (25 tests), `kdcp-audio` (13), `kdcp-j2k` (10),
    `kdcp-media` (2 unit + 3 integration against real FFmpeg clips), `kdcp-testkit`
    (Phase 1 acceptance).
  - **Benchmark** (`cargo bench -p kdcp-j2k`, release, M1 4P+4E, 2K Flat 150 Mbit/s,
    synthetic noisy content, which is J2K's worst case): **0.85 s/frame on one core;
    48 frames in 8.1 s on all cores, about 5.9 fps** (5.1× speedup on 8 cores).
    - A 90-minute feature would take about 6 h at this rate. Measure real footage in
      Phase 3 (expected faster).
    - If it's still slow: grok plugin / own encoder / GPU (Phase 8), and check OpenJPEG
      build flags (the vendored C is compiled by `cc` at opt-level 2; try 3 + `-mcpu=native`).
  - Bugs found by tests and fixed:
    - Float rounding in resampler length (44100×48000/44100 → 48001); now integer maths.
    - Test media mislabelled 601 as 709 (see the Phase 1 gotcha).
    - FilmCraft's red failing contrast (Phase 0).
  - Moved: audio delay → Phase 3; sync pips → Phase 5; QCD parsing → Phase 2 verifier.
  - **Next:** Phase 2 (MXF writer, CPL/PKL/ASSETMAP, signing). First install the oracles:
    `pip3 install clairmeta` and `/opt/homebrew/bin/brew install xmlsec1` (asdcplib may need
    a source build).
- 2026-10-08 — Phase 2 — **done** — 114 tests pass; `cargo xtask ci` is clean.
  - New crates: `kdcp-mxf` (writer, reader, crypto, MCA), `kdcp-crypto` (certs, C14N,
    XMLDSig), `kdcp-dcp` (CPL, PKL, ASSETMAP, naming, reader, verifier). `kdcp-testkit` gained
    `dcp::build_test_dcp` and `examples/make_test_dcp.rs` (writes a signed 2K test DCP; add
    `--encrypt` for an encrypted one).
  - Plain and encrypted DCPs get zero findings from ClairMeta, dcpverify and our verifier.
    DCP-o-matic Player plays them.
  - Bugs found by the oracles and fixed:
    - UMID material-number byte order (klvwalk displays it swapped).
    - Partition-pack field offsets in the reader.
    - SHA-256 vs SHA-1 digest and the C14N variant (ClairMeta).
    - UTF8String vs PrintableString in certificate names.
    - MCT = 0 (dcpverify).
    - MainMarkers position and fields (dcpverify).
    - Missing Bv2.1 MCA labels (ClairMeta warning).
  - Deferred: Interop writing → Phase 7; QCD checks → later verifier work.
  - **Next:** Phase 3 (project model, transcode pipeline, CLI). It should reuse
    `kdcp_testkit::dcp::build_test_dcp`'s wiring as the template for `kdcp-pipeline`'s
    final stage.
- 2026-10-08 — Plan updated: the user added `image/Icon Logo KDCP.svg` as the app icon. The
  Ketcom `logo.svg` is now for About and credits only (§2.5). The code still uses the Ketcom
  logo for the window icon and header; switching it is the first Phase 3 task. Also added
  the Phase 3 marker (FFOC/LFOC, FFEC/FFMC) and MCA tasks that an earlier edit had silently
  missed.
- 2026-10-08 — Plan updated after the EasyDCP vs DCP-o-matic comparison:
  - **Phase 2.5 added** (GPU JPEG2000 encoding on Apple Silicon, focus phase with targets and
    a fallback rule). Phase 3 now starts after it.
  - Backlog gained the QC report, re-encode/edit of existing DCPs, and Player extras.
  - **Next:** Phase 2.5a (baseline on real footage).
- 2026-10-09 — **Phase 2.5 re-scoped (route B):** fast CPU encoder, target ≥2× OpenJPEG (≥38 fps
  2K, ≥13 fps 4K). GPU acceleration moved to the Phase 8+ backlog. Details in GPUa.md.
- 2026-10-09: **Route B progress.** The native encoder is now faster than OpenJPEG on the M1:
  - 2K Scope 150 Mbit/s: **27.9 fps vs 17.9 (1.56×)**, −0.08 dB.
  - 4K Scope 250 Mbit/s: **9.6 fps vs 5.6 (1.7×)**, −0.10 dB.
  - DCI-conformant (0 violations, CI oracles clean).
  - The work: Tier-1 rewrite (stripe-column flags, branch-free MQ), DWT/ICT vectorisation,
    rate-control indexing, and an early-stop quality fix.
  - The 2× target is not reached yet; GPUa.md "Resume here" lists what's left.
- 2026-10-09: **Phase 3 core done** (subtitles, `kdcp-subs`, still to do).
  - **Model and pipeline:**
    - `kdcp-project`: Film model, playlist and reels, `set` by path, `keys.kdcp`.
    - `kdcp-pipeline`: examine, the BLAKE3 frame cache, and the decode → workers → ordered
      writer picture path.
    - Audio: mixing with speed-change resampling, the channel matrix and MCA.
    - CPL markers: FFOC/LFOC are automatic, and FFEC/FFMC are required for features.
    - Signing uses a signer chain generated on first use in the config folder; encryption keys
      are reused from `keys.kdcp`.
  - **CLI:** `new`, `add`, `set`, `make`, `verify`, `info`.
  - **Oracles:** `kdcp-testkit/tests/pipeline.rs` and `apps/kdcp/tests/e2e.rs` pass our
    verifier, ClairMeta and dcpverify, for 2K, 4K Scope, two reels and encrypted.
  - **Performance (M1, 8 cores, 30 s of Tears of Steel 1080p → 2K Flat 24 fps 150 Mbit/s,
    decode to verified DCP):**
    - KDCP: **19.7 fps** (36.7 s).
    - DCP-o-matic 2 (`dcpomatic2_cli`, OpenJPEG): 6.2 fps (115.7 s). **About 3.2×.**
    - Re-make after a metadata-only change: 1.7 s (4.6%; acceptance needs < 10%).
    - The RGB→X'Y'Z' conversion was a quarter of the CPU (per-sample f64 `powf` for the
      DCDM encode). Replaced by a branch-free polynomial `dcdm_encode_fast`, exact except
      within 2e-3 of a code boundary. 160 → 25 ms/frame per thread.
  - **Findings:**
    - Stream-copied cuts carry pre-roll packets that an edit list hides (733 packets, 721
      frames). Examine now cross-checks the container frame count against duration × rate.
    - dcpverify warns for frames above about 230 Mbit/s. The Editor hints panel (Phase 4)
      should warn when the bandwidth is set above 230.
- 2026-10-09: **Phase 3 subtitles done; Phase 3 complete.**
  - **`kdcp-subs`:**
    - Import: SRT, ASS/SSA (styles, overrides, alignment), and SMPTE/Interop XML.
    - Export: SMPTE ST 428-7 XML.
    - Burn-in renderer (`ab_glyph`, white text with a black border).
    - Bundled Liberation Sans 2.1.5 (OFL), credited in ATTRIBUTION.md.
  - **`kdcp-mxf`:**
    - ST 429-5 timed-text writer and reader. The XML is in the body; fonts are in generic-stream
      partitions (BodySID 10+, OP1a label); encryption covers XML and fonts.
    - Structure identical to `asdcp-wrap`, including its 16 538-byte timed-text header.
    - asdcplib was rebuilt with Xerces-C (`/opt/homebrew/opt/xerces-c`, build dir `build3`),
      which it needs for timed text.
  - **Pipeline:**
    - Subtitle content is placed at 0 by default and overlays the picture.
    - One subtitle track per reel, with the CPL MainSubtitle `Language` and a
      `MainSubtitleLanguageList`.
    - The MDSK key lives in `keys.kdcp`.
    - The ISDCF subtitle field is derived from the content (upper case for a track, lower case
      when burned in).
    - Burn-in goes through the frame cache: the key includes the subtitles showing on that
      frame.
  - **Validator findings:**
    - dcpverify flags a zone offset in the subtitle `IssueDate` and a second namespace
      declaration; DCP-o-matic's own output gets both. We write a plain date-time and only the
      default namespace.
    - The 428-7 schema needs at least one `Subtitle`, so reels without subtitles get one blank
      subtitle spanning the reel. Bv2.1 needs a subtitle asset in every reel once any reel has
      one.
    - Without a KDM, dcpverify can't read encrypted subtitles and warns that it can't check
      them (expected).
- 2026-10-09: **Phase 4 core done.**
  - **`kdcp-engine`:**
    - A queue with a scheduler (`max_parallel_jobs`), events, and pause/resume/cancel/move.
    - The `jobs.json` queue is persisted; unfinished jobs return paused (interrupted).
    - `PipelineRunner` makes and examines.
  - **Shell:**
    - Jobs mini-indicator with popup controls.
    - Status bar showing engine state, threads and free space.
    - Preferences (`config.json`), About (KDCP and Ketcom identities, credits), the log viewer
      and a quit guard.
    - Inter and JetBrains Mono fonts.
    - Window and panel sizes persist.
  - **Editor:**
    - Content list and Video/Audio/Timed text/Timing tabs.
    - The improved Fit UI with readouts and presets.
    - DCP/Video/Audio/Markers/Metadata tabs.
    - A preview built by `kdcp_pipeline::preview::Previewer`: the same code as the DCP,
      including burn-in, with overlays.
    - Timeline, hints, jobs, undo/redo, and native file choosers via `osascript`.
  - **Tests:** kittest UI tests drive mode switching, the container/fit/undo/save flow, and Make
    DCP to a verified DCP.
  - **CI:** our hot crates are now optimised in dev builds, so CI takes about 3 minutes.
- 2026-10-09: **Phase 5 done.**
  - **`kdcp-kdm`:**
    - Builds, signs, parses, verifies, decrypts and validates KDMs (ST 430-1/430-3).
    - New in `kdcp-crypto`: by-ID XML signatures (`sign_ids`, `URI="#Id"` references) and
      RSA-OAEP.
    - OpenSSL (OAEP payload layout) and xmlsec1 (signature) agree with our output.
  - **`kdcp-playback`:**
    - Opens compositions (several folders for OV + VF) and decrypts with KDM keys.
    - Decode ring: parallel OpenJPEG, with display conversion and subtitle burn-in per frame.
    - Audio clock is master: cpal → CoreAudio, a null sink for tests, and a stereo or 5.1
      downmix.
    - The clock starts after a pre-roll; the resolution is chosen automatically during pre-roll
      from the measured decode time, and drops further if playback falls behind.
  - **Measured on the M1:**
    - Our 2K Scope DCP plays at full resolution with 0 dropped frames.
    - The official 4K Tears of Steel DCP (third-party) plays at half resolution with 0 dropped
      frames.
    - A DCP made by DCP-o-matic plays, subtitles included.
    - Picture and sound are aligned frame by frame in DCPs we make: a flash/beep clip shows 0
      mismatches over 72 frames.
  - **Player UI:**
    - CPL picker, Load KDM, Export certificate, scrub bar with reel marks.
    - Timecode jump, loop, quality and display choice, subtitles toggle.
    - Info panel, Verify report, dropped-frames counter, 1:1 and fullscreen.
    - Drop DCP folders or KDMs on the window.
    - UI tests: opening and playing a DCP, and an encrypted DCP that plays after a KDM loads.
  - **Disk:** the debug `target/` reached 31 GB and filled the disk. The dev and test profiles
    now use line-table debug info and no incremental caches (about 8 GB total). Scratch DCPs go
    in temp folders that are deleted afterwards.
- 2026-10-09: **Phase 6 done.**
  - **Backend (`kdcp-kdm`):**
    - Formulations: Modified Transitional 1, Multiple MT1, DCI Any (the SHA-1-of-nothing
      thumbprint) and DCI Specific. DCI formulations never write forensic-marking flags.
    - DKDMs: `build_dkdm` and `rekey` (a DKDM becomes a KDM for a screen).
    - The cinemas database (`cinemas.json`).
    - Output: file-name templates, a folder per cinema, a zip per cinema.
    - `kdcp_pipeline::kdm` finds a project's encrypted compositions and their keys, then builds
      the KDMs. It is shared by the CLI and KDM mode.
  - **UI and CLI:**
    - KDM mode: a tick-tree of cinemas and screens, the source picker, validity presets,
      formulation, output options and a live preview with per-screen warnings.
    - Editor: **Make KDMs…** and **Self-KDM** buttons.
    - Player: **Make KDM for this DCP…**.
    - CLI: `kdcp kdm`, `kdcp dkdm` and `kdcp certs init|show|export`.
  - **Acceptance:**
    - **DCP-o-matic accepts our KDM:** its decryption certificate is read from its generated
      `config.xml`. The KDM we make for that certificate lets `dcpomatic2_create` + `_cli`
      re-make our encrypted DCP with real picture. A KDM for any other certificate is refused
      ("not made for DCP-o-matic's decryption certificate"). This is automated in
      `kdm_oracle.rs` (opt-in: `cargo test -p kdcp-testkit --test kdm_oracle -- --ignored`); it
      stands in for DCP-o-matic Player, which decrypts with the same libdcp code.
    - Our Player plays with our KDM (`ui.rs`).
    - `xmlsec1 --verify` accepts the by-ID signature.
    - OpenSSL decrypts the key payload to the expected 138 bytes.
    - The round trip build → parse → decrypt gives the same keys.
  - **Not tested:** DCP-o-matic Player's GUI itself, and real cinema servers.
  - **Environment note:** DCP-o-matic 2 here is an Intel build under Rosetta. When
    `dcpomatic2_create` aborts (e.g. an encrypted DCP given without a KDM), the process can wedge
    in macOS crash handling: 0% CPU, immune to SIGKILL, and new runs may hang afterwards. Only a
    reboot clears them. So that oracle test is opt-in (`--ignored`), its commands run under a
    timeout, and its probe step uses plain media.
- 2026-10-09 — **Phase 7 (mostly done; open items below).**
  - **Batch mode** (queue UI over the engine, templates, "add files → one DCP each", `kdcp batch
    run`), **Preferences** (general, encoding, new-film defaults, notifications, certificates).
  - **Packaging:** `cargo xtask ffmpeg` builds an LGPL-only FFmpeg 9.0.2 into
    `~/.local/kdcp-tools/ffmpeg-lgpl` (Homebrew's FFmpeg is GPL and must not be bundled).
    `cargo xtask package` builds `dist/KDCP.app` (id `co.ketcom.kdcp`, min macOS 13, dylibs
    relinked to `@executable_path/../Frameworks`, ad-hoc codesigned, licences included) and
    `dist/KDCP-<ver>-<arch>.dmg`. `dist/` is gitignored.
  - **Interop output** validated by our verifier, ClairMeta, dcpverify (`--ignore-bv21-smpte`)
    and a klvwalk diff against `asdcp-wrap` without `-L` (`interop_oracle.rs`).
  - **Export** DCP → MP4 (VideoToolbox H.264 + AAC) or ProRes MOV (`kdcp-export`).
  - **VF** referencing OV assets (`Film.reference`, `vf.rs`).
  - **3D** (`stereo.rs`, ST 429-10 writer/reader, `MainStereoscopicPicture`).
  - **Open in Phase 7:** Interop subtitle tracks (DCSubtitle XML + fonts); encrypted VFs; a
    verifier mode for VF + OV; universal binary (the x86_64 build needs an Intel build host or
    x86_64 LGPL FFmpeg and libs: run `cargo xtask package` on each architecture meanwhile);
    native menu bar, single instance, Finder "Open With", Dock badge and background rendering
    (all need AppKit/winit hooks, planned for Phase 8); Developer ID signing and notarization
    (waiting for the Ketcom Apple Developer account); the manual QA checklist (§10).
- 2026-10-10 — **Encoder speed work closed (user decision).** Native encoder is 2.0× OpenJPEG at 2K
  (36–37 fps) and 2.25× at 4K (13.7 fps) on the M1, with quality and conformance unchanged;
  details in GPUa.md. GPU encoding stays parked in Phase 8+. Remaining Phase 7 leftovers:
  Interop subtitle tracks, encrypted VFs, VF + OV verifier, universal binary, native-Mac
  niceties, Developer ID/notarization (needs the Apple Developer account), manual QA (§10).
- 2026-10-10 — **Interop subtitle tracks done.**
  - `kdcp_subs::write_interop` writes `DCSubtitle` XML (4 ms ticks, no underline: the Interop
    schema has none). Each reel gets `<subtitle-id>/subtitle.xml` + `font.ttf`, listed in the
    PKL/ASSETMAP as `text/xml;asdcpKind=Subtitle` and `application/ttf` (the type libdcp knows).
  - Works for `kdcp make` and for VFs of Interop OVs. Encrypted Interop subtitles are refused
    (Interop has no encrypted XML): burn in, or use SMPTE.
  - The Player reads plain-XML subtitle assets. ClairMeta, dcpverify (`--ignore-bv21-smpte`) and
    our verifier are clean (`interop_subtitle_tracks_are_xml_plus_font`). fmt, clippy and the
    workspace tests pass.
  - Remaining Phase 7 leftovers: encrypted VFs, VF + OV verifier, universal binary, native-Mac
    niceties, Developer ID/notarization (needs the Apple account), manual QA (§10).
- 2026-10-10 — **Encrypted VFs and VF + OV verification done; Phase 9 created.**
  - **Phase 9 (new, not started):** Intel/universal binary, Windows and Linux, as asked. They
    are no longer Phase 7 leftovers.
  - **Encrypted VF:** only the VF's new sound/subtitle tracks are encrypted, with its own keys in
    its `keys.kdcp`; the OV's assets keep the OV's keys. KDM mode / `kdcp kdm` for a VF carry the
    VF's keys and say the OV's KDM is needed too (`project_source`). Interop VFs can't encrypt
    subtitle tracks (refused).
  - **Verifier:** `kdcp_dcp::verify::verify_with_references(vf, [ov], …)`, `kdcp verify <vf>
    --with <ov>`. Borrowed assets must exist in the OV, with the CPL hash equal to the OV's PKL
    hash. The Player's Verify checks each opened folder with the others as references.
  - Tests: `encrypted_version_file`, and `version_file_references_the_ov` now also verifies. fmt,
    clippy, workspace tests pass.
  - **Remaining Phase 7:** native-Mac niceties (menu bar, single instance, Finder Open With, Dock
    badge, background rendering), Developer ID/notarization (needs the Apple account), manual QA §10.
- 2026-10-10 — **Single instance and Dock badge.**
  - `apps/kdcp/src/instance.rs`: the first GUI launch listens on `kdcp.sock` in the config
    folder; a later `kdcp` / `kdcp gui <path>` sends its paths there and exits, and the running
    window opens them (projects → Editor, DCPs → Player, KDM XML → Player) and takes focus.
    Stale sockets are replaced; `KDCP_ALLOW_MULTIPLE=1` turns it off. Tested (unit tests, and by
    hand: the second launch exits in 50 ms).
  - `platform::set_dock_badge` (objc2, the only `unsafe`, macOS only) shows the unfinished job
    count on the Dock icon. Not checked on screen from here.
  - **Still open (need AppKit hooks winit 0.30 lacks):** Finder "Open With"/double-click on a
    running or fresh app (an Apple Event, not argv; the Info.plist document types are in place),
    the native menu bar (`muda`), and "keep rendering in background" with the window hidden.
- 2026-10-10 — **Phase 8: verifier Bv2.1 gaps.** Added (SMPTE only): CPL and PKL AnnotationText
  must equal the CPL's ContentTitleText (`cpl-annotation-mismatch`, `pkl-annotation-mismatch`),
  every CPL asset needs a `<Hash>` (`cpl-asset-no-hash`), and the picture size must be one of the
  six Bv2.1 sizes (`picture-size`). On the third-party Tears of Steel 4K DCP our verifier now
  reports the same problems dcpverify did (no hashes, 4096×1714, no Bv2.1 metadata). Our own DCPs
  stay clean (workspace tests, ClairMeta and dcpverify oracles). **Not done:** QCD/quantisation
  checks (nothing to compare against yet), and a fresh side-by-side dcpverify run: it didn't
  finish in 10 minutes reading the DCP off the portable SSD, so I stopped it.
- 2026-10-10 — **Phase 8: QC report, first slice.** `kdcp qc <dcp> [--kdm f] [--json] [--html f]
  [--no-hash]` runs the verifier and `kdcp_playback::qc::analyse`: picture bitrate (mean, peak,
  top 10 frames, frames over 250 Mbit/s), per-channel peak, clipping and silence, integrated and
  per-reel LUFS, true peak, L/R phase, and A/V length per sound frame. Exits 1 on errors; HTML
  and JSON output. Test: `qc_measures_picture_and_sound`. Run on the third-party Tears of Steel 4K
  DCP (17 616 frames, read from the portable SSD, 6.6 min): mean 146.8, peak 180.0 Mbit/s; -14.3
  LUFS, true peak +2.2 dBTP, clipping on all six channels (the film's own mastering); plus the
  Bv2.1 verifier errors from the previous entry. **Not done:** image PSNR/SSIM and worst-frame
  thumbnails (needs the source or a second DCP), PDF export, a Player/Editor button.
- 2026-10-10 — **Phase 8: Player extras, first slice.** "Add subtitles…" / "Remove added" in the
  Player (SRT, ASS or DCP XML shown over the composition, burned with the DCP's own subtitles;
  `Composition::add_external_subtitles`), and per-channel peak meters with hold and decay in
  the side panel (`Composition::sound_levels`, `Playback::levels`). Tested in
  `qc_measures_picture_and_sound` (levels, add/clear subtitles); the Player UI tests still pass.
  **Open:** waveform on the timeline, a separate list of several subtitle tracks, custom output
  colour conversion (the Player has Rec.709 and Display P3), DeckLink/SDI output. Meters not
  looked at on screen from here.
- 2026-10-10 — **Phase 8: edit a DCP without its source, first slice.** `kdcp edit <dcp> -o
  <new folder> [--title] [--kind] [--rating A=L|none] [--marker LABEL=FRAME] [--remove-marker]
  [--unsigned] [--copy]` (`kdcp_pipeline::edit::edit_dcp`): a new composition (new id, issue date,
  Bv2.1 title/annotation kept equal) over the same track files, hard-linked (copied across
  volumes or with `--copy`), re-hashed and re-signed. Works for encrypted DCPs (keys and key ids
  untouched), Interop (fonts travel with the subtitle XML) and VFs (the OV's assets stay
  referenced). Test `edits_a_dcp_without_its_source`: our verifier, ClairMeta and dcpverify
  accept an encrypted edit (dcpverify rightly flagged my first test edit that moved LFOC off the
  last frame). **Open:** re-encoding (bitrate, 2K↔4K), encrypt/decrypt with a KDM, trim/join
  reels, adding or replacing subtitles.
- 2026-10-10 — **Editor preview was slow: measured, fixed, FFmpeg was not the cause.** Bench:
  `cargo run -p kdcp-pipeline --example preview_bench -- <media>` (M1, Tears of Steel).
  - Before (dev build, what `cargo run` gives): 1080p 16 fps, 4K 4 fps. FFmpeg itself decodes the
    4K clip at 540 fps with threads (176 fps on one thread), so it was never the limit.
  - Causes, all in our code: (1) `kdcp-media`, `kdcp-pipeline` and the Editor ran at opt-level 0
    in dev builds (decode+convert 20 vs 65 fps); (2) swscale RGB conversion with
    `ACCURATE_RND | FULL_CHR_H_INT` costs 3× (22 vs 60 fps at 4K); (3) the preview resized a
    full-size float copy of every frame to the full container, then box-downscaled it again.
  - Changes: dev opt-levels for those crates; `FfmpegSource::open_fast` (quick conversion,
    previews only: encodes are unchanged, so output bytes and cache keys are the same);
    `Previewer::new_scaled` (frames at a power-of-two fraction of the container, same geometry)
    with `kdcp_image::place::prepare_frame_preview` (crops as a view, resizes 16-bit samples
    bilinear); libavcodec frame threading on for all video decoding.
  - After (dev build): 1080p 140 fps, 4K 46 fps through `Previewer`; the full-size path used by
    DCP encodes is untouched (1080p 41, 4K 12 fps there, with the accurate conversion).
  - **Decision:** no Rust rewrite of FFmpeg and no GPL switch. Nothing measured points at FFmpeg;
    LGPL FFmpeg linked dynamically already lets the MIT app ship. Revisit only if profiling shows
    decode itself limiting (e.g. 8K, ProRes 4444 4K): the next step would then be VideoToolbox
    hardware decode through FFmpeg, not a new decoder.
- 2026-10-10 — **KDCP now decodes with Ketkino (plan/ketkino.md K3).** `kdcp-media` has a
  `KetkinoBackend`; `open_movie` / `open_movie_preview` choose between it and FFmpeg
  (Preferences → Media → Decoder, or `KDCP_DECODER`); the default tries Ketkino and falls back to
  FFmpeg for what it can't decode. Editor preview of 4K H.264 went from 46 to 182 fps. The earlier
  decision above ("no Rust rewrite of FFmpeg") is superseded by the user's request for Ketkino; the
  numbers and details are in plan/ketkino.md §12.

- 2026-10-10 — **K6: FFmpeg removed from KDCP.** `kdcp-export` now encodes with Ketkino (H.264 on
  VideoToolbox with a software fallback, AAC; ProRes 422 HQ with 24-bit PCM; MP4 and MOV with fast
  start); `kdcp-media` lost its FFmpeg backend, `DecoderChoice`, `KDCP_DECODER` and the Preferences
  "Decoder" row (old preference files still load: unknown keys are ignored); `ffmpeg-next`, `cargo
  xtask ffmpeg`, the bundled dylibs, `FFmpeg-LGPL.txt` and the `ATTRIBUTION.md` line are gone.
  The A/B decoder test (`media_ab.rs`) was deleted; the others run on Ketkino only. The `ffmpeg`
  binary stays as a test oracle and clip maker (`KDCP_FFMPEG`). **Measured:** `otool -L` on
  `KDCP.app` lists system libraries only (0 libav*, `Contents/Frameworks` empty); DMG 25.5 MB →
  16.7 MB, app 55 MB → 40 MB. `cargo xtask ci` (fmt, clippy `-D warnings`, all tests) passes; the
  export tests read the file back with Ketkino's demuxer and decode it with ffmpeg without errors.
  **Not done:** the media items of the §10 manual QA need a person at the app and were not run.
  Earlier entries and checked boxes above that mention FFmpeg describe what was true then.

- 2026-10-10 — **Manual QA (§10) run by hand and passed**, all items checked. One cosmetic bug
  found: while a DCP job ran, the header's jobs indicator (title, progress bar, detail) drew at
  the top left over the logo. Cause: the running-job block used a bare `ui.vertical` inside the header's right-to-left
  layout, which starts at the left edge of the free space. It now sits in an explicit 200 px
  box (`allocate_ui_with_layout`), and the right-hand group has its own right-to-left scope.

- 2026-10-10 — **Native macOS menu bar** (`apps/kdcp/src/menu.rs`, `muda` 0.17, macOS only).
  KDCP (About, Settings ⌘,, Services, Hide, Quit ⌘Q), File (New ⌘N, Open ⌘O, Save ⌘S, Close
  Window), Edit (Undo, Redo), Jobs (Make DCP ⌘M, Make DCP in Batch Converter), Go (Editor, Player,
  Batch, KDM on ⌘1–⌘4, Full Screen), Window, Help (Show Log). Installed in the eframe creator, so
  tests build the shell without it. Shell-level items are handled in `Shell::pump_menu`; film items
  go to the active mode through the new `Mode::on_command` and are greyed out by `Mode::handles`
  (e.g. Save only when dirty). Quit goes through the same unsaved/running-jobs guard as the window
  close. Checked: the app launches and System Events lists the menus; not clicked through by hand.
  **Known gap:** the menu now owns ⌘Z, so Undo in a focused text field undoes the film, not the
  field. Cut/Copy/Paste are not in the Edit menu yet (⌘C/⌘V still reach egui). The per-mode
  `Mode::menus` from §7.0 is not built; film items live in fixed menus.

- 2026-10-13 — **KDCP 1.0.0.** Workspace version 0.1.0 → 1.0.0 (`src/Cargo.toml`; the app
  bundle and DMG take it from there). §8 cleaned: Phases 0–8 condensed into a "What 1.0
  contains" table plus lessons; every open or partly done item (Phase 2.5 GPU steps, the shell
  leftovers, Developer ID/notarization, the Player monitor shader and display picking, 3D
  preview, verifier QCD, QC/edit/Player-extras remainders, the backlog) moved to the new
  Phase 10. Phase 9 unchanged. Entries above describe the plan as it was at the time.

- 2026-10-16 — **Benchmark vs easyDCP Creator+ 4.3.5; Phase 8 reopened.** Apple M1, 16 GB, 60 s
  synthetic clip (testsrc2, 2048×858, 24 fps, ProRes 422 HQ, stereo 48 kHz), scope, short, cold
  encode, KDCP on the Ketkino + native J2K path. easyDCP (demo, CPU 8 cores, 250 Mbit/s setting):
  54 s to the external SSD, then 36 s and 37 s to the internal SSD. KDCP: 40.1–41.1 s (5 cold
  runs), about 35–36 fps; a repeat run takes about 1.2 s from the frame cache; verify 0.4 s.
  Picture: KDCP 708,312,367 bytes (94.4 Mbit/s mean, 99.5 peak) vs easyDCP 356,803,695 (about
  47.6 Mbit/s); sound identical at 51,885,646 bytes. KDCP is slower by about 10% but writes about
  twice the picture data. Quality not conclusive (PSNR against the source about 22 dB for both,
  from the XYZ round trip; direct KDCP-vs-easyDCP decode 28 dB, affected by colour handling and
  the demo watermark). Next: bitrate control, §8 Phase 8.
- 2026-10-16 — **easyDCP Creator+ 4.3.5 inspected.** `libfraunhoferdcp.dylib` (Fraunhofer IIS)
  embeds **Kakadu** (`kdu_*` symbols, "with Kdu encoder"); on macOS the encoder is CPU only
  (log: `[999] [CPU] CPU (8 Cores)`); GPU encoding is CUDA on Windows only (manual). Vulkan/
  MoltenVK is used by the preview engine, not for encoding. The Standalone Transcoder offers
  visual weightings (CPU only), higher bitrates, lossless, 12-bit, 4:2:2, colour transforms and
  no-re-encode modes. New Phase 8 tasks (visual weightings, higher bitrates and lossless, speed
  target) and a Phase 10 competitive-gaps list. Kakadu itself is commercial and closed, so it
  is not an option for an MIT project.
- 2026-10-16 — **Default bandwidth 150 → 200 Mbit/s.** Tried 250 first; on a 10 s noise clip
  (2K scope, M1) `dcpverify` raised "image component too large" on all 240 frames at
  `bandwidth_mbps` 230 and 250 (mean 229.5 Mbit/s, component 0 about 1.19 MB; limit 1,041,666),
  while `kdcp verify` and ClairMeta passed. 150/200/220 were clean (means 147.5/187.5/187.5).
  Default is now 200 (`Film::default`, Preferences); tests updated; `cargo test` passes for
  kdcp-project, kdcp-mode-editor, kdcp-ui and the kdcp-testkit pipeline suite. Not yet rebuilt
  into `KDCP.app` or committed. Also corrected the Phase 8 premise: `dcp.bandwidth_mbps` already
  existed (cap 250); at 50 Mbit/s the benchmark clip took 34.5 s, 372 MB, faster than easyDCP.
- 2026-10-17 — **Phase 8 started: default 250 Mbit/s, component-limit fix.** (1) Default
  bandwidth 150 → 250 (`Film::default`, Preferences); tests updated (two fixtures that relied on
  150 now set it explicitly). (2) Bug found by `dcpverify` on a luma-only noise clip at 230/250:
  240/240 frames "component too large" (1,194,335 bytes vs 1,041,666). The native encoder's
  per-component loop (λ ×1.05, 8 attempts) fell short and never checked. Now: bisect on the
  component's own hulls, `max_component_bytes()` = the DCI limit (80% of the 250 Mbit/s frame,
  not 80% of the user's target), and `Err` if a component is still over. New ignored test fails
  on the old logic (1,076,731 bytes) and passes now. (3) Results: noise and RGB-noise clips,
  200 and 250: 0 `dcpverify` errors (means 199.7–199.9); chroma noise at 250: mean 248.9,
  0 errors, 240 "close to 250" warnings. Side effect: at 200 the encoder now uses the budget
  (199.7 mean) where it used to stop at 187.5. (4) Benchmark clip (60 s, 2K scope, M1):
  41.0–42.7 s at 250 (about 34–35 fps), 33.5–34.0 s at 50 Mbit/s (about 43 fps), unchanged.
  (5) `cargo fmt`, `clippy --workspace -D warnings` and `cargo test --workspace` pass.
  Not done: `KDCP.app` not rebuilt; nothing committed; the other Phase 8 tasks are open.
- 2026-10-17 — **Phase 8: default-bitrate rebuild and real-footage bitrate sweep.** Committed
  (`e609763`) and rebuilt `src/dist/KDCP.app` + `KDCP-1.0.0-aarch64.dmg` (ad-hoc signed;
  `/Applications/KDCP.app` not replaced). Real footage: Tears of Steel, 60 s from 6:00 of the
  1080p H.264 file, as ProRes 422 HQ 1920×800 (`~/Documents/KDCPbench-real/tos60.mov`), 2K scope,
  M1, cold encode, one run each:
  | `bandwidth_mbps` | time | picture | mean Mbit/s | PSNR vs 250 | SSIM vs 250 |
  |---|---|---|---|---|---|
  | 250 | 78.2 s (18.4 fps) | 1868 MB | 249.2 | (reference) | |
  | 150 | 63.9 s (22.5 fps) | 1119 MB | 149.3 | 59.0 dB | 0.9990 |
  | 100 | 56.6 s (25.4 fps) | 745 MB | 99.3 | 57.6 dB | 0.9986 |
  | 50 | 58.0 s (24.8 fps) | 371 MB | 49.5 | 54.7 dB | 0.9975 |
  Findings: real footage fills the budget at every setting (unlike the synthetic test pattern),
  so 250 costs 78 s: 36% longer than 100 and double the bytes, for about 3 dB PSNR. Time stops
  falling below 100 Mbit/s (56.6 vs 58.0 s: decode and conversion dominate). The source is
  H.264, so all of these are close to transparent; a high-quality source would show more.
  PSNR/SSIM compare decodes of our own DCPs through the same pipeline (Y/U/V in the ProRes
  export); they say nothing about easyDCP. The easyDCP run of this clip is still to do.
- 2026-10-17 — **Phase 8: opt-in higher bit rates.** Modelled on easyDCP's "Enable Higher Bit
  Rates" checkbox (250 Mbps default, up to 500). `J2kParams::allow_higher_bitrate`
  (`with_higher_bitrates`, cap 500, no DCI frame/component limits when on), `DcpSettings::
  higher_bitrates` (default off, `max_bandwidth_mbps()`), `make` validation with a hint
  ("set dcp.higher_bitrates=true …"), Editor checkbox with a warning, `kdcp info` note, verifier
  option `allow_higher_bitrate` (frames over the DCI size become Warning `j2k-over-dci`, other
  checks unchanged), encode-cache version bumped to v2 (the component-limit fix changed output).
  Checked end to end on a 2 s real-footage slice: 400 without the flag is refused; with it
  `make` succeeds (exit 0) with 3 warnings (mean 357, peak 399 Mbit/s); 500 works; 600 is
  refused; standalone `kdcp verify`, `kdcp qc` and `dcpverify` flag the DCP as over the limit.
  Tests: params (cap, component limit), set (`dcp.higher_bitrates`), pipeline (project and
  encoder constants agree); fmt, clippy and `cargo test --workspace` pass. Not covered by a
  unit test: the verifier's `j2k-over-dci` path (only the end-to-end run). Not tested: playback
  of a higher-bitrate DCP in the Player.
- 2026-10-17 — **easyDCP on the real clip.** Same `tos60.mov` (60 s, 2K scope, 24 fps), easyDCP
  Creator+ 4.3.5 demo, setting 250 Mbps, force re-encode, CPU 8 cores, internal SSD: **60 s**,
  picture 425,740,196 bytes (`qc`: mean 56.8, peak 103.8 Mbit/s), sound 51,885,646 bytes (same
  as ours). KDCP at 250 (v1.0.0 + Phase 8 default): 78.2 s, 1868 MB, mean 249.2. KDCP at
  100 / 50: 56.6 s / 58.0 s, 745 / 371 MB. So at a similar size (50 Mbit/s) KDCP is on par
  (58 s vs 60 s), but easyDCP's 250 is a ceiling, not a target: it encodes to a quality level.
  Our encoder always fills the budget, so the 250 default makes files 4.4× larger and 30%
  slower than easyDCP's on this content. New Phase 8 task: constant-quality rate control.
- 2026-10-17 — **Phase 8: quality-driven rate control (Standard / High / Maximum).** User
  decision: the default must match easyDCP's size and speed; filling the bit budget is an option
  ("Maximum"), not the default. (True lossless, 5/3 reversible, is a different non-DCI path and
  stays a separate task.) `kdcp_j2k::Quality` (library default Maximum, so old callers are
  unchanged) with a λ floor: rate control uses `max(λ from the budget, floor)`, and Tier-1 can
  skip every pass below the floor from the first frame (cut = max(hint, floor) × margin).
  Project: `dcp.quality = standard | high | maximum` (`JpegQuality`, default **standard**), Editor
  combo, `kdcp info`. The bandwidth stays the ceiling. Calibration on `tos60.mov` (60 s, 2K
  scope, M1), floor λ: 512 → 80 Mbit/s, 768 → 71, **1024 → 58.7 (439 MB)**; easyDCP wrote
  426 MB (56.8). Presets: Standard λ 1024, High λ 256, Maximum no floor. Results, one cold run
  each, on the same clip:
  | preset | time | picture | mean / peak Mbit/s | PSNR / SSIM vs Maximum |
  |---|---|---|---|---|
  | Maximum | 83.3 s (17.3 fps) | 1868 MB | 249.2 / 249.3 | reference |
  | High | 61.7 s (23.3 fps) | 790 MB | 105.4 / 172.1 | 57.9 dB / 0.9986 |
  | **Standard** | **50.0 s (28.8 fps)** | **439 MB** | **58.7 / 115.1** | 55.8 dB / 0.9979 |
  | easyDCP (250 setting) | 60 s | 426 MB | 56.8 / 103.8 | not comparable (colour) |
  So Standard is about the same size as easyDCP and about 17% faster (50 s vs 60 s), and 40%
  faster than Maximum at a quarter of the size. Standard output: `dcpverify` 0 errors and 0
  warnings, ClairMeta success. Tests: `Quality` ordering, set paths, an encoder test (Standard
  under half of Maximum's bytes and above 35 dB, High between them); fmt, clippy and the
  workspace tests pass. Caveats: calibrated on one clip (Tears of Steel, H.264 source); a clean
  or grainy source will land at other bitrates, which is the point of a constant quality; the
  λ values are in the encoder's internal units and may need re-tuning if the transform or
  weights change; "similar quality to easyDCP" is not measured (only size).
- 2026-10-17 — **Phase 8 closed.** Last pieces: `kdcp make` prints and returns the achieved mean
  and peak bitrate (`MadeDcp::picture_mean_mbps/peak`, also in the engine job summary);
  `kdcp qc --limit-mbps` (QC and the verifier check against the chosen limit, so a DCP made with
  higher bit rates can pass its own check); Preferences default quality; Editor size-ceiling
  hint; the OpenJPEG backend refuses higher bit rates (it stops at 250, measured: 250.0 mean on
  a 400 target) and ignores Quality (hover note). Checks: native at 400 with the opt-in: mean
  340, peak 399 Mbit/s; `qc` flags it at the default limit and passes it at `--limit-mbps 500`.
  **4K check** (10 s of Tears of Steel 4K, scope 4096×1716, Standard / High / Maximum): 218 /
  247 / 247 Mbit/s mean, 28.6 / 29.7 / 30.1 s (8.4 / 8.1 / 8.0 fps), `dcpverify` 0 errors and 106
  "close to the limit" warnings on Standard; Standard barely helps at 4K (it is budget-limited),
  so 4K needs its own calibration against easyDCP (moved to Phase 10). **Visual weighting
  experiment** (finest bands down-weighted, 240 frames of Tears of Steel, vs a Maximum 250
  reference): at 50 / 25 / 10 / 5 Mbit/s PSNR 56.33→56.45, 53.75→53.80, 49.81→49.77,
  46.22→46.26; SSIM within 0.0001; VMAF 99.92→99.92, 99.81→99.82, 98.81→98.80, 94.77→94.75: no
  gain, reverted, moved to Phase 10. Not done (moved to Phase 10 with the data): colour-managed
  comparison with easyDCP, more calibration footage, 4K calibration, true lossless, presets row,
  a `dcpverify` oracle test at the default, bitrate re-encode in `kdcp edit`. Checks: fmt, clippy
  `-D warnings` and `cargo test --workspace` pass.
- 2026-10-17 — **4K calibration against easyDCP.** Clip `tos4k30.mov`: 30 s (720 frames) of Tears
  of Steel 4K (3840×1714, ProRes 422 HQ). easyDCP 4.3.5 demo, 250 Mbps, force re-encode, CPU 8
  cores, SMPTE 24 fps: **123 s** (2:03), picture 738,703,569 bytes (`qc` mean 197.0, peak 248.4
  Mbit/s), sound 25,951,246 bytes; it chose a flat 3996×2160 container (letterboxed; not scope),
  `dcpverify` 0 errors, 101 "instantaneous bit rate close to the limit of 250" warnings. KDCP
  4K, same flat container, Standard with the 2K λ (1024): 95.4 s, 807,866,230 bytes (mean 215.4):
  9% larger. λ scan at 4K: 1280 → 754 MB (201.1 Mbit/s), 1536 → 717 MB (191.3), 2048 → 642 MB
  (171.1). Set Standard λ at 4K to 1380 (`Quality::lambda_floor(profile)`, High stays a quarter):
  **743,130,151 bytes (mean 198.2, peak 248.1) in 94.2 s vs easyDCP's 739 MB in 123 s: the same
  size and 23% faster**; High 905 MB / 98.8 s (4K is budget-limited, so High is close to Maximum:
  Maximum 906 MB / 94 s in the earlier scope-container run). `dcpverify` 0 errors and 146 "close to
  the limit" warnings on our Standard output (easyDCP's: 101); `kdcp verify` OK. Also checked in
  scope 4096×1716: Standard 786 MB / 86 s with the 2K λ. Caveat: one clip. fmt, clippy
  `-D warnings`, `cargo test --workspace` pass.
- 2026-10-17 — **Competitive gaps vs easyDCP (first pass).** Built: JPEG2000 copy modes
  (`dcp.reencode`, `kdcp-pipeline::j2k_source`: `.j2c` folders and DCP picture MXFs as content,
  per-frame conformance check, copy or decode + encode; `make` prints "N copied"), `kdcp merge`
  (several compositions into one over the same track files, FFOC/LFOC rewritten, one of each other
  marker kept, warnings for mixed sound, picture sizes, 2D/3D and subtitle coverage; also the way to
  mix 2K/4K and 2D/3D), compatibility switches (`dcp.compat.*`), subtitle fades (SMPTE/Interop
  fade times and burn-in opacity, cache keys include the opacity) and `kdcp subs`. Editor: "JPEG2000
  content" and "Server compatibility" in the DCP tab, "Fade" in the content's Timed Text tab.
  Tests: `kdcp-testkit/tests/competitive.rs` (copy is byte-identical and reports copied/encoded
  counts; always/never/fade behave; trimmed J2K; compat; merge; mixed 2K/4K/3D) and a subtitle fade
  unit test. Not done, with reasons in §8: Atmos and sign-language tracks (no oracle), IMF
  (decided against), standalone transcoder (excluded), "CPL standalone attribute" (meaning
  unconfirmed). Caveats: a decoded J2K frame is converted through P3 and clips beyond the P3 gamut
  and above the 48 cd/m² white; a copy is checked for the DCI profile but not for temporal bit
  rate (a stream under the per-frame limit passes).
- 2026-12-09 — **Phase 11 S0: sound corpus and oracle.** Ketkino corpus +51 files (PCM
  u8/f32/f64/s24 7.1/RF64/`in24`/`twos`; MP3 MPEG-2/2.5/ID3 cover; AAC 5.1/7.1/44.1k/ADTS; HE-AAC
  v1/v2 via `aac_at`; ALAC M4A/CAF; AC-3 mono/LtRt/3.0/2.1/quad/5.1 raw and MP4; E-AC-3 FATE
  samples (7.1 dependent substream, AHT, SPX) and ffmpeg 5.1 at 192/384/640k, 7.1 remuxed to
  MP4/MKV/TS; a 10 s sync set in every format). No E-AC-3 7.1 encoder exists here (ffmpeg stops
  at 5.1; macOS decodes only), hence the FATE files. **Decode vs ffmpeg: 17 of 50 pass**: PCM
  bit-exact (except RF64, not sniffed), MP3 126–129 dB, AAC-LC 75–88 dB, AC-3 in MP4 77.6 dB.
  **End to end (`make_dcp`): WAV, PCM MOV, MP3 48k/44.1k and AAC-LC 5.1 give exact length, 0
  samples beep offset, the right channels, SNR 159/159/126/100/83 dB.** Gaps found:
  HE-AAC silently wrong (962 samples early, 3 dB SNR), AAC 7.1, raw ADTS, ALAC, CAF, raw AC-3 and
  E-AC-3, E-AC-3 decode, RF64 sniffing, MP3 with an ID3 cover (no audio); ALAC fails at make,
  not at add (S1). `cargo fmt` also reformatted `kdcp-image/src/resize.rs` (left from R3.2).
- 2026-12-10 — **Phase 11 S1: no silent sound tracks.** See the S1 entry in §8 for the design.
  Tests: `ketkino-codec/tests/sound_inputs.rs::damaged_audio_is_concealed_and_counted` (3000
  damaged bytes: AAC 144000 = 144000 samples with 8192 concealed; MP3 132300 = 132300 with 6912;
  the MP3 lost 6 frames without a trace before) and `kdcp-testkit/tests/sound_inputs.rs`
  (HE-AAC and ALAC sound files fail at add; a movie with HE-AAC sound is marked, make stops,
  and makes with `use_audio` off; 3% damage in an MP3 gives 0.31 s concealed, a warning and an
  exact 10 s track; a silent WAV gets a warning). Known probe differences (HE-AAC rate, E-AC-3
  in TS, the MP3 cover stream) are pending, with their tasks, in `probe_oracle.rs`. fmt and
  clippy `-D warnings` clean in both workspaces. Ketkino `cargo test --workspace` and KDCP
  project/media/pipeline/engine/editor plus testkit media/pipeline/playback tests pass.
- 2026-12-10 — **Phase 11 S2: PCM/WAV hardening.** RF64/BW64 sniffing; speaker masks from
  WAVE_FORMAT_EXTENSIBLE → `AudioInfo::channel_mask` → KDCP layout names and mask-based default
  mapping (`kdcp_audio::ChannelMap::for_layout`); BWF time reference shown in the Audio tab. Corpus
  +3 (`sync_quad.wav`, `sync_50.wav`, `bwf_10h.wav`). End to end, quad and 5.0 WAVs now put their
  back pair in Ls/Rs (SNR 157.9 dB, 0 samples offset); by channel count they went to C and LFE.
  Behaviour change: 7.1 into a DCP without rear-surround slots folds the back pair into Ls/Rs at
  −3 dB instead of dropping it. Tests: `ketkino-codec` `wav_speaker_masks_and_bwf_time_reference`,
  `rf64_over_4_gb`; `kdcp-audio` `masks_route_by_position_not_count`,
  `seven_one_into_five_one_folds_the_rear_surrounds`; `kdcp-testkit`
  `wav_layout_and_bwf_time_reference_are_examined` and the sync table. fmt, clippy clean; tests of
  the touched crates pass in both workspaces.
- 2026-12-10 — **Phase 11 S3: MP3.** Trailing ID3v1/`TAG+`/APEv2 tags stripped before the
  frame scan (the last frame used to be lost); free-format MP3 (frame length measured; two packets
  held back in `Mp3Decoder`), 441000 = 441000 samples, 129.7 dB against mpg123 (ffmpeg can't
  decode free format); tags between frames aren't counted as lost frames. The S0 cover-picture
  "bug" was the corpus recipe (fixed: `gen/cover.jpg` made first; 132300 = 132300 samples,
  129.6 dB). xtask: `generate` entries may name a `tool` (`lame`). Corpus + `mp3_free_format.mp3`,
  `sync_stereo_44k.wav`, `sync_stereo_22k.mp3`, `cover.jpg`. End to end, the 22.05 kHz MP3: 81.3 dB,
  0 samples offset. Probe oracle: free format, the cover JPEG and the cover stream are known
  differences with reasons. fmt, clippy clean; Ketkino format/codec/cli/xtask and KDCP testkit
  media/sound tests pass.
- 2026-12-10 — **Phase 11 S4: AAC through AudioToolbox.** `ketkino-hw::audio`
  (`AtAudioDecoder`, `AtAacEncoder`), `ketkino-codec::at_audio` (first for AAC on macOS),
  `AacEncoder` on AudioToolbox, raw ADTS demuxer, MP4 audio seek pre-roll, HE-AAC probed at the
  SBR rate, `iTunSMPB` read. Against ffmpeg: AAC-LC 74.3 (5.1) / 88.2 (44.1k) / 83.1 (sync 5.1)
  dB, 7.1 74.8 dB (it used to fail), HE-AAC v1 127.5, v2 128.1, 5.1 127.5, sync 5.1 130.5,
  ADTS 84.1, implicit HE ADTS 104.0, afconvert LC 136.7 / HE 129.5 dB, all at exact lengths.
  After a seek: 80–106 dB against a straight decode. Two hours (encode → MP4 → decode): exact
  length, 0 samples of lag at all 13 beeps. Encoder round trips (stereo alignment, 5.1
  placement) pass with Apple's encoder. KDCP end to end: HE-AAC 85.3 dB, 0 offset;
  afconvert LC 122.8 / HE 88.4 dB, 480000 samples. `sync_51_heaac.m4a` makes 484000 samples:
  ffmpeg's `aac_at` muxing writes an edit list 5312 samples past the source, and ffmpeg decodes
  the same. The S1 "undecodable" tests now use IMA ADPCM, since HE-AAC decodes. Found on the way:
  AudioToolbox returns no audio, and no error, for some damaged packets, which shifted every
  later timestamp; these are now concealed and counted. Not done: writing `iTunSMPB`. QuickTime,
  AVFoundation and ffmpeg honour our edit list; Apple's AudioFile API takes only the priming from
  it and keeps the last packet's padding. fmt and clippy are clean; the Ketkino workspace tests
  and the KDCP testkit/media/pipeline/export/audio/project tests pass.
- 2026-12-10 — **Phase 11 S5: ALAC and CAF.** `AtDecoder` (renamed from `AtAacDecoder`) takes
  ALAC. The new `ketkino-format::caf` reads `desc`/`kuki`/`pakt`/`chan`/`data`. Gotcha: CAF's
  PCM flag bit 2 means *little* endian (CoreAudio's ASBD bit 2 means big endian), and CAF
  integers are always signed. Bit-exact against ffmpeg: `alac_stereo16.m4a`, `alac_51_24.m4a`,
  `sync_51_alac.m4a`, `alac_stereo.caf`, `alac_51.caf`, `pcm24be_51.caf`. `aac_stereo.caf`
  136.7 dB at 480000 samples (priming 2112 and remainder 192 from `pakt`). KDCP end to end:
  ALAC m4a/CAF and BE PCM CAF 159.5 dB, AAC CAF 122.8 dB, 0 offset, 480000 samples. fmt and
  clippy are clean; the Ketkino workspace and the KDCP testkit/media/pipeline tests pass.
- 2026-12-10 — **Phase 11 S6: AC-3 for cinema.** New raw AC-3/E-AC-3 demuxer
  (`ContainerKind::Ac3`, in `rawaudio.rs`): two chained sync frames to sniff; E-AC-3 dependent
  substreams and substreams 1–7 join the independent frame's packet. 7.1 can be an AC-3 core
  (bsid 6) plus E-AC-3 dependents, so both share one stream key. The new `ac3info.rs` reads
  `acmod`/`lfeon`, dialnorm, `dsurmod` (Lt/Rt), 1+1 and the dependent `chanmap` into
  `AudioInfo::ac3` and the speaker mask (FFmpeg's: quad 0x603, 5.1 0x60F, 7.1 0x63F), for raw
  files and MP4. `filmcraft-ac3` gets `drc_scale`, 0 by default (DRC off). KDCP: `ExaminedAudio`
  gains `dialnorm_db`, `matrix_surround`, `dual_mono` (optional in JSON) and `notes()`, shown by
  `kdcp add`, the hints and the Audio tab ("dialnorm −27 dB (not applied; use the gain)", "Lt/Rt
  … mapped as L/R"). 1+1 maps the first program to C, with a warning. Every `acmod` file maps to
  its speakers (new test). Gotchas: decoders fill zero-bit mantissas with their own random
  noise, so a quiet real mix (monsters_inc, −63.5 dB) can't match ffmpeg below the dither. It is
  judged against full scale (`Bar::Dithered`), and ffmpeg is run with `-drc_scale 0`.
  AudioToolbox's AC-3 decoder is 32 samples later than ffmpeg's and ours (`KETKINO_AC3=apple`
  to compare). Results: AC-3 75–85 dB against ffmpeg; KDCP end to end `sync_51.ac3` 75.0 dB, 0
  offset, 480000 samples. No 1+1 file in the corpus (ffmpeg can't make one): covered by a unit
  test. fmt and clippy are clean; both workspaces' tests pass.
- 2026-12-10 — **Phase 11 S7: E-AC-3 through AudioToolbox.** `AtDecoder` takes E-AC-3 (and
  AC-3 behind `KETKINO_AC3=apple`). Four AudioToolbox quirks, none of them documented; each is
  measured and compensated:
  - **It drops a stream's first 256 samples** (as encoder priming) and its prime info says 0.
    So the first packet gives 1248 frames and every later one starts 32 frames early. The
    decoder puts the 256 back as silence and gives each packet exactly its own samples at its
    own time, holding one packet back. It never computes times, which a millisecond time base
    (Matroska) would round: a first version that shifted times lost 16 samples per MKV file.
    The tail comes out by sending the last packet again at the end.
  - **It remixes to a default layout for the channel count**, whatever the stream is: 2/0+LFE
    comes out as L R C with the LFE gone, and 2/2 as L R C Cs. Setting the input or output
    layout changes nothing. 5.1 output carries every 3- to 5-channel layout intact (a back
    centre at −3 dB in both surrounds), so those decode to 5.1 and keep their own channels.
  - E-AC-3 dependent substreams must reach it in one packet with their independent frame. The
    TS splitter now keeps them together, and TS maps E-AC-3 to `CodecId::Eac3` with its 7.1
    layout (that known probe difference is gone).
  - DRC off, as for AC-3.

  The E-AC-3 header is now read through `addbsi`: Lt/Rt `dsurmod` (E-AC-3 too) and JOC object
  audio (`flag_ec3_extension_type_a`, `Ac3Info::objects`). With objects, only the bed comes
  out: Ketkino logs a warning, and KDCP shows it with `kdcp add`, in the hints and on the
  Audio tab. Notes now carry a level (detail, info, warning). Results against ffmpeg
  (`-drc_scale 0`):
  - ffmpeg-made 5.1 at 192/384/640k: 80.4/79.6/82.4 dB (first 256 samples left out);
  - `sync_51.ec3`: 79.2 dB;
  - FATE files, by the full-scale bar: 7.1 77.5 dB in raw, MP4, MKV and TS; coupling/AHT
    85.3 dB; SPX 60.0–62.9 dB; serenity 111.6 dB;
  - every length exact.

  AudioToolbox AC-3 now matches ffmpeg as closely as our own decoder (77–81 dB), and every
  layout reaches the right channels (checked with a different tone per channel). KDCP end to
  end: `sync_51.ec3` 77.9 dB, 480000 samples. The beep-onset check now accepts one sample of
  threshold jitter when the SNR is 70 dB or more, since a real one-sample shift would cost tens
  of dB. Not done: no JOC file in the corpus (a hand-built header tests the flag). fmt and
  clippy are clean; both workspaces' tests pass.
- 2026-12-10 — **Phase 11 S8: Editor and CLI.** Ketkino's new `codec_label` names each sound
  stream's codec and profile: AAC LC/Main/LTP/LD/ELD, HE-AAC, HE-AAC v2, AC-3, E-AC-3, MP3,
  ALAC, FLAC, Opus, "PCM 24-bit". `ExaminedAudio::codec` stores it (optional in JSON).
  Examine now takes the rate and channels from the decoder's first frame. So implicit HE-AAC
  in ADTS shows as "HE-AAC, 48000 Hz", not 24 kHz LC, and its mapping follows. `kdcp add` and
  `kdcp info` list every stream as "codec, layout (n ch), rate", with its notes and warnings.
  Streams not in use are marked, and sound-only content says "sound", not "movie". The Audio
  tab and stream picker show the codec. The new test `every_format_maps_by_its_layout` covers
  19 files: PCM in WAV/AIFF (8/16/24-bit, mono to 7.1), MP3, AAC LC 5.1/7.1, HE-AAC 5.1,
  HE-AAC v2, implicit HE ADTS, ALAC, FLAC, Opus, AC-3, and E-AC-3 raw/MP4/MKV/TS. For each, it
  checks the codec, rate and channels (all agree with ffprobe) and that every channel lands
  on its DCP speaker in a 16-channel DCP: 7.1's back pair on Lrs/Rrs, mono on C. fmt and
  clippy are clean; both workspaces' tests pass.
- 2026-12-10 — **Phase 11 S9: Close.** fmt and clippy are clean in both workspaces. Ketkino:
  125 suites pass. KDCP: 63 suites, all pass except `plays_in_real_time_without_dropping_frames`
  (6 frames dropped, limit 3), which fails the same way with the S9 change reverted. It is a
  real-time J2K decode test, and the machine had 5.4 GB of swap in use. New
  `every_format_passes_the_verifiers` (ignored; about 10 s in release) makes one signed DCP for
  each of 21 files and checks it with ClairMeta, dcpverify and our verifier: PCM in
  WAV/AIFF/MOV/CAF (5.1 and 7.1), MP3 48/44.1 kHz, AAC LC 5.1/7.1, HE-AAC, HE-AAC v2, ADTS,
  ALAC (CAF, M4A), FLAC, Opus, AC-3, and E-AC-3 raw/MP4/MKV/TS 7.1. All clean.

  **A 7.1 bug, found here and fixed.** None of the three verifiers caught it. In a 16-channel
  DCP the sound pass puts the back pair on ST 428-12 channels 11/12, but the 7.1DS MCA labels
  and the CPL's `MainSoundConfiguration` named channels 9/10 as Lrs/Rrs. A server that routes
  by label would play them from silent channels. `Soundfield::channels` now leaves 9/10
  empty: `71/L,R,C,LFE,Lss,Rss,HI,VIN,-,-,Lrs,Rrs,-,-,-,-`. `klvwalk` shows `MCAChannelID`
  11/12. The soundfield and the ISDCF audio field (`71`) now follow the mapping
  (`Film::uses_rear_surrounds`), not the channel count: a 16-channel DCP carrying 5.1 is `51`,
  and an 8-channel one is no longer called `71`. `kdcp verify` warns
  (`sound-channel-position`) when a known speaker in `MainSoundConfiguration` is off its
  ST 428-12 channel. The Player passed only 5.1 through on 6+ channel devices, so the back pair
  was lost. They now go to outputs 7/8 on an 8-channel device and fold into Ls/Rs at −3 dB on a
  6-channel one.

  SNR of the DCP's sound track against ffmpeg's decode (sync set; beep offsets 0 unless
  noted; lengths exact):
  - PCM WAV/MOV/CAF and ALAC: 157.9–159.5 dB;
  - MP3: 126.4 dB at 48 kHz, 100.3 dB at 44.1 kHz and 81.3 dB at 22.05 kHz (both resampled);
  - AAC: 83.1 dB for the ffmpeg 5.1 file, 122.8 dB for afconvert files (M4A, CAF);
  - HE-AAC: 88.4 dB stereo, 85.3 dB 5.1 (484000 samples, from ffmpeg's edit list);
  - AC-3: 75.0 dB;
  - E-AC-3: 77.9 dB (one beep −1 sample: threshold jitter).

  Listening in the Player is left for the §10 checklist.
- 2026-12-10 — **Plan: Phase 12, editing existing DCPs, is the current focus** (user's choice
  from Phase 10). Phase 11 is closed (the listening QA stays in §10). Tasks E0–E9: fixtures,
  decrypt, encrypt/re-key, trim, reel split/join, picture re-encode (2K↔4K, bit rate, in XYZ),
  subtitles, 3D/VF/Interop, the Editor/Batch UI, and close. Nothing built yet.
- 2026-12-10 — **README rewritten** (`src/README.md`): requirements, every feature by area
  (picture, sound, subtitles, DCP output, KDMs, Player, Batch, QC, existing DCPs, export, CLI),
  improvements since 1.0, benchmarks, a comparison with easyDCP and DCP-o-matic, and the pending
  features. Eight screenshots from the real app (`src/docs/screenshots/`, rendered offscreen by
  the `screenshot` UI test, which now takes a project folder, a DCP or a mode). **New
  benchmark, same session:**
  - DCP-o-matic 2.16.8 (Intel build, Rosetta) took 696.4 s (2.1 fps) for 60 s of Tears of Steel
    at 2K Scope 150 Mbit/s, 1124 MB.
  - KDCP took 126.5 s (11.4 fps), 1120 MB: 5.5× faster.
  - The machine was loaded: OpenJPEG ran at 10.5 fps against its logged 17.9, native 32.7
    against 38.0, and KDCP Standard took 88.9 s for that clip against 50.0 s in October. The
    README quotes the clean logged numbers as the reference.
- 2026-12-10 — **Repo layout:** `README.md` moved from `src/` to the root, with paths rebased. Its
  easyDCP benchmarks now show all three October runs (synthetic, real 2K with the bit-rate
  sweep, 4K), marked as older and not re-run (easyDCP isn't installed here). `indea.md` and
  `ketkino.md` moved to `plan/` and are no longer tracked (gitignored; the earlier versions stay
  in git history). References in this file now point to `plan/`. Code comments still cite
  "ketkino.md §n" by name.
- 2026-12-10 — **`plan.md` and `GPUa.md` moved to `plan/`** (still tracked), next to the
  gitignored `indea.md` and `ketkino.md`. The README links point there.
- 2026-12-10 — **Plan: Phase 13, parity with easyDCP Creator+** (after Phase 12): Q0 gap audit,
  Q1 visual weighting, Q2 lossless / 12-bit / 4:2:2, Q3 IMF output (App 2E, Photon as oracle),
  Q4 sign language video (RDD 52; the VP9 encoder is a question for the user), Q5 close. Phase 10
  items for these now point here, and the decision log records the reversal of "IMF decided
  against". Nothing built yet.
- 2026-12-10 — **`ketkino/` is a submodule of the shared Ketkino repository**
  (`github.com/jaimeket/Ketkino`, agreed with the Kicoder side; rule 9 rewritten). KDCP's
  `ketkino/` was identical to the KDCP side of the shared repo's merge (same tree), so none of
  KDCP's engine work changed. Pinned at Ketkino `ecc8aea`, which adds what Kicoder merged in (IDR-safe
  seeks, VideoToolbox open-GOP recovery, lazy Matroska open) and two fixes found by Kicoder's
  benchmark: every picture of a file that starts on an open-GOP I picture on the hardware path, and
  no extra frames after a hole before the last picture. `cargo xtask ci`: all checks passed, 257
  tests passed, 0 failed, 8 ignored. Handover note at the top of `ketkinoChanges.md`, which takes no
  new entries.
- 2026-12-11 — **Plan: Phase 14, Metal acceleration test** (next, before Phase 12 E0). We checked
  what is already tried on Metal: GPU Tier-1 (2026-10 spike) and MQ on the GPU (R3.3), both
  no-go on the M1. The GPU front end (old 2.5d: resize, colour, ICT, DWT, quantise) was never
  tried, and is about 30% (2K) / 40% (4K) of a frame's CPU time. Tasks M0 baseline, M1 ceiling
  probe (gate +15%), M2 WGSL kernel probe (native Metal only if copies dominate), M3 pipeline
  behind `KDCP_J2K_FRONTEND=gpu`, M4 measure (gate +10% real make, sustained), M5 close. Nothing
  built yet.
- 2026-12-31 — **Phase 12, E0–E8 done; E9 open** — `kdcp edit`, the Editor and Batch edit existing
  DCPs. Full suite then: 292 passed, 0 failed, 8 ignored. On 5 s of Tears of Steel (M1): 4K→2K
  re-encode 11.8 fps, same-size 2K about 25 fps; PSNR against a direct make 54.0 dB and 69.0 dB. A
  combined edit and its trim and decryption pass our verifier, ClairMeta and dcpverify, except that a
  blind trim of an encrypted DCP leaves timed text longer than its reel (the CLI says so).
  - **Bug fixed:** frames hidden by a MOV/MP4 edit list were shown, putting the picture about 0.5 s
    ahead of the sound. DCPs made earlier from trimmed or stream-copied clips may be affected.
  - **Left for E9:** an edited encrypted DCP in DCP-o-matic Player (needs a person).
- 2026-12-31 — **Phase 13, Q0, Q1 and Q4 done** (Q2, Q3, Q5 open). Q1: VMAF off/cinema/3 heights on
  grain: 25 Mbit/s 95.77/96.05/96.19, 50: 96.94/97.34/97.86, 100: 98.72/98.85/99.02; clean footage and
  animation equal. Q4: a 6 s VP9 file comes back from a 25 fps DCP bit-exact, also after a trim;
  ClairMeta and dcpverify are clean; FFmpeg decodes a block taken from the middle.
- 2026-12-31 — **Phase 13, Q2, Q3 and Q5 done.** Tests: KDCP 324 passed, 1 failed, 8 ignored (the
  failure is the real-time playback test, run beside others with 7 GB of swap in use; alone it passed
  twice); Ketkino 799 passed, 0 failed, 36 ignored. fmt and clippy clean in both.
  - **Q2:** lossless is bit-exact through OpenJPEG at 8–16 bits, 4:4:4 and 4:2:2. Tears of Steel
    1920×800, 24 frames, M1: lossless 12-bit 4:4:4 16 fps at 565 Mbit/s, 10-bit 4:2:2 28 fps at 332;
    the DCI path at Maximum 27 fps at 249.
  - **Q3:** Photon 5.0.1 reports no errors (24, 23.976 and 29.97 fps, one and two segments, 4:2:2 and
    RGB, Rec. 709 and 2020, lossy and lossless); a supplemental package alone gets only its "not
    available for validation" warnings. asdcplib unwraps every track file to the bytes that went in.
    On 5 s of Tears of Steel, a lossless 4:2:2 IMF matches FFmpeg's decode of the source at 72–73 dB
    (luma), its sound equals the DCP's byte for byte, and ttconv reads the IMSC1 text back exactly.
    HD speeds with swap in use: 4:2:2 30–33 fps, RGB 12-bit 16–18 fps.
  - **Not checked:** an IMF player; the symbols `sgHI`/`sgVIN` and content kinds `HI`/`VIN` of the
    separate accessibility tracks (Photon accepts them, but no public source confirmed them).
  - **Left for a person:** visual weighting blind A/B; sign language and an edited encrypted DCP in
    DCP-o-matic Player; the VP9 encoder decision (Q4).
- 2026-12-31 — **Phase 15 built: immersive audio (IAB) packaging**, open for real material (I6).
  - asdcplib reads our track files, plain and encrypted, to the same bytes, and we read its files.
    Our sync signal has the same packets as asdcplib's, and samples within 17 of 8,388,607.
  - A two-reel DCP made from two files (one with a leader) passes ClairMeta, dcpverify and our
    verifier, plain and encrypted. Its frames come back byte for byte, and every edit unit's sync packet
    names its sound file, also after linked and rewritten trims, a join with encryption, new
    keys and decryption (each through all three checkers), a merge and a version file.
  - **Found on the way:** the CRC of the sync signal differs between ST 430-12 and the libraries (§13);
    CPLs had no hash for the new track; our messages suggested `dcp.standard=smpte`, which
    `kdcp set` refuses; `kdcp set` now stores the paths of these files, and of sign language
    video, as absolute.
  - **Not checked:** a real mix, a cinema processor, DCP-o-matic Player. ClairMeta and dcpverify don't
    look at the sync signal.
  - fmt and clippy clean; 335 tests passed, 8 ignored.
- 2026-12-31 — **Phase 14 started, on the user's word. M0–M2 done, both gates passed** (GPUa.md, round 4).
  A free front end would give real makes +42–65% at 2K and +81–94% at 4K. The GPU does a 4K frame's
  front end in 23 ms (2K: 5.5), Tier-1 reads the result in place, and quality is within 0.002 dB.
- 2026-12-31 — **Kernel panic during M4's long run: found and fixed. It was the video decoder, not the GPU
  front end.** The run was the first to start at frame 4000 of the 4K Tears of Steel.
  - **Cause:** after that seek VideoToolbox rejected some pictures. `ketkino-hw` never stopped waiting for
    them, and kept every later 4K picture (10 MB each) as a kernel-owned surface. `kernel_task` reached
    44 GB, macOS ran out of compressor segments (42 swap files), and `watchdogd` starved. The CPU
    front end reads the same frames, so it would have done the same.
  - **It also made wrong pictures:** that seek gave frames 4003, 4021, 4039 for 4000, 4001, 4002.
  - **Fixed in Ketkino** (merged into its `main`; the pin is now `12ae396`, which also brings Kicoder's 11 newer sound commits): a failed picture blocks nothing, at most 32 pictures are held
    back, and software fills in after an unclean seek. New test
    `seeking_into_an_open_gop_file_loses_no_pictures` fails on the old code.
  - **Safeguard in KDCP:** `kdcp-core/src/memory.rs` (§13).
  - The same make, 360 frames: done, swap flat. 343 tests passed, 8 ignored; clippy clean.
- 2026-12-31 — **Phase 14 closed: the GPU front end is kept, on by default** (GPUa.md, round 4). Real makes +41–69% at
  2K and +52–66% at 4K (gate +10%), and steady over five minutes. Quality within 0.005 dB and size within 0.004%;
  ClairMeta, dcpverify, our verifier and OpenJPEG clean.
  - Tests: 343 passed, 8 ignored. With the `gpu` feature off, only `kdcp-j2k` was tested (46 passed, 1 ignored):
    the pipeline always needs the feature.
  - **Not checked:** other Macs (fanless, Pro/Max), and a DCP on a cinema server.
- 2026-12-31 — **Memory guard in the Player, the Editor's previews and screener export** (§13). When it trips,
  playback stops, its decoders and frames are freed, and the reason is shown; play, or "Try again", starts anew.
  - Tested with simulated swap: Player and preview stop and start again; unsaved changes are copied.
  - Examining files is guarded too: it stops between sound streams.
  - `kdcp edit`'s picture encoding is guarded too.
  - **Not covered:** verifying. The recovery copy is only made while the Editor is on screen.
  - **Not checked:** a real runaway, and the messages on screen.
- 2026-12-31 — **Phase 12, E9: everything but the look in the players.** 31 edits of 10 s of Tears of Steel (M1):
  each operation, and all combinations of re-encode, trim, subtitles and encryption, through our verifier,
  `kdcp qc`, ClairMeta and dcpverify.
  - **Copied frames are byte-identical** after split, join, new reel lengths, trim and decryption.
  - **Quality** (PSNR of 5 frames): 2K at 120 Mbit/s 59.0–69.1 dB and 4K at 150 Mbit/s 48.5–67.8 dB against
    the source; 4K → 2K 51.0–56.9 dB against a 2K made straight from the original.
  - **Speed and size:** 2K → 2K 28 fps (137 → 130 MB), 4K → 2K 11.8 fps, 4K → 4K 10.1 fps (265 → 195 MB),
    2K → 4K 13.9 fps; `kdcp make` of the same clip 21 (2K) and 13 fps (4K). Edits that only copy take under 1 s.
  - **DCP-o-matic opens an edited encrypted DCP with our KDM:** 30 s of encrypted 4K, trimmed, split,
    subtitled, turned into 2K and re-keyed. All 600 frames it decrypted are identical to ours. The probe with
    a plain DCP crashed (`dcpomatic2_create` assertion) but left the certificate.
  - **Fixed, also for `kdcp make`:** a new subtitle crossing a reel edge left pieces under 15 frames, and
    faded out and in at the join; the blank subtitle of an empty reel started at 0 s and ran to the reel's
    end, which ClairMeta and dcpverify flag.
  - 21 of the 31 are clean in all four; the other 10 have only the warnings below, which come from this test's cuts.
    Tests: 350 passed, 8 ignored; the only failure expected a 12-frame piece to stay, was updated and passes.
  - **Warnings that stay:** a subtitle that crosses a reel edge has no 2-frame gap at the join (a gap would
    flicker); a first reel under 5 s can't keep its blank subtitle clear of the first 4 s; a blind trim of an
    encrypted DCP leaves timed text longer than its reel (the CLI says so).
- 2026-12-31 — **1.1.0 prepared:** workspace version 1.0.0 → 1.1.0, `KDCP-1.1.0-aarch64.dmg` built (ad-hoc signed).
  **Left before it is released:** the manual checklist (§10), with an edited DCP in both players and the
  5.1/7.1 listening check; then merge into `main` and tag `v1.1.0`.
- 2026-12-31 — **Benchmark: KDCP 1.1.0 against easyDCP Creator+ 4.3.5 and DCP-o-matic 2.16.8.** M1, 16 GB,
  internal SSD, one app at a time, Swapouts flat in every run. Same clips as October (`tos60.mov`,
  `tos4k30.mov` in `~/Documents/KDCPbench-real`), SMPTE, 24 fps, content kind "test".
  | | 2K Scope, 60 s | picture (bytes) | 4K Flat, 30 s | picture (bytes) |
  |---|---|---|---|---|
  | **KDCP Standard**, 250 ceiling | **28.8 / 28.6 / 28.8 s** | 437,044,987 | **53.2 / 52.6 s** | 742,867,270 |
  | easyDCP, 250 setting | 59.8 / 58.8 s | 412,452,393 | 123.7 / 124.3 s | 738,703,569 |
  | **KDCP Maximum**, 150 (2K) / 250 (4K) | **41.0 / 40.8 s** | 1,119,556,513 | **55.8 / 56.3 s** | 904,696,836 |
  | DCP-o-matic, 150 (2K) / 250 (4K) | 195.8 s | 1,124,164,029 | 366.5 s | 912,505,017 |
  - **Speed:** 2.1× (2K) and 2.3× (4K) easyDCP; 4.8× and 6.5× DCP-o-matic. KDCP Standard took 50.0 and 94.2 s in
    October. The README now shows these runs in place of the October and 2026-12-10 ones, which stay in this log.
  - **KDCP mean / peak Mbit/s:** Standard 58.3 / 115.1 (2K), 198.1 / 248.0 (4K); Maximum 149.3 / 149.4 and
    241.2 / 247.9.
  - **How:** KDCP with `make --no-verify` on a fresh project copy (0 frames from cache). DCP-o-matic with
    `dcpomatic2_cli -r -t 8` and an empty config. easyDCP (demo, CPU 8 cores, force re-encode, Scale To Fit)
    through its window, from the click on Generate to the last file written; its own timer agrees within 1 s.
  - **Checked with `kdcp verify`:** KDCP 2K (both presets) clean; easyDCP 2K and 4K OK with a warning (no
    Bv2.1 composition metadata); DCP-o-matic 2K fails only on `pkl-annotation-mismatch`. **Not verified:** the
    KDCP and DCP-o-matic 4K outputs. ClairMeta and dcpverify were not run.
  - **Limits:** DCP-o-matic is an Intel build under Rosetta and ran once per clip; one film; picture quality
    not compared. easyDCP's 4K size equals October's to the byte, but its 2K is 3% smaller (425,740,196 then);
    the reason is not known.
- 2026-12-31 — **1.1.0 released:** merged into `main` (fast-forward), tagged `v1.1.0`, first GitHub release, with the
  `.dmg` built before the version commit from the same sources. `cargo xtask ci`: 350 passed, 8 ignored. Released on
  the user's decision with the two open items of §10 (edited DCPs in both players, 5.1/7.1 listening) still to do.
- 2026-12-31 — **DCP-o-matic benchmark redone with 2.18.53, native arm64.** 2.16.8, used earlier today, is Intel only and
  ran under Rosetta. Same clips and settings, runs alternating KDCP / DCP-o-matic, Swapouts flat:
  | | 2K Scope, 60 s, 150 Mbit/s | picture (bytes) | 4K Flat, 30 s, 250 Mbit/s | picture (bytes) |
  |---|---|---|---|---|
  | **KDCP 1.1.0 Maximum** | **41.15 / 40.83 s** | 1,119,557,443 | **58.09 / 57.59 s** | 904,697,299 |
  | DCP-o-matic 2.18.53 | 100.51 / 100.39 s | 1,124,166,869 | 225.60 / 230.75 s | 912,453,668 |
  - **KDCP is 2.5× (2K) and 3.9× (4K) faster**, not the 4.8× and 6.5× measured against 2.16.8. Native DCP-o-matic is
    1.9× (2K) and 1.6× (4K) faster than 2.16.8. README and the v1.1.0 release notes corrected.
  - `kdcp verify`: KDCP clean at 2K and 4K; DCP-o-matic fails both only on `pkl-annotation-mismatch`, as 2.16.8 did.
- 2026-12-31 — **README redone as a front page.** The detail moved to `src/docs/` (`features.md`, `benchmarks.md`,
  `comparison.md`, `development.md` with the roadmap) and `CHANGELOG.md`. Benchmark charts, light and dark, come from
  `src/scripts/benchmark_charts.py`. Corrected: native Apple Silicon is no longer listed as an advantage over easyDCP
  and DCP-o-matic (both are native too), and the test suite, not every make, runs the outside verifiers.
- 2026-12-31 — **Phase 16 planned: DaVinci Resolve plugin**, for a future version. Only the SDK's documentation and headers
  were read; nothing is built. First step: the R0 prototype. Open question: does the user have Resolve Studio?

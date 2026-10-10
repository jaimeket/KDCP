# KDCP: Implementation Plan

> **Read this whole file before you write any code.** It is the source of truth for the project.
> It is written so that any agent (human or Claude) can pick up the work cold. The original
> brief is in [indea.md](indea.md). When this plan and the brief disagree, this plan wins, unless
> the user says otherwise.

KDCP (Ketcom DCP) is a free, open-source, fast and reliable **Digital Cinema Package (DCP)**
suite written in Rust. It is **one macOS app, `KDCP.app`**, with four modes (Editor, Player,
Batch Converter, KDM Creator). All four modes share one render engine. Branding is in §2.5.

---

## 0. How to use this plan (rules for agents)

1. **Working directory is `./src`** (`/Users/jaimerodriguez/Developer/KDCP/src`). All code,
   `Cargo.toml`, tests and assets live under `src/`. Run every `cargo` command from `src/`.
   `plan.md`, `indea.md` and `image/` (the original brand files) stay at the repo root.
2. Work through the phases **in order**. Each phase has tasks (`- [ ]`) and **acceptance
   criteria**. Don't start a phase until the previous phase's acceptance criteria pass.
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

---

## 1. Goals and non-goals

### Goals
- Create **SMPTE-compliant** DCPs (Interop as a secondary target) from any media FFmpeg can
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
- Rewriting FFmpeg in Rust. Decoding sits behind a trait so we can swap it later (§5.3).
- Network encoding servers (DCP-o-matic has them). This is planned for after v1 (Phase 8+).
- Windows and Linux builds (after v1; keep the code portable).
- Dolby Atmos / immersive audio, Dolby Vision, closed captions beyond the basics.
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

For the future "FFmpeg in Rust" goal: FilmCraft already has pure-Rust (MIT/Apache) decoders for
H.264, HEVC, ProRes, DNx, VP9, AV1, AAC and Opus. Because our decode layer is a trait
(`MediaSource`), a later `kdcp-media-native` backend can use those crates and drop FFmpeg. We
don't need to rewrite FFmpeg ourselves.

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
- **GPU encoding on Apple Silicon is Phase 2.5** (user decision 2026-10-08). The measured
  OpenJPEG baseline on the M1 is about 5.9 fps (2K, all cores), which is too slow for
  features. See Phase 2.5 for the design, targets and fallback rule.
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
     │(FFmpeg)  │ │image   │ │audio   │ │          │ │             │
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
- **Pure-Rust DCP layer.** C dependencies are limited to FFmpeg (decode) and OpenJPEG
  (encode/decode). Both sit behind traits so they can be replaced.
- **Deterministic and testable.** UUIDs and timestamps are injectable in tests. We keep golden
  files for XML output.

### 5.2 Workspace layout (all under `src/`)

```
src/
├── Cargo.toml                 # [workspace], shared deps, lints
├── rust-toolchain.toml        # stable, edition 2024
├── ATTRIBUTION.md             # FilmCraft theme tokens (MIT), fonts (OFL), FFmpeg (LGPL), etc.
├── LICENSE                    # MIT, © Ketcom
├── README.md
├── assets/
│   ├── brand/                 # kdcp-icon.svg (app icon), kdcp-mark.svg (in-UI glyph), logo.svg + logo-simple.svg (Ketcom, About only), color.md, generated/ icons
│   ├── fonts/                 # Inter, JetBrains Mono (OFL)
│   └── icons/                 # UI icons (Lucide, ISC licence, MIT-compatible)
├── crates/
│   ├── kdcp-core/             # Rational, FrameRate, Timecode, DcpTime, Uuid helpers, errors, logging
│   ├── kdcp-project/          # Film model (all DCP-o-matic fields), content, serde, schema versioning, undo
│   ├── kdcp-media/            # MediaSource trait; FFmpeg backend; probe/examine; image-sequence source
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
// impls: FfmpegBackend (ffmpeg-next), ImageSequenceBackend (image crate: PNG/TIFF/JPEG/DPX/EXR),
// later NativeBackend (FilmCraft codecs)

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
/opt/homebrew/bin/brew install ffmpeg pkgconf openjpeg    # done: FFmpeg 9.0.2, OpenJPEG 2.5.4
/opt/homebrew/bin/brew install libxmlsec1 mediainfo sox cmake    # done (Phase 2 oracles)
```
**Oracle tools for tests (installed 2026-10-08, all outside the repo):**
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

Estimated effort is for one focused agent with tests. Phases 1–4 are the critical path to a
first playable DCP.

### Phase 0 — Bootstrap (≈0.5 day)
- [x] `git init` at the repo root (`/Users/jaimerodriguez/Developer/KDCP`). Add a `.gitignore`
      that ignores `src/target/`, `*.kdcp-cache`, `**/cache/`, `**/*.pem` except
      `src/testdata/certs/*`, and `.DS_Store`.
- [x] Create the `src/Cargo.toml` workspace (resolver 3, edition 2024, `[workspace.package]`
      with `license = "MIT"`, `[workspace.dependencies]` from §6). Lints:
      `unsafe_code = "deny"` (FFI crates `kdcp-media` and `kdcp-j2k` may `allow` it locally),
      clippy warnings.
- [x] Add `rust-toolchain.toml` (stable), `rustfmt.toml`, `README.md`, `LICENSE` (MIT,
      "Copyright (c) 2026 Ketcom") and `ATTRIBUTION.md`.
- [x] Copy `../image/logo.svg`, `../image/logo-simple.svg` and `../image/color.md` into
      `src/assets/brand/`.
- [x] Scaffold **all** crates from §5.2 and the single `apps/kdcp` binary as empty compiling
      stubs with a one-line doc comment each.
- [x] Make `apps/kdcp` open an empty eframe window with the header bar: the tinted logo glyph,
      "KDCP", and four placeholder mode tabs that switch between empty `Mode` stubs. Use the
      brand tokens from §2.5. This proves the egui, wgpu and resvg setup works on day one.
- [x] `kdcp-core`: `Rational`, `FrameRate` (24/25/30/48/50/60 + parse), `DcpTime` (frames at
      the DCP rate), `Timecode` (HH:MM:SS:FF), an `Error` enum, `tracing` init helper, and
      `IdGen` (UUID v4, injectable for tests). Add unit tests.
- [x] Add CI script `xtask ci` (fmt, clippy, test). Optional: a GitHub Actions workflow.
- **Acceptance:** `cargo build --workspace && cargo test --workspace` pass. The tree matches
  §5.2. `cargo run -p kdcp` shows the branded window with four switchable (empty) modes.

### Phase 1 — Engine foundations: image, audio, J2K (≈3–4 days) — DONE 2026-10-08
- [x] `kdcp-image`: an `Image<T>` buffer type, crop, and `fit::compute_placement` (§7.3) with
      proptests. Resize via `fast_image_resize` (Lanczos3). Container placement with black fill.
      *As built:* buffers are **interleaved** RGB (not planar), because that's what FFmpeg and
      the resizer use. `place::process_frame` is the whole crop → fit → resize → place → XYZ
      chain, shared by the pipeline and the preview.
- [x] `kdcp-image::colour`: primaries (709, 2020, DCI-P3, P3-D65), RGB→XYZ matrix derivation,
      EOTFs (sRGB, inverse BT.709 OETF, gamma, linear), Bradford adaptation to DCI white, and
      the DCDM encode. Test vectors were computed independently with numpy.
      *As built:* linearisation uses a 65 536-entry LUT. The DCDM encode uses `powf` because
      it isn't the bottleneck. The default preset "Rec.709" uses the inverse BT.709 OETF to
      match DCP-o-matic.
- [x] `kdcp-j2k`: OpenJPEG backend via `openjpeg-sys` (vendored OpenJPEG 2.5.3, static).
      `J2kParams::cinema_2k/4k`. Encode and decode (with `reduce`).
      *As built:* the codestream inspector parses SOC, SIZ and COD and checks Rsiz,
      components, 12-bit unsigned, single tile, CPRL, 1 layer, no MCT, levels, 32×32 code
      blocks, 9/7 wavelet and the byte budget. QCD parsing moved to the Phase 2 verifier.
- [x] `kdcp-j2k` benchmark (`cargo bench -p kdcp-j2k`). Results are in the progress log.
- [x] `kdcp-audio`: streaming resampler (rubato 5 FFT, exact output length, startup delay
      trimmed, speed changes via adjusted input rate), `ChannelMap` matrix with gain,
      f32→24-bit LE packing, `FrameBlocker`, and EBU R128 loudness + sample/true peak.
      *Not done:* audio **delay** (ms offset). Do it in the Phase 3 pipeline as a sample offset
      when laying content on the timeline.
- [x] `kdcp-media`: `MediaSource`/`MediaBackend` traits, the FFmpeg backend (probe; RGB48 via
      swscale with the right YUV matrix and range, so untagged HD = 709 and SD = 601;
      f32 audio from any sample format; accurate seek), and the image-sequence backend
      (PNG/TIFF/JPEG, natural sort).
- [x] `kdcp-testkit`: `generate_clip` (testsrc2 bars or any lavfi source, a tone per channel,
      H.264 BT.709 limited range + 24-bit PCM) and tool lookup with skip-if-missing.
      *Not done:* sync "pip" frames. Add them in Phase 5, where the Player A/V-sync test
      needs them.
- **Acceptance** (`crates/kdcp-testkit/tests/phase1.rs`), all met:
  - A 48-frame 1080p24 clip is decoded, fitted to Flat 2K, converted to XYZ and encoded.
  - Every frame passes the DCI inspector.
  - `opj_decompress` output matches our decoder **sample for sample**.
  - Stereo 44.1 kHz audio becomes 48 blocks of 2000×6 samples (5.1) with tones on L/R only.
- **Gotcha for test media:** FFmpeg's `-colorspace bt709` only *tags* a file. The
  `generate_clip` filter chain converts from RGB with an explicit BT.709 matrix. Without
  that, `color=` sources are BT.601 YUV mislabelled as 709, about 2–3 codes off.

### Phase 2 — DCP writing core: MXF, XML, hashing, signing — DONE 2026-10-08
- [x] `kdcp-mxf` writer, SMPTE OP-Atom, for picture (JPEG2000) and sound (24-bit PCM) track
      files. The layout matches asdcplib's exactly: header partition padded to 16 KiB, a body
      partition, and a footer with the index (VBE for picture, CBE for sound) and the RIP.
      Same file size and identical `klvwalk` structure as `asdcp-wrap` for the same essence.
      See `crates/kdcp-mxf/README.md`.
- [x] Bv2.1 MCA audio labels (`kdcp_mxf::mca`): Wild Track channel assignment, plus a
      SoundfieldGroup label and one AudioChannel label per channel. Matches
      `asdcp-wrap -w -m`.
- [x] `kdcp-mxf` encryption (ST 429-6): AES-128-CBC, the CHUK check value, padding, random IV,
      FIPS 186-2 MIC-key derivation, HMAC-SHA1 integrity pack, and the cryptographic
      framework/context sets. Known-answer test against a frame encrypted by asdcplib.
      `asdcp-unwrap -k … -m` decrypts our files and verifies every MIC.
- [x] `kdcp-mxf` reader: partitions, primer, sets, index, random frame access, decryption and
      MIC check.
- [x] `kdcp-crypto`:
  - **Certificates:** pure-Rust `rsa` + `x509-cert` builder (not `rcgen`). ST 430-2 RSA-2048
    chains with the role-tagged CN, a dnQualifier equal to the SHA-1 of the public key, all
    name fields PrintableString (ClairMeta requires this), basicConstraints, keyUsage, SKI and
    AKI. Also thumbprints, RFC 2253 names, and chain validation. OpenSSL `verify -x509_strict`
    accepts the chains.
  - **C14N and signing:** inclusive C14N 1.0 (with or without comments) and enveloped
    XMLDSig. **What DCPs actually use:** CanonicalizationMethod is plain C14N, the reference
    digest is SHA-1, and the signature is RSA-SHA256 (RSA-SHA1 for Interop).
  - **KeyInfo:** one `X509Data` per certificate (leaf to root). xmlsec1's CLI can't chain
    across separate X509Data elements, so its test passes the leaf cert
    (`--pubkey-cert-pem leaf --lax-key-search`).
- [x] `kdcp-dcp` writers:
  - CPL (ST 429-7) with ContentVersion, ratings, reels, `MainMarkers`, and Bv2.1
    `CompositionMetadataAsset` in reel 1. `MainMarkers` must be the first asset and must not
    carry EntryPoint or Duration.
  - PKL, ASSETMAP and VOLINDEX.
  - `write_package` hashes the track files and writes the signed CPL and PKL.
  - **Deferred:** Interop variants (Interop MXF labels plus Interop XML) moved to Phase 7. The
    golden `insta` snapshots were replaced by XML round-trip tests plus the oracles below.
- [x] `kdcp-dcp` ISDCF name builder (`naming::IsdcfName`), with hints.
- [x] `kdcp-dcp` reader: works without namespaces, so it can read Interop too.
- [x] `kdcp-dcp` verifier (`verify::verify`): structure, sizes, hashes, signatures, reel
      durations, MXF↔CPL id/duration/edit-rate/key-id, and the J2K profile on sampled frames.
      Report findings serialise to JSON. *Not done:* QCD/quantisation checks.
- **Acceptance**, all met (`crates/kdcp-testkit/tests/{mxf_oracle,crypto_oracle,dcp_oracle}.rs`):
  - Signed 2K Flat 24 fps 5.1 SMPTE DCPs, plain and encrypted, pass with **zero findings** in
    all three checkers: ClairMeta, **libdcp's `dcpverify`** (from DCP-o-matic's Verifier) and
    our own verifier.
  - asdcplib reads, unwraps and decrypts our MXFs.
  - **DCP-o-matic Player** opened and decoded our DCP (manual check, 2026-10-08; screenshot
    showed the ISDCF name, 1998×1080, 24 fps, 6 channels, 48 frames, 0 dropped).
  - Our verifier catches a flipped byte (hash) and an edited CPL (signature).
- **Lessons for later phases:**
  - DCI JPEG2000 needs **MCT = 1** (the ICT applied to X'Y'Z'). Phase 1 had it off; libdcp
    caught it.
  - Bv2.1 needs an FFOC marker at offset 1 in the first reel and LFOC at the last frame of
    the last reel. **Features also need FFEC and FFMC** (libdcp reports these as Bv2.1
    errors), so the Phase 3 pipeline and the Phase 4 Markers UI must ask for them.
  - The CPL `MainSoundConfiguration` must match the MXF MCA labels
    (`Soundfield::cpl_configuration`).

### Phase 2.5 — Fast JPEG2000 encoder (focus phase)

> **Closed 2026-10-09 (user decision): done at 1.56× (2K) and 1.7× (4K) OpenJPEG; native is the
> default encoder.**
> - Result: 27.9 vs 17.9 fps at 2K Scope 150 Mbit/s, and 9.6 vs 5.6 fps at 4K Scope 250 Mbit/s.
> - Quality: PSNR −0.08 dB and −0.10 dB.
> - Conformance: 0 DCI violations; ClairMeta and dcpverify are clean.
> - The ≥2× target was not reached. The rest of the speed work is in Phase 8+ ("Native encoder
>   speed, round 2"), to be picked up much later.
> - Encoder choice: `kdcp_j2k::EncoderKind` (default `Native`, also `OpenJpeg`) and
>   `kdcp_j2k::default_encoder()`. OpenJPEG remains the decoder.

> **Re-scoped 2026-10-09 (user decision, "route B"):** the GPU Tier-1 spike was correct but
> slower than the CPU on the M1 (see GPUa.md). This phase now targets a **fast native CPU
> encoder**:
> - **Target:** ≥2× OpenJPEG on real footage on the M1, i.e. **≥38 fps 2K Scope at
>   150 Mbit/s** and **≥13 fps 4K Scope at 250 Mbit/s**.
> - **Stretch goal:** ≥24 fps 4K.
> - **Quality:** PSNR within 0.3 dB of OpenJPEG. Conformance as before.
>
> **GPU acceleration moved to Phase 8+** ("GPU encoding"). The working, tested GPU code stays in
> `kdcp-j2k` behind the `gpu` feature. The original GPU-focused text is kept below for
> history.

#### Original (pre-2026-10-09) scope: GPU-accelerated JPEG2000 encoder for Apple Silicon
**Goal:** encode DCI-compliant JPEG2000 several times faster than OpenJPEG on every Apple
Silicon Mac (M1 to M5 and their Pro/Max/Ultra variants), using the GPU. This phase has the
whole team's focus until its acceptance criteria are met or the fallback rule below fires.
Phase 3 waits for it.

**Why it's feasible, and where the risk is (research, 2026-10-08):**
- **No existing encoder to reuse.** There is no public JPEG2000 encoder for Metal/Apple GPUs.
  Published GPU encoders (CUDA research, Comprimato, Fastvideo, NVIDIA nvJPEG2000) are
  NVIDIA-only, so we write our own.
- **What helps us:**
  - Apple Silicon has unified memory: no PCIe copies between CPU and GPU, so a hybrid
    GPU + CPU pipeline is cheap.
  - GPU size scales from 7–8 cores (M1) to 40 cores (Max) and 80 (Ultra).
  - A 2K frame has about 6 300 independent 32×32 code blocks, plenty of parallel work.
- **Where the time goes:**
  - The colour transform, 9/7 wavelet (DWT) and quantisation parallelise very well on GPUs.
  - Tier-1 (EBCOT bit-plane coding + MQ arithmetic coder) is 60–80% of encode time and is
    sequential *within* each code block. Research reports only about 1.4–5× GPU speed-ups
    for Tier-1 ([hgpu.org](https://hgpu.org/?p=8597),
    [Sample-Parallel EBCOT](https://science.ulysseus.eu/records/zvey4-gb380)).
  - **Risk:** Tier-1 on the GPU may not beat a well-optimised multi-core CPU Tier-1. The
    design therefore lets each stage run on GPU or CPU, and we keep whichever is faster.
- **Not usable:** HTJ2K (JPEG2000 Part 15, the fast "high-throughput" variant). DCI DCPs
  require Part 1 codestreams.

**Design.** It lives in `kdcp-j2k`, behind the existing `J2kEncoder` trait:
- `kdcp_j2k::native`: **our own pure-Rust Part 1 encoder**. It's the CPU reference and the
  fallback, and it shares all bitstream logic with the GPU path.
  - Stages: ICT, 9/7 lifting DWT (5 levels for 2K, 6 for 4K), deadzone quantisation with DCI
    step sizes, 32×32 code blocks.
  - Tier-1: significance, refinement and clean-up passes, plus the MQ coder.
  - Tier-2: CPRL, one layer, precincts as OpenJPEG writes them.
  - **Rate control:** PCRD-opt truncation to the per-frame and per-component byte budgets
    (`J2kParams::max_codestream_bytes` / `max_component_bytes`).
  - Markers (`SOC SIZ COD QCD [TLM] SOT SOD EOC`) and tile-parts like OpenJPEG's cinema
    mode: one tile-part per component (check what dcpverify/ClairMeta expect for 2K and
    4K).
  - Implement from ISO/IEC 15444-1 and use OpenJPEG (BSD) only as a behaviour reference. No
    code is copied.
- `kdcp_j2k::gpu`: **wgpu compute shaders (WGSL) on the Metal backend.** wgpu is already in
  our stack via eframe and keeps a path to Vulkan/DX12 for Windows and Linux later. Drop to
  `metal`/`objc2-metal` only if a needed feature (e.g. SIMD-group operations) is missing.
  - GPU stages: upload of 12-bit X'Y'Z' → ICT → DWT → quantisation → code-block layout,
    then **Tier-1 per code block** (one workgroup or thread per block, depending on what
    profiling shows).
  - CPU stages: Tier-2, rate control and codestream assembly, overlapped with the GPU on the
    *next* frames.
  - Several frames in flight (double/triple buffering) so the GPU never waits.
- `GpuEncoder` picks stage placement at start-up from a quick self-benchmark. It falls back
  to `native` or OpenJPEG if no GPU adapter is available. Preferences gets an
  "Encoder: Auto / GPU / CPU / OpenJPEG" setting.

**Working log:** `GPUa.md` at the repo root holds the detailed state of this phase (status per
step, benchmarks, findings, "resume here"). Update it after every step.

**Tasks** (in order; each step is measured before the next starts):
- [x] **2.5a Baseline and test material.** Done 2026-10-08. Results and profile are in
      `GPUa.md`; test media is on `/Volumes/PortableSSD/KDCPtest`.
  - `cargo xtask fetch-media` downloads CC-BY test footage (e.g. Blender's *Tears of Steel*
    and *Sintel* 1080p/4K) to `~/.local/kdcp-tools/media`, outside the repo; credit it in the
    test docs.
  - Benchmark OpenJPEG on 2K and 4K real footage at 150 and 250 Mbit/s (fps, all cores).
  - Try OpenJPEG build flags (`-O3`, `-mcpu=native`) for a fair baseline.
  - Record everything in the progress log.
- [x] **2.5b Native CPU encoder, correctness first.** Done 2026-10-08. Every target was met
      (see GPUa.md); 4K POC included.
  - Implement the stages above with unit tests per stage: DWT inverse round-trip, MQ coder
    against the standard's test sequence, Tier-1 decoded by OpenJPEG.
  - **Acceptance:**
    - Every frame decodes in OpenJPEG.
    - Our inspector, dcpverify and ClairMeta are clean on DCPs made with it.
    - PSNR is within 0.3 dB of OpenJPEG at the same byte budget.
- [~] **2.5c Native CPU encoder, speed.** Parity with OpenJPEG reached 2026-10-08 (17.6 vs
      about 18 fps). The ≥2× CPU target is deferred in favour of GPU Tier-1; see GPUa.md. SIMD (NEON via `std::arch` or portable SIMD
      wrappers) for DWT and quantisation, a cache-friendly Tier-1, and code-block-level
      parallelism inside a frame (so even one frame uses all cores, which the Player's
      export path and previews need). Profile per stage (`cargo bench`, Instruments).
      Target: ≥2× OpenJPEG.
- [ ] **2.5d GPU front end.** Upload, ICT, DWT and quantisation in WGSL; download
      coefficients; Tier-1 and Tier-2 on CPU. The output must be *bit-identical* to the
      native encoder at each stage, checked by tests.
- [ ] **2.5e GPU Tier-1.** Port Tier-1 (bit-plane passes + MQ coder) to WGSL, one block per
      invocation first, then try cooperative variants. Bit-identical to native.
- [ ] **2.5f Pipeline and integration.**
  - Frames in flight, overlap with CPU Tier-2, and auto stage placement.
  - `GpuEncoder` behind `J2kEncoder`, a CLI/bench flag `--encoder`, and the Preferences
    setting.
  - DCP oracle tests (`dcp_oracle.rs`) run with every encoder.
- [ ] **2.5g Report.** fps table per encoder × resolution × bitrate on the M1, plus a
      `cargo xtask bench-encoders` command so the user can run it on bigger Macs (M2–M5
      Pro/Max/Ultra) and paste results into the log.

**Acceptance (all required):**
- **Conformance:** DCPs made with `GpuEncoder` get zero findings from ClairMeta, dcpverify and
  our verifier, plain and encrypted, 2K and 4K. Every frame decodes in OpenJPEG.
- **Quality:** PSNR within 0.3 dB of OpenJPEG at the same bitrate on the real-footage set,
  with no visible artefacts in DCP-o-matic Player.
- **Speed (M1, 8-core GPU, real footage; rescaled after 2.5a measured OpenJPEG at 19.1 fps 2K
  and 6.5 fps 4K):** ≥57 fps 2K Scope at 150 Mbit/s and ≥19.5 fps 4K Scope at 250 Mbit/s
  (3× OpenJPEG). Stretch goal: real-time 4K (≥24 fps).
- **Robustness:** automatic fallback works with no GPU (tested by forcing it off), and there
  are no GPU hangs on a 10-minute encode.

**Fallback rule (to keep this phase bounded):**
- If, after 2.5e, GPU Tier-1 isn't faster than the multi-core native Tier-1, ship the
  **hybrid** (GPU DWT/quantisation + CPU Tier-1). Record the decision.
- If the whole phase can't reach ≥2× OpenJPEG, ship the fastest working encoder as the
  default (OpenJPEG stays available), log the numbers, and move on to Phase 3. GPU work then
  continues in Phase 8.

### Phase 3 — Pipeline + project model + CLI (≈4–5 days)
- [x] (**done 2026-10-09**; 3D and timed-text settings come with `kdcp-subs`/later) `kdcp-project`: the `Film` struct with every field in §7.1 (content list, per-content
      video/audio/text/timing settings, DCP settings, ISDCF metadata, markers, ratings,
      reels, encryption, keys reference). Serde with `#[serde(default)]`, `schema_version`,
      and a migration hook. Templates (a Film minus content).
- [x] (**done 2026-10-09**) `kdcp-project` playlist logic: lay content on the DCP timeline (positions, trims, frame
      rate change rules like DCP-o-matic: e.g. 25→24 speeds up, with audio resampled to match),
      and split into reels.
- [x] (**done 2026-10-09**) `kdcp-pipeline`: the full transcoder from §5.4, with bounded channels, rayon encode,
      reorder buffer, the encode cache with BLAKE3 keys, cancel, and progress events.
      Encryption keys come from the project when `encrypted = true`.
- [x] (**done 2026-10-09**; font picker, appearance dialog and Interop export later) `kdcp-subs`: import SRT, ASS/SSA and SMPTE/Interop XML. Export SMPTE ST 428-7 XML
      (font embedded) into a timed-text MXF, or Interop XML + font. Burn-in rendering into the
      RGB image before XYZ conversion.
- [x] Branding switch (small, do first; **done 2026-10-09**): copy `image/Icon Logo KDCP.svg` to
      `src/assets/brand/kdcp-icon.svg`. Add `xtask icons` (§2.5 pipeline) to generate
      `kdcp-mark.svg`, the `.iconset`/`KDCP.icns` and the 256 px window icon.
  - In `kdcp-ui::brand`: the window icon comes from `kdcp-icon.svg` (Apple grid), the header
    glyph from `kdcp-mark.svg`, and `empty_state` shows the KDCP icon.
  - Keep `logo.svg` / `logo-simple.svg` only for the About dialog and credits (stubbed in
    Phase 4).
  - Update the brand unit tests to match.
- [x] (**done 2026-10-09**) Markers: always write FFOC (offset 1, first reel) and LFOC (last frame, last reel).
      For `content_kind = feature`, require FFEC and FFMC (Bv2.1; dcpverify errors without
      them). Expose them in the project model.
- [x] (**done 2026-10-09**) Sound MXFs carry MCA labels (`kdcp_mxf::mca::Mca`) matching the CPL
      `MainSoundConfiguration`.
- [x] (**done 2026-10-09**: `new`, `add`, `set`, `make`, `verify`, `info`; `kdm`/`dkdm`/`certs` come with Phase 6, `batch` with Phase 7) CLI in `apps/kdcp` (clap subcommands; no subcommand means GUI): the commands from §7.6
      (`new`, `add`, `set`, `make`, `verify`, `info`).
- [x] (**done 2026-10-09**: `apps/kdcp/tests/e2e.rs`) An end-to-end test (`#[ignore]` by default because it is slow; run in CI nightly):
  1. Generate a 10 s 1920×1080 25 fps H.264 + stereo AAC file.
  2. Run `kdcp new` → `add` → `make`.
  3. The result is a valid Flat 2K 24 fps DCP that passes ClairMeta.
  4. A 4K variant and an encrypted variant also pass.
- [x] (**done 2026-10-09**: 19.7 fps vs DCP-o-matic 6.2 fps; see progress log) Performance check: report fps for a 2K encode on the M1 (8 cores) in the progress log.
      Target: at least DCP-o-matic parity with OpenJPEG on the same machine.
- **Acceptance:** `kdcp make` creates verified DCPs from real media. A rerun after a
  metadata-only change finishes in under 10% of the original time because of the cache.

### Phase 4 — Engine + app shell + Editor mode (≈6–8 days)
- [x] `kdcp-engine`: (**done 2026-10-09**)
  - `Command` and `JobSpec` enums (serde), a `Job` trait, and a queue with priorities.
  - A scheduler (`max_parallel_jobs`, default 1) and `EngineEvent` broadcast.
  - The persisted queue (`jobs.json`); interrupted jobs come back as paused.
  - `LocalEngine` implements `EngineClient`. (The IPC `RemoteEngine` is Phase 8+.)
- [x] `kdcp-ui` theme and brand: (**done 2026-10-09**; the fonts are committed in `assets/fonts` instead of fetched by an xtask)
  - `Tokens` with the brand mapping (§2.5), and fonts (Inter, JetBrains Mono via
    `xtask fetch-fonts`).
  - The logo glyph texture via resvg, and the contrast unit test.
- [x] `kdcp-ui` widgets: (**done 2026-10-09**; the monitor uploads an egui texture, and the dock is egui panels with sizes persisted)
  - Hot-text numeric field (drag to scrub, click to type, units), labelled rows, section
    headers, tab bar, table, timecode field, toggle, colour swatch, and a matrix grid (for
    audio mapping).
  - Dock layout and a monitor panel (a wgpu texture upload from RGB frames).
- [x] About dialog (**done 2026-10-09**; opened from the KDCP wordmark menu) (app menu ▸ About KDCP): KDCP icon and version at the top. Below it,
      "by Ketcom" with the Ketcom `logo.svg`, licence (MIT), and third-party credits from
      `ATTRIBUTION.md`.
- [x] `kdcp-ui` shell pieces: (**done 2026-10-09**) the `Mode` trait, `AppContext`, `NavRequest`, the header bar with
      mode tabs and ⌘1–⌘4, the jobs mini-indicator, the status bar, a shared Preferences dialog,
      and the log viewer.
- [~] `apps/kdcp` shell (§7.0). **Partly done 2026-10-09:**
  - Done: owns the engine, preferences and the four modes; routes `NavRequest`s; drag and drop
    into the Editor; quitting with running jobs asks first, and they pause and resume next
    launch.
  - **Moved to Phase 7 (packaging):**
    - Native macOS menu bar (done 2026-10-10, see the log; the in-app wordmark menu stays).
    - Single instance (done 2026-10-10) and Finder "Open With" (open).
    - "Keep rendering in background" with the window hidden.
    - Dock badge (done 2026-10-10) and notifications (done earlier, via osascript).
  - These need the app bundle (and `muda`/AppKit integration).
  - Original item:
  - Owns the engine, config and the four modes, and routes `NavRequest`s.
  - Native menu bar, single instance, open-file and drag-and-drop routing.
  - The "keep rendering in background" close behaviour, Dock badge and notifications.
- [x] `kdcp-mode-editor`: (**done 2026-10-09**) the layout, menus, dialogs and tabs from §7.1.
  - Wire it to `kdcp-project` (edit = command → updates the Film → undo stack) and to the
    engine (examine, make, send to batch).
  - Preview uses `kdcp-image` on decoded frames in a background thread.
  - Add the hints and jobs panels.
- [x] The **improved fit UI** (**done 2026-10-09**) (§7.3), with live readouts and overlays.
- [x] Undo/redo (**done 2026-10-09**: snapshot-based, merging edits within 0.5 s) for all edits (a command pattern in `kdcp-project`).
- [x] UI smoke tests (**done 2026-10-09**: `apps/kdcp/tests/ui.rs`, including a Make DCP from the Editor) with `egui_kittest`: launch the shell, switch modes, add content in
      Editor, change the container, check the readouts.
- **Acceptance:**
  - In `KDCP` (one window), a user can create a film, add media, set fit, container, name and
    audio mapping, preview it, click **Make DCP**, watch progress in the header indicator, and
    get a ClairMeta-valid DCP.
  - Quitting mid-render and relaunching shows the job as paused and resumable.

### Phase 5 — Player mode (≈5–6 days)
- [x] `kdcp-playback`: (**done 2026-10-09**)
  - DCP open (via `kdcp-dcp` reader) and a reel sequencer.
  - A frame prefetch ring with parallel J2K decode and an adaptive `reduce` setting.
  - Decryption via KDM keys.
  - Audio path via `cpal` with downmix. The audio clock is master.
  - A subtitle timeline.
- [~] **Deviation:** `kdcp-ui` monitor.
  - Done: XYZ → display RGB runs on the CPU (rayon, lookup tables; about 8 ms per 2K frame)
    into an egui texture, with a fullscreen viewport.
  - Moved to Phase 8+: the wgpu shader, and picking the fullscreen display.
  - Original item: a wgpu shader for 12-bit XYZ → display RGB (P3-D65 or Rec.709 with
      gamma). Fullscreen on a chosen display.
- [x] `kdcp-mode-player`: (**done 2026-10-09**)
  - Open DCP(s), CPL picker, load KDM, transport, timeline with reel markers, info panel,
    verify job and report view, and a dropped-frames counter.
  - Handles `NavRequest::OpenDcp` from the Editor ("Play" after Make DCP) and from
    drag-and-drop.
- [x] `kdcp-kdm` *parse only* (**done 2026-10-09**; the builder exists too, since tests need it) (needed here): parse a KDM, check its signature, decrypt the
      CipherValues with the player's private key, and validate the window, CPL ID and
      thumbprint. (Building KDMs is Phase 6.)
- [x] Player decryption cert (**done 2026-10-09**: `kdcp_pipeline::certs::load_or_create_decryption`, "Export certificate…" in the Player): generated on first run and kept in the shared cert store, with
      "Export certificate…" in the menu.
- **Acceptance (all met 2026-10-09):**
  - Plays our 2K DCPs in real time on the M1 with A/V sync within ±1 frame (measured with the
    testkit sync-pip clip).
  - Plays a third-party DCP. For example, a DCP made with DCP-o-matic, or a public
    test/trailer DCP if available.
  - Plays an encrypted DCP once a KDM is loaded.

### Phase 6 — KDM mode (≈4–5 days)
- [x] `kdcp-kdm` build: (**done 2026-10-09**) the ETM/KDM XML (ST 430-1/430-3), CipherValue block packing (§4),
      RSA-OAEP encryption to the recipient, XMLDSig with the signer chain, and all
      formulations. DKDM is the same with our own decryption cert.
- [x] Interop KDM variant. **Not needed:** a KDM is the same ST 430-1/430-3 document for SMPTE
      and Interop DCPs (both use the same key payload), so one format covers both.
- [x] Screens/cinemas DB (**done 2026-10-09**: `kdcp_kdm::db`, with import/export of the whole database; certificate import picks the leaf out of a chain and checks dates and role) (`cinemas.json`) with CRUD, certificate import and validation, and
      trusted devices.
- [x] `kdcp-mode-kdm`: (**done 2026-10-09**; the validity window is typed in each cinema's local time) tree of cinemas and screens with checkboxes, a CPL/DKDM picker, a
      validity picker with timezone, formulation, output options (folder, zip, per cinema,
      filename template), preview of the KDM list, and Create.
- [x] Cross-mode integration: (**done 2026-10-09**; the Player button is enabled when the DCP's project holds the keys) Editor "Make KDMs…" and Player "Make KDM for this DCP" switch to
      KDM mode preloaded with the CPL (`NavRequest::MakeKdms`). Editor "Make self-KDM" works
      without leaving the Editor.
- [x] CLI `kdcp kdm` (**done 2026-10-09**) / `kdcp dkdm` / `kdcp certs`.
- **Acceptance (met 2026-10-09):**
  - A KDM made for **DCP-o-matic Player's** exported decryption cert lets DCP-o-matic Player
    play our encrypted DCP.
  - A KDM for **our** Player works in our Player.
  - `xmlsec1 --verify` accepts the signature.
  - Round-trip: build → parse → same keys.

### Phase 7 — Batch mode + polish + packaging (≈3–4 days)
- [x] (**done 2026-10-09**) `kdcp-mode-batch`: the queue view (§7.2) over the shared engine queue, add projects,
      reorder, pause/resume, cancel, logs per job, "Resume all" after relaunch, and "add many
      files → one DCP each".
- [x] (**done 2026-10-09**) Complete the shared Preferences sections: threads, default container, default J2K
      bitrate, default output folder, ISDCF defaults, signer chain management, and
      certificates.
- [x] (**done 2026-10-09**; Interop subtitle tracks done 2026-10-10) Interop DCPs (moved from Phase 2): MXF Interop labels in `kdcp-mxf` (no body partition, OP-Atom label 04010101, SubDescriptors UL v02, RIP), Interop
      CPL/PKL/ASSETMAP/VOLINDEX (extensionless files, `asdcpKind` types, decimal ScreenAspectRatio, no CompositionMetadataAsset) and RSA-SHA1 signing. Validated with our verifier,
      ClairMeta, dcpverify (`--ignore-bv21-smpte`) and a klvwalk diff against `asdcp-wrap` without `-L` (`interop_oracle.rs`, `pipeline.rs`).
- [x] (**done 2026-10-09**: `dcp.three_d` + per-content `video.eye` (left/right/side-by-side/top-bottom/both); two picture passes over "eye films" then interleaved into one ST 429-10 MXF (`stereo.rs`); `MainStereoscopicPicture` CPL; ISDCF `-3D`; structure matches `asdcp-wrap -3`; ClairMeta and dcpverify pass; the Player shows the left eye. Not yet: anaglyph/side-by-side 3D preview, Interop 3D oracle run) 3D support end-to-end (L/R inputs → ST 429-10 stereo MXF, CPL MainStereoscopicPicture).
- [x] (**done 2026-10-09**: `Film.reference` (Editor "Version of → Original DCP…", `kdcp set <p> reference=<OV dir>`); `vf.rs` writes only new subtitle/sound tracks and the CPL points at the OV's picture/sound assets with their hashes; the reader now parses ST 429-16 metadata and Interop decimal aspect ratios. Encrypted VFs, Interop VF subtitles and VF + OV verification added 2026-10-10) VF/OV support: reference assets from the OV instead of
      re-encoding.
- [x] (**done 2026-10-09**: new crate `kdcp-export`; `kdcp export <dcp> -o f.mp4|f.mov [--format prores] [--half] [--kdm]`; Player "Export video…". LGPL FFmpeg has no libx264, so MP4 = `h264_videotoolbox` + AAC, MOV = `prores_ks` + PCM) Export (DCP → MP4/ProRes via FFmpeg) for screeners.
- [~] (**partly done 2026-10-09**: `cargo xtask package` builds an ad-hoc-signed arm64 KDCP.app with a bundled LGPL FFmpeg 9.0.2 (`cargo xtask ffmpeg`; Homebrew FFmpeg is GPL and is NOT bundled) and a .dmg; universal binary, Developer ID and notarization open) Packaging (`xtask package`):
  - One **`KDCP.app`** (bundle ID `co.ketcom.kdcp`, `KDCP.icns` from §2.5, min macOS 13) with
    bundled FFmpeg dylibs (LGPL build, relinked with `install_name_tool` to
    `@executable_path/../Frameworks`), fonts and licence files.
  - `Info.plist` document types for `.kdcp` projects and folders.
  - A `.dmg`. (The universal binary moved to Phase 9 on 2026-10-10.)
  - Codesign with ad-hoc signing for now. Developer ID signing and notarization need a Ketcom
    Apple Developer account (ask the user).
- **Acceptance:** a full manual QA checklist (§10) passes on macOS.

### Phase 8+ — After v1 (backlog, not ordered)
- [ ] `RemoteEngine` + headless `kdcp engine serve` (IPC over local or network sockets) for
      network encode servers: the engine distributes frames to other KDCP nodes.
- [~] (**done 2026-10-10 except QCD**) **Verifier Bv2.1 gaps** found by comparing with dcpverify on the official Tears of Steel
      4K DCP (2026-10-08):
  - PKL/CPL AnnotationText must match ContentTitleText.
  - CPL assets must carry `<Hash>`.
  - Picture size must be one of the allowed Bv2.1 sizes (e.g. reject 4096×1714).
  - QCD/quantisation checks.
  Also run dcpverify and our verifier side by side on several real DCPs.
- [x] (**closed 2026-10-10 by the user: "it's now perfect"**) **Native encoder speed, round 2.**
  - Result on the M1 (Tears of Steel): 2K Scope 150 Mbit/s **36.3–37.0 fps = 2.0× OpenJPEG**
    (18.2–18.4); 4K Scope 250 Mbit/s **13.7 fps = 2.25×** (6.1). PSNR −0.07/−0.10 dB vs
    OpenJPEG; output byte-identical to before the round; ClairMeta, dcpverify and our verifier clean.
  - What worked: lean MQ coder, resumable Tier-1 for early-stop recoding, line-based DWT with the
    colour transform streamed into it, code-block gather inside the Tier-1 tasks, sorted-hull
    rate control. Rejected experiments are in GPUa.md ("Phase 8 speed round 2 log").
  - Not pursued (optional, only if speed is wanted again): Tier-1 context-modelling redesign,
    T2/rate-control remainder, a λ estimate for the first frames in flight.
- [ ] **GPU encoding (moved from Phase 2.5 on 2026-10-09).** Start from what exists:
  - `kdcp_j2k::gpu::GpuT1`: WGSL Tier-1, byte-identical to the CPU coder.
  - `GpuEncoder`: CPU/GPU split per frame.
  - On the M1 it reaches 7.4 fps against 16+ fps on the CPU. Analysis is in GPUa.md
    ("GPU Tier-1 spike").
  - **Next ideas:**
    - A cooperative kernel (one SIMD group per code-block, lanes build contexts/symbols in
      parallel, the MQ coder sequential).
    - Flag words in threadgroup memory.
    - Benchmark on Pro/Max/Ultra GPUs, where the GPU/CPU core ratio is far better.
  - Also GPU ICT/DWT if the CPU becomes Tier-1-free elsewhere.
  - Enable it only when its self-benchmark beats the CPU.
- [ ] Optional grok encoder plugin (AGPL, separate download). (GPU and native encoders
      moved to Phase 2.5.)
- [~] (**first slice done 2026-10-10**: `kdcp qc`; image PSNR/SSIM, thumbnails, PDF and a GUI button still open) **Quality-control report** (idea from EasyDCP's QC):
  - One click after Make DCP (and on any DCP in the Player) gives a red/green report: the
    `kdcp-dcp` verifier results, plus image and audio metrics.
  - **Image:** per-frame PSNR/SSIM between the processed source frame and the decoded DCP
    frame, a list of worst frames with thumbnails, and per-frame bitrate peaks against the
    250 Mbit/s limit.
  - **Audio:** clipping/true peak, LUFS per reel, channel silence/phase checks, and A/V
    duration match.
  - Export as HTML/PDF (and JSON for batch).
- [~] (**metadata edit done 2026-10-10**: `kdcp edit`; re-encode, 2K↔4K, re-key, trim/join, subtitles open) **Re-encode / edit an existing DCP without the source** (idea from EasyDCP's JPEG2000
      transcoder and DCP editing):
  - Change bitrate or resolution (2K↔4K), re-wrap or encrypt/decrypt (with a KDM), and
    edit CPL metadata, markers, ratings and ISDCF name.
  - Trim or join reels, add or replace subtitles, then re-sign and re-hash.
  - Built on `kdcp-mxf` reader/writer + `kdcp-dcp` reader/writer; output verified like any
    DCP.
- [~] (**partly done 2026-10-10**: external subtitles and per-channel meters; waveform, several tracks, custom colour conversion, SDI output open) **Player extras** (idea from EasyDCP Player+):
  - Load external subtitles (SMPTE/Interop XML or MXF, SRT) on top of a DCP while playing.
  - Show several subtitle/caption tracks.
  - An audio waveform and per-channel meters on the timeline, and adjustable output colour
    conversion (P3/Rec.709/custom).
  - **Professional output:** Blackmagic DeckLink / UltraStudio SDI/HDMI via the Desktop
    Video SDK, and 10-bit (30-bit) DisplayPort/HDMI where macOS supports it.
- [ ] A native decode backend using FilmCraft's pure-Rust codecs to remove FFmpeg. **Now the
      Ketkino engine: see [ketkino.md](ketkino.md)** (its own workspace in `ketkino/`).
- [ ] Emailing KDMs (`lettre`), TMS upload (FTP/SCP), DCP-o-matic project import.
- [ ] Atmos/IAB passthrough, CCAP closed captions, HDR/PQ input with tone mapping, an
      audio upmixer.
- [ ] Auto-update, i18n (es/en first). (Windows and Linux installers: Phase 9.)

### Phase 9 — Other platforms (created 2026-10-10 at the user's request; not started)
- [ ] macOS Intel (x86_64) build and a universal `KDCP.app`: needs an Intel build host or an
      x86_64 LGPL FFmpeg and libs; then `lipo` the binaries and relink dylibs.
- [ ] Windows build and installer (portable code behind `cfg`, FFmpeg LGPL DLLs, wgpu DX12).
- [ ] Linux build and package (AppImage or .deb; wgpu Vulkan).
- [ ] Per-platform CI, config/cert paths via `dirs`, and platform equivalents of the macOS shell
      integration (menu bar, single instance, file association).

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

## 10. Manual QA checklist (run before calling v1 done)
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

---

## 11. Risks and mitigations

| Risk | Mitigation |
|---|---|
| MXF details are subtle (ULs, index tables, partitions) | Implement from SMPTE docs. Vendor or adapt FilmCraft's clean-room MXF writer. Test every output with asdcp-info and ClairMeta early (Phase 2). |
| XML C14N/XMLDSig has no mature Rust crate | We control our output format (canonical by construction). Write a focused C14N with tests against `xmlsec1`. |
| OpenJPEG speed | Phase 2.5: our own native + GPU encoder, plus frame parallelism and the encode cache. |
| GPU Tier-1 slower than expected (research shows modest gains) | Per-stage CPU/GPU placement, chosen by self-benchmark; the hybrid fallback rule in Phase 2.5 bounds the effort. |
| Our encoder produces non-conformant or worse-looking codestreams | Bit-identical GPU↔native tests, OpenJPEG decode of every frame, three conformance oracles, PSNR gate against OpenJPEG. |
| FFmpeg build/link pain on macOS | Pin FFmpeg ≥ 6 via brew. Fallback: `ffmpeg-sidecar` (pipe raw frames from the ffmpeg binary). Both sit behind `MediaBackend`. |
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
- 2026-10-10 — **KDCP now decodes with Ketkino (ketkino.md K3).** `kdcp-media` has a
  `KetkinoBackend`; `open_movie` / `open_movie_preview` choose between it and FFmpeg
  (Preferences → Media → Decoder, or `KDCP_DECODER`); the default tries Ketkino and falls back to
  FFmpeg for what it can't decode. Editor preview of 4K H.264 went from 46 to 182 fps. The earlier
  decision above ("no Rust rewrite of FFmpeg") is superseded by the user's request for Ketkino; the
  numbers and details are in ketkino.md §12.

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

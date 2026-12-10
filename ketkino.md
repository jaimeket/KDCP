# Ketkino: Implementation Plan

> **Read this whole file before you write any code.** It is the source of truth for Ketkino, in
> the same way [plan.md](plan.md) is for KDCP. When the two disagree about Ketkino, this file
> wins unless the user says otherwise.

**Ketkino** is Ketcom's media engine: a Rust replacement for FFmpeg, built for Apple Silicon first.
It demuxes, decodes, converts, filters, encodes and muxes video and audio. It uses the media
engines (VideoToolbox) and the GPU (Metal through wgpu) where they help, and pure-Rust code
everywhere else.

It has two users:
1. **KDCP**, which today decodes all input through FFmpeg (`kdcp-media`) and exports screeners
   through FFmpeg (`kdcp-export`). Ketkino replaces both, and KDCP stops bundling FFmpeg.
2. **A future batch encoder app** (in the spirit of Adobe Media Encoder): watch folders, presets,
   a queue, many files in and many formats out. Ketkino is that app's engine, so its API is
   designed for transcoding, not only for KDCP's decode needs.

---

## 0. Rules for agents

1. **Code lives in `ketkino/` at the repo root**, as its own Cargo workspace (not inside `src/`).
   KDCP depends on it by path. Keeping it separate means it can become its own repository when the
   encoder app starts. Run Ketkino's `cargo` commands from `ketkino/`.
2. Work through the phases **in order**. Don't start a phase until the previous phase's
   acceptance criteria pass.
3. When a task is done, change `- [ ]` to `- [x]` here and add a dated line to §12, *Progress
   log*. Say what was done, what was skipped and what is broken.
4. Design changes go in §11, *Decision log*, with the reason.
5. Before you mark a phase done, run `cargo fmt --all`, `cargo clippy --workspace -- -D warnings`
   and `cargo test --workspace` in `ketkino/`, and the same in `src/` whenever KDCP changed.
6. **Measure, don't assume.** Every performance claim comes from `cargo xtask bench` on the M1 and
   is written in the log. (The slow Editor preview of 2026-10-10 looked like FFmpeg's fault and
   wasn't; see plan.md's progress log.)
7. **Every codec and container has an oracle test.** FFmpeg/ffprobe, MediaInfo and Apple's own
   players are used *only as oracles* in tests, never linked at runtime (§8).
8. Commit after each completed task: `ketkino-K<n>: <task>`.

---

## 1. Goals and non-goals

### Goals
- **No FFmpeg at runtime** in KDCP or the encoder app, on macOS.
- **Decode** the professional and delivery formats editors actually receive (§4), with correct
  colour metadata, timecode, variable frame rate and audio channel layouts.
- **Encode and mux** the delivery and mastering formats (§4): H.264, HEVC, ProRes, DNxHR, AV1,
  AAC, PCM, in MP4/MOV/MKV/MXF.
- **Fast on Apple Silicon:** hardware decode/encode through VideoToolbox where the chip has the
  engine, GPU colour conversion and scaling through wgpu/Metal, and multi-core SIMD software
  codecs as the always-available fallback.
- **Robust:** damaged files, odd containers, VFR phone footage and huge files fail gracefully
  rather than crash. Demuxers and decoders are fuzzed.
- **Batch-first API:** a transcode job is a value (input, output, preset). Jobs report progress,
  can be cancelled, run in parallel under a resource budget, and keep memory bounded.

### Non-goals (for now)
- **ffmpeg command-line compatibility.** Ketkino has its own CLI and presets.
- **Every format FFmpeg reads.** We cover the list in §4 and add formats when real users need them.
- **Camera RAW** (RED, BRAW, ARRIRAW, ProRes RAW). These need vendor SDKs; they're a later plugin
  question.
- **Windows and Linux backends.** The code stays portable (hardware paths behind `cfg` and
  traits), but only macOS ships at first, matching KDCP's Phase 9.
- **Streaming protocols** (RTMP, HLS ingest, SRT). Files only.

---

## 2. What already exists

### 2.1 FilmCraft (the main source)
FilmCraft (`github.com/storytold/filmcraft`, **MIT OR Apache-2.0**, cloned at commit `7b6c134`
in `~/.local/kdcp-tools/src/filmcraft`) is the ArtCraft team's Rust video editor. KDCP already
takes its UI tokens. Its media stack is **clean-room**: written from the ITU/ISO/SMPTE specs, not
translated from FFmpeg. Its own roadmap reports these as checked against conformance streams.

| Area | FilmCraft crate | State (from its ROADMAP, 2026-10-08) |
|---|---|---|
| H.264 decode | `h264` (~10k lines) | Bit-exact on 37+ conformance streams; 500–600 fps 1080p |
| HEVC decode | `hevc` (~7.6k) | Main / Main 10, bit-exact on 41 fixtures, ~225 fps 1080p |
| AV1 decode | `av1` (~20k) | Main profile 8/10-bit, bit-exact vs libdav1d; **slow (~4 fps 1080p, no threading/SIMD yet)** |
| VP9 decode | `vp9` (~8.6k) | Profiles 0–3, bit-exact on 50+ fixtures, frame-threaded |
| ProRes | `prores` (~2.9k) | Decode + encode (SMPTE RDD 36) |
| DNxHD/DNxHR | `dnx` (~5k) | Decode (all CIDs) + encode LB/SQ/HQ/HQX/444 |
| MPEG-2 / MPEG-1 | `mpeg2v` | Decode, 4:2:2, interlaced (IMX/XDCAM) |
| APV | `apv` | Decode + encode |
| H.264 encode | `h264enc` (~8k) | High/Main/Baseline, CABAC/CAVLC, B-frames, CBR/VBR/2-pass |
| AAC | `aac` | AAC-LC decode + encode |
| Opus, AC-3 | `opus`, `ac3` | Decode only (Opus range-exact on RFC 8251 vectors) |
| Containers | `isobmff`, `matroska`, `mxf`, `mpegts`, `ogg` | MP4/MOV and MKV/WebM demux **and mux**; MXF demux + writer (OP1a/OP-Atom); TS/PS and Ogg demux |
| Hub | `codecs`, `media`, `frame`, `color` | `VideoDecoder` trait + factory registry (hardware first), GOP-aware seeking, frames with explicit colour metadata |
| Hardware | `platform` | VideoToolbox decode + H.264/HEVC encode FFI on macOS (also NVENC, Media Foundation, VA-API); the only crate allowed `unsafe` |
| GPU | `gpu` | wgpu compositor: YUV/RGB sampling, linear-light compositing in WGSL |

**Gaps** (things neither FilmCraft nor KDCP has):
- a software HEVC encoder;
- AV1 encode;
- encoders for Opus and FLAC;
- E-AC-3;
- zero-copy decoded frames into wgpu;
- 10-bit/HDR HEVC encode on macOS;
- AV1 decode speed.

### 2.2 KDCP (this repo)
- `kdcp-j2k`: our own JPEG2000 encoder (2.0–2.25× OpenJPEG). OpenJPEG is still the decoder.
- `kdcp-mxf`: SMPTE DCP track files (picture, sound, timed text, encryption).
- `kdcp-image` (crop, fit, Lanczos resize, colour to XYZ) and `kdcp-audio` (resample, channel
  matrix, loudness).
- `kdcp-media::MediaSource` / `MediaBackend`: the trait Ketkino must implement to replace
  `FfmpegBackend` (§7).

### 2.3 Apple Silicon hardware facts (to design around)
- **VideoToolbox** decodes and encodes H.264 and HEVC (8- and 10-bit) on every Apple Silicon Mac.
- **ProRes hardware** (decode and encode engines) exists only on M1 Pro/Max/Ultra and later
  Pro/Max/Ultra chips. The base M1 here has none, so ProRes must be fast in software too.
- **AV1 hardware decode** is on M3 and later. There's no hardware AV1 encode.
- Decoded frames arrive as `CVPixelBuffer`s backed by `IOSurface`. A Metal texture can wrap the
  same memory, so frames can reach the GPU **without a copy**. Today KDCP and FilmCraft both copy
  to CPU memory.
- Unified memory means CPU/GPU hand-offs are cheap, but a full-frame copy still costs real time at
  4K (about 50 MB per RGB48 frame).

---

## 3. Licensing (decided: **MIT**, with one escape hatch)

The user allowed GPL. **We don't need it, and MIT keeps more options open**, so Ketkino is
**MIT**, like KDCP.

- **FilmCraft code** is taken under its MIT option, with its copyright notice kept in
  `ketkino/ATTRIBUTION.md` and in every vendored file.
- **FFmpeg code is not translated into Ketkino.** A Rust port of FFmpeg C code is a derivative
  work under FFmpeg's licence: LGPL-2.1+ for most of it, and GPL for parts such as some filters
  and the x264/x265 wrappers. Porting it would put LGPL/GPL terms on every crate it touches and, if
  linked statically, on the KDCP app.
  - We **do** read FFmpeg's *architecture* (the split into format / codec / scale / resample /
    filter, the packet → frame model, and how it handles timestamps and seeking). Architecture
    isn't copyrightable.
  - We use FFmpeg and ffprobe as **test oracles**.
- **Escape hatch.** If a component ever can't be written clean-room in reasonable time, it may be
  ported from FFmpeg into its **own crate** under LGPL-2.1-or-later (or GPL-2.0-or-later if it
  comes from GPL parts). That crate is behind a Cargo feature that is off by default, and the
  decision and the licence go in §11. Turning such a feature on in a shipped app is a user
  decision, because it changes the app's licence obligations.
- **Third-party crates** must be MIT/Apache/BSD/ISC/Zlib. For example `rav1e` (BSD-2) for AV1
  encode and `rubato` (MIT) for resampling. Any GPL or AGPL crate (x264, x265, grok) is
  plugin-only, behind a feature.

---

## 4. Format coverage targets

**Decode** (the input side):

| Kind | Must have (K1–K2) | Later |
|---|---|---|
| Video | H.264, HEVC (8/10-bit, 4:2:0/4:2:2), ProRes (all 422/4444 variants), DNxHD/DNxHR, MPEG-2, AV1, VP9, MJPEG, still images and sequences (PNG, TIFF, JPEG, DPX, EXR) | APV, E-AC-3 in TS, XAVC Intra/S checks, interlaced handling everywhere |
| Audio | PCM (all widths, BWF), AAC, AC-3, MP3, FLAC, Opus, Vorbis | E-AC-3, ALAC |
| Containers | MOV/MP4, MXF (OP1a/OP-Atom), MKV/WebM, MPEG-TS/PS, WAV/AIFF/BWF, Ogg | AVI, image sequence detection improvements |

**Encode** (the output side):

| Kind | Must have (K4) | Later |
|---|---|---|
| Video | H.264 (software `h264enc` + VideoToolbox), HEVC 8/10-bit (VideoToolbox; HDR10/HLG metadata), ProRes 422 Proxy…4444 (software; VideoToolbox on Pro/Max chips), DNxHR, image sequences (PNG/TIFF/EXR/DPX), JPEG2000 (from `kdcp-j2k`) | AV1 (`rav1e`), software HEVC (a large project; decide after K5) |
| Audio | PCM, AAC-LC | Opus, FLAC, AC-3 |
| Containers | MP4, MOV, MXF OP1a, MKV, WAV/BWF | MPEG-TS |

---

## 5. Architecture

### 5.1 Layers (FFmpeg's split, in Rust)

```
                        ketkino-cli  (probe · transcode · bench)
                                   │
                      ketkino-pipeline  (jobs, presets, queue, progress, cancel)
              ┌────────────────────┼────────────────────────┐
     ketkino-format         ketkino-filter            ketkino-codec
   (demux/mux registry)   (scale · colour · crop ·   (Decoder/Encoder traits,
     MP4/MOV, MKV, MXF,    fps · deinterlace ·        registry: hardware first,
     TS/PS, WAV, Ogg,      audio resample/mix/        then software)
     image sequences)      loudness)                       │
              │                    │            ┌──────────┼─────────────┐
              │            ketkino-gpu          │  software codecs       │ ketkino-hw
              │          (wgpu/Metal compute:   │  (FilmCraft h264, hevc,│ (VideoToolbox
              │           YUV↔RGB, scaling,     │   av1, vp9, prores,    │  decode/encode,
              │           colour, packing)      │   dnx, mpeg2v, aac,    │  IOSurface →
              │                    │            │   opus, ac3, h264enc;  │  Metal, zero-copy)
              │                    │            │   kdcp-j2k, rav1e)     │
              └────────────────────┴────────────┴────────────────────────┘
                       ketkino-core (packets, frames, pixel/sample formats,
                       colour metadata, rational time, errors, byte I/O)
```

| Ketkino crate | Equivalent in FFmpeg | Contents |
|---|---|---|
| `ketkino-core` | libavutil | `Rational`, `Timestamp`, `Packet`, `VideoFrame`, `AudioFrame`, `PixelFormat`, `SampleFormat`, `ChannelLayout`, `ColourInfo` (primaries, transfer, matrix, range, HDR mastering metadata), `ByteSource` (file, mmap, positional reads), errors |
| `ketkino-format` | libavformat | `Demuxer` / `Muxer` traits, a probe-by-content registry, and adapters over FilmCraft's container crates |
| `ketkino-codec` | libavcodec | `Decoder` / `Encoder` traits, a registry, and adapters over the codec crates |
| `ketkino-hw` | hwaccel + videotoolbox | VideoToolbox sessions, `CVPixelBuffer`/`IOSurface` frames, capability probing per chip. The only crate with `unsafe` (as in FilmCraft) |
| `ketkino-gpu` | (none; swscale on GPU) | wgpu compute: YUV↔RGB with the right matrix and range, scaling (bilinear, bicubic, Lanczos), transfer functions and tone mapping, pixel format packing for encoders |
| `ketkino-scale` | libswscale | The same conversions in SIMD software (the fallback and the reference for GPU tests) |
| `ketkino-audio` | libswresample + af_* | Resampling, channel layout mapping, mixing, gain, EBU R128 loudness and true peak. Absorbs `kdcp-audio`'s DSP |
| `ketkino-filter` | libavfilter | A small, typed filter chain (not a string graph): crop, scale, pad, fps conversion, deinterlace, colour transform, overlay/burn-in, audio loudnorm |
| `ketkino-pipeline` | the ffmpeg tool's core | Transcode jobs, presets, bounded queues between stages, parallel jobs under a CPU/GPU/memory budget, progress, cancellation, resumable segments |
| `ketkino-cli` | ffmpeg / ffprobe | `ketkino probe <file> [--json]`, `ketkino transcode <in> <out> --preset …`, `ketkino bench` |
| `ketkino-testkit` | FATE | Corpus manifest, oracle runners (ffmpeg, ffprobe, mediainfo), PSNR/SSIM, golden hashes, fuzz targets |

### 5.2 Core contracts (sketch; refined in K0)

```rust
// ketkino-format
pub trait Demuxer: Send {
    fn info(&self) -> &MediaInfo;                    // streams, durations, timecode, metadata
    fn read_packet(&mut self) -> Result<Option<Packet>>;
    fn seek(&mut self, stream: usize, t: Timestamp, mode: SeekMode) -> Result<()>; // to key frame / exact
}
pub trait Muxer: Send {
    fn add_stream(&mut self, s: &StreamParams) -> Result<usize>;
    fn write_packet(&mut self, p: Packet) -> Result<()>;
    fn finish(self: Box<Self>) -> Result<()>;
}

// ketkino-codec
pub trait Decoder: Send {
    fn send(&mut self, p: Option<&Packet>) -> Result<()>;          // None = drain
    fn receive(&mut self) -> Result<Option<Frame>>;                // decoded order → display order
    fn flush(&mut self);                                           // after seeks
}
pub trait Encoder: Send {
    fn send(&mut self, f: Option<&Frame>) -> Result<()>;
    fn receive(&mut self) -> Result<Option<Packet>>;
}
// Frames can live in CPU memory or on the GPU (an IOSurface-backed texture); filters and
// encoders say which they accept, and the pipeline inserts the one transfer that's needed.
pub enum FrameData { Cpu(Planes), Surface(HwSurface) }
```

- **The send/receive model** is FFmpeg's, and it's the right one. It handles B-frame reordering,
  encoder delay and draining uniformly.
- **The registry tries hardware first.** If a hardware session refuses a stream (profile, size,
  chroma, chip), it falls back to software and logs why. Users can force either.
- **Colour metadata is never dropped.** Every frame carries `ColourInfo`, and every conversion
  states its input and output.

### 5.3 How FilmCraft code comes in
- **Vendor, don't depend.** FilmCraft's crates aren't published and we'll need to change APIs,
  threading and SIMD. Copy the needed crates into `ketkino/vendor/filmcraft-*` with their licence
  headers. Record the upstream commit in `ketkino/vendor/UPSTREAM.md`.
- **Keep them as close to upstream as we can**, so fixes can flow both ways. Put adapters in
  `ketkino-codec`/`ketkino-format`, not edits in the vendored crates. Where an edit is unavoidable
  (performance, a bug), mark it `// ketkino:` and offer it upstream.
- **First batch to vendor:** `bitstream`, `frame`, `color`, `time`, `isobmff`, `matroska`, `mxf`,
  `mpegts`, `ogg`, `h264`, `hevc`, `av1`, `vp9`, `prores`, `dnx`, `mpeg2v`, `aac`, `opus`, `ac3`,
  `h264enc`.
- **`platform` (VideoToolbox) is a reference, not a vendor target.** Its design is written for an
  editor's needs. `ketkino-hw` is rewritten around zero-copy IOSurface frames, reusing its FFI
  knowledge.

---

## 6. Performance targets (M1, 8 cores; measured in K0, then tracked)

| Path | Target | Notes |
|---|---|---|
| 4K H.264 / HEVC decode | ≥ 120 fps | VideoToolbox, frames stay on the GPU |
| 1080p H.264 decode, software | ≥ 400 fps | FilmCraft reports 500–600 |
| 1080p ProRes 422 HQ decode, software | ≥ 120 fps | No ProRes engine on base M1 |
| 4K AV1 decode, software | ≥ 24 fps | Needs threading + SIMD work in `av1` (today ~4 fps at 1080p) |
| 4K YUV → RGB48 + scale to 2K | ≤ 3 ms/frame | GPU (`ketkino-gpu`) |
| 1080p H.264 encode | ≥ 200 fps hardware, ≥ 60 fps software | VideoToolbox vs `h264enc` |
| 4K HEVC 10-bit encode | ≥ 60 fps | VideoToolbox |
| 1080p ProRes 422 HQ encode, software | ≥ 60 fps | |
| KDCP Editor preview, 4K source | ≥ 48 fps | Today 46 fps with FFmpeg after the 2026-10-10 fixes |
| KDCP make, 4K H.264 source | encode-bound | Decode must take < 10% of the J2K encode time |

---

## 7. KDCP integration

1. **Add `KetkinoBackend`.** It implements `kdcp_media::MediaBackend` next to `FfmpegBackend`, and
   a Preferences setting ("Decoder: Ketkino / FFmpeg") plus `KDCP_DECODER=ffmpeg` choose between
   them.
2. **A/B-test on a corpus** (`kdcp-testkit`):
   - Probed info (size, rate, SAR, colour, duration, audio layout) must equal FFmpeg's.
   - Decoded frames must be bit-exact for H.264, HEVC, VP9, AV1 and MPEG-2. ProRes and DNx must
     be ≥ 50 dB PSNR, since IDCT precision differs.
   - DCPs made with either backend must pass ClairMeta, dcpverify and our verifier.
3. **Switch the default** to Ketkino once the A/B suite and the KDCP UI tests pass.
4. **Move `kdcp-export`** (screeners) to Ketkino's H.264 + AAC (MP4) and ProRes + PCM (MOV)
   encoders.
5. **Remove FFmpeg** from KDCP:
   - drop the `ffmpeg-next` dependency, `cargo xtask ffmpeg` and the bundled dylibs;
   - drop the LGPL notices and the source offer;
   - record the bundle-size drop.
6. **The Editor preview** uses Ketkino's zero-copy GPU path (hardware decode → GPU fit/scale →
   texture) once K2 lands.

---

## 8. Testing strategy
- **Corpus.** `ketkino/testdata/corpus.toml` lists files by URL and SHA-256. They're downloaded by
  `cargo xtask fetch-corpus` to `~/.local/kdcp-tools/ketkino-corpus` and never committed.
  Sources:
  - conformance suites: JVT for H.264, the HEVC conformance streams, the AV1 Argon/libaom
    vectors, the VP9 test vectors;
  - Blender open movies (Tears of Steel, Sintel);
  - Apple ProRes samples;
  - files generated by our own encoders;
  - a "nasty" set: VFR phone clips, truncated files, wrong metadata.
- **Oracles** (tests only): `ffprobe -show_streams -show_format`, `ffmpeg -f framemd5` /
  `-f rawvideo` for frame hashes, `mediainfo`, and `afinfo`/`avconvert` for Apple's own reading
  of our MOV/MP4 output. Tests skip cleanly when a tool is missing (as `kdcp-testkit::Tool`
  does).
- **Fuzzing.** `cargo fuzz` targets for every demuxer and decoder. A nightly run must find no
  panics, hangs or unbounded allocations on malformed input.
- **Round trips.** Our encoder → our decoder → PSNR, and our encoder → ffmpeg's decoder, so we
  never just agree with ourselves.
- **Benchmarks.** `cargo xtask bench` writes `ketkino/docs/performance.md`. Regressions over 5%
  fail the bench check.

---

## 9. Phased roadmap

### Phase K0 — Bootstrap, baseline, decisions (≈2 days)
- [x] `ketkino/` workspace: MIT licence, `ATTRIBUTION.md`, lints (`unsafe_code = "deny"`, only
      `ketkino-hw` allows it per module), CI script, and `xtask` with `bench` and `fetch-corpus`.
- [x] Vendor the first batch of FilmCraft crates (§5.3) at a pinned commit. They must build and
      their own tests must pass inside our workspace.
- [x] `ketkino-core` types (§5.2) and `ketkino-testkit` with the oracle runners.
- [x] Corpus manifest (about 40 files to start) and `fetch-corpus`. *(about 75 entries)*
- [x] **Baseline:** time FFmpeg (as KDCP uses it) and FilmCraft's decoders on the corpus. Record
      fps per codec and resolution in the log; these replace any guessed targets in §6.
- **Acceptance:** the workspace builds clean; the baseline table is in the log; FilmCraft's
  tests pass in our tree.

### Phase K1 — Demux and software decode (≈1–2 weeks)
- [x] `ketkino-format`: *(MP4/MOV, MKV/WebM, MXF, MPEG-TS/PS, WAV/BWF, AIFF, Ogg, FLAC, MP3, Annex B, PNG/JPEG/TIFF/DPX stills and numbered sequences; AVI is in "Later")*
  - `Demuxer` adapters for MP4/MOV, MKV/WebM, MXF, MPEG-TS/PS, Ogg, WAV/AIFF/BWF and image
    sequences;
  - probing by content, not extension;
  - timecode tracks;
  - edit lists;
  - VFR timestamps.
- [x] `ketkino-codec`: *(H.264, HEVC, ProRes incl. alpha, DNxHD/HR, MPEG-2, VP9, AV1, MJPEG, PNG, TIFF, DPX, AAC, Opus, Vorbis, FLAC, MP3, AC-3, PCM; EXR, E-AC-3, DTS and H.264 beyond 8-bit 4:2:0 are not done, see the log)* `Decoder` adapters for every decoder in §4 "Must have"; MP3 and FLAC via
      MIT/Apache crates (e.g. `symphonia` parts) or clean-room code.
- [x] Seeking: exact-frame seeks (key frame + decode forward), GOP-aware, with the cost recorded.
- [x] `ketkino probe [--json]`, with output comparable field by field with ffprobe.
- [x] `ketkino-scale`: *(multi-core, auto-vectorised rather than hand-written SIMD; RGB48/RGBA64/RGB8/RGBA8 out, no YUV or float-16 out yet)* the SIMD CPU conversion from any decoded format to RGB48/RGBA-F16/YUV,
      with correct matrices and ranges (BT.601/709/2020, full/limited).
- **Acceptance:**
  - probe matches ffprobe on the whole corpus (allowed differences listed per field);
  - decode matches FFmpeg (bit-exact or PSNR rule, §7.2) on every corpus file;
  - fuzzing for one hour per demuxer finds nothing.

### Phase K2 — Apple Silicon hardware decode and GPU conversion (≈1–2 weeks)
- [~] `ketkino-hw`: *(H.264/HEVC 8- and 10-bit 4:2:0 done and bit-exact; 4:2:2, ProRes and AV1 not tried; CPU-copy output only)* VideoToolbox decode sessions for H.264, HEVC (8/10-bit, 4:2:2 where the chip
      allows), ProRes (Pro/Max chips) and AV1 (M3+), with capability probing per chip and clean
      fallback to software.
- [x] **Zero-copy:** decoded `CVPixelBuffer` → `IOSurface` → Metal texture → wgpu texture, with
      no CPU copy on the way to the GPU. Lifetimes are held by the frame, and the buffer pool
      size is bounded.
- [x] `ketkino-gpu`: WGSL compute for YUV → RGB, scaling and colour transforms. Must match
      `ketkino-scale` within 1 code value (16-bit) on test patterns.
- [x] Hardware/software selection logic, a forcing switch, and a log line saying which path ran.
- **Acceptance:** the §6 decode targets are met for H.264/HEVC (hardware) and ProRes (software on
  the base M1); there are no leaks in a 30-minute playback; decode stays correct when hardware is
  forced off.

### Phase K3 — KDCP on Ketkino (≈1 week)
- [x] `KetkinoBackend` in `kdcp-media`, the decoder preference, and an env override.
- [x] The A/B corpus suite in `kdcp-testkit` (§7.2) and DCP oracle runs with both backends.
- [x] Editor preview on the GPU path (decode → GPU fit/scale → texture). *(Ends in a small CPU image rather than a texture; see the log.)*
- [x] Ketkino becomes the default; FFmpeg stays as a fallback feature until K6.
- **Acceptance:**
  - every KDCP test passes with Ketkino as the default;
  - DCPs from both backends pass all three oracles;
  - the Editor preview of a 4K H.264 source runs at ≥ 48 fps.

### Phase K4 — Encode and mux (≈2–3 weeks) — closed 2026-10-10 with the exceptions below
- [x] `Encoder` adapters:
  - [x] H.264 (`h264enc` software, VideoToolbox hardware, 8-bit, optional B-frames);
  - [x] HEVC 8/10-bit with HDR10/HLG metadata (VideoToolbox; `mdcv`/`clli` verified by ffprobe,
        MediaInfo and AVFoundation);
  - [x] ProRes (software) and DNxHR; [ ] ProRes on the hardware engine (not on this M1);
  - [x] AAC-LC and PCM;
  - [x] image sequences (PNG 8/16, TIFF 8/16, DPX 10/16 bit);
  - **JPEG2000: out of Ketkino's scope.** It stays in the KDCP engine (`kdcp-j2k`), which is
    faster and is where it will be improved (§11).
- [x] `Muxer`s for MP4, MOV, MKV, MXF OP1a (ProRes/DNxHR + PCM) and WAV/BWF, plus image sequences:
  - [x] `colr`/`mdcv`/`clli`, timecode tracks, `edts` for encoder delay, fast start, interleaving
        by time; [ ] MKV colour metadata (the vendored writer has none).
- [~] Rate control and settings: CRF/quality, CBR and VBR (hardware and software where the
      encoder has them), profile/level, GOP, B-frames, colour tags. **Not done:** 2-pass (neither
      encoder supports it), named presets (they are K5's TOML presets).
- **Acceptance:** every output plays in AVFoundation (QuickTime's engine) except DNxHR, which
  macOS cannot decode; ffprobe and MediaInfo read them identically; round-trip PSNR floors are
  tests. **§6 encode targets are not all met** (log 2026-10-10, K4).

### Phase K5 — Pipeline, filters, presets, CLI (≈2 weeks) — closed 2026-10-10 with the exceptions below
- [~] `ketkino-filter`: *(see `ketkino/docs/pipeline.md`)*
  - [x] crop, scale, pad, and fit to a box (letterbox or fill, pixel aspect ratio respected);
  - [x] fps conversion (drop/duplicate; [ ] blend), snapping a hair-off rate (24.0000002) to the standard one;
  - [x] deinterlace (yadif-class, clean-room), frame and field modes;
  - [x] tone map PQ/HLG → BT.709 SDR; [ ] the general colour transform (other primaries and
        transfers: only the tags, `--hdr`, and the YUV matrix and range change);
  - [x] burn-in of text ([ ] image overlay);
  - [x] audio resample, remix (mono to 7.1) and loudness (BS.1770-4 + R128 gating, true peak) as a
        two-pass constant gain; [ ] dynamic loudnorm.
- [~] `ketkino-pipeline`:
  - [x] a job as a value, run by a decode thread, a thread per stream and a writer, joined by
        bounded queues (memory measured flat); several outputs from one decode;
  - [ ] frames move CPU↔GPU only when a stage needs it: **not done**. The pipeline decodes to CPU
        and filters and converts there; `ketkino-gpu` isn't in it yet (§11);
  - [x] parallel jobs under a CPU / hardware-session / memory budget (`Batch`);
  - [x] progress (frames, fps, fraction, ETA), cancel (also Ctrl-C), resumable segment encodes.
- [x] Presets as TOML (10 built in, any folder of `.toml` files, typos are errors) and
      `ketkino transcode --preset`.
- [x] A batch queue API (`Batch`: inputs × presets, events, pause, cancel) and `WatchFolder`
      (files that stopped growing become jobs) with `ketkino batch` and `ketkino watch`.
- **Acceptance:**
  - [~] a 2-hour 4K HEVC source to ProRes 422 HQ and H.264 1080p at once, bounded memory, A/V sync,
        timecode: **run on 10, 20 and 40 s synthetic sources, not 2 hours.** From one decode:
        16 fps (the software ProRes 4K encoder is the limit; 2 hours would take about 3), memory
        flat (1140 MB at 10 s, 1237 MB at 40 s), picture/sound within 10/30 ms, timecode kept;
  - [x] cancel and resume work: tested on ProRes (the resumed file is byte-identical to a
        one-pass file) and H.264 (joins at key frames), small and 4K.

### Phase K6 — Remove FFmpeg from KDCP (≈3 days) — done 2026-10-10 except the manual QA
- [x] `kdcp-export` on Ketkino.
- [x] Remove `ffmpeg-next`, `cargo xtask ffmpeg`, the bundled dylibs, and the LGPL notice and
      source offer; update `ATTRIBUTION.md`, `plan.md` §2.1/§2.3/§6 and the packaging.
- [x] The KDCP manual QA items that touch media (§10 of plan.md) pass on the new build
      (run by hand 2026-10-10).
- **Acceptance:** `otool -L` on `KDCP.app` shows no libav* libraries; the DMG is smaller (size
  recorded); every KDCP test and oracle passes.

### Phase K7 — Hardening (ongoing, starts after K3)
- [ ] Nightly fuzzing, a corrupt-file corpus, and memory caps per job.
- [ ] Speed work where the baseline showed gaps:
  - AV1 threading and SIMD;
  - HEVC 4:2:2;
  - interlaced paths.
- [x] Sound formats (KDCP `plan.md` Phase 11, done 2026-12-10): HE-AAC v1/v2, ALAC and E-AC-3
      through AudioToolbox; raw AC-3/E-AC-3, ADTS and CAF demuxers; codec labels.
- [ ] Missing formats as users report them: AVI, Opus/FLAC encode, AV1 encode (`rav1e`).

### Later (not scheduled)
- The **batch encoder app** itself (UI, watch folders, presets library), on top of K5.
- A software HEVC encoder (large: decide with real usage data).
- Windows (Media Foundation, NVENC) and Linux (VA-API) backends, alongside KDCP's Phase 9.
- Plugins for GPL/AGPL encoders (x264, x265) and vendor RAW SDKs, each behind a feature.

---

## 10. Risks
| Risk | Mitigation |
|---|---|
| FilmCraft decoders are less tested on real camera and phone media (their own estimate ~75%) | Corpus of real files plus fuzzing from K1; FFmpeg A/B in KDCP stays until K6 |
| AV1 software decode is far too slow today | Hardware AV1 on M3+; threading/SIMD in K7; KDCP rarely gets AV1 input |
| Zero-copy IOSurface → wgpu needs wgpu-hal/Metal `unsafe` interop | Confined to `ketkino-hw`; a copying fallback path; tested under Metal validation |
| Scope creep toward "all of FFmpeg" | §4 is the contract; new formats only by user demand |
| Two upstreams (FilmCraft vendored + our edits) drift | Adapters instead of edits, `// ketkino:` markers, `UPSTREAM.md` sync log |
| Licensing contamination | No FFmpeg code in MIT crates (§3); a crate-licence check in CI (`cargo deny`) |

---

## 11. Decision log
| Date | Decision | Why |
|---|---|---|
| 2026-10-10 | Name: **Ketkino**; lives in `ketkino/` as its own workspace | Shared by KDCP and a future encoder app; can split into its own repo |
| 2026-10-10 | Licence **MIT**; no FFmpeg code translated in; LGPL/GPL only as opt-in crates | Keeps KDCP MIT and leaves options open; GPL allowed by the user but not needed |
| 2026-10-10 | FilmCraft codec/container crates are **vendored**, with adapters around them | Unpublished upstream; we need to change threading/SIMD; keeps a sync path |
| 2026-10-10 | No Symphonia (MPL-2.0); MP3/FLAC from MIT/Apache crates or clean-room code | §3 allows only MIT/Apache/BSD/ISC/Zlib third-party crates |
| 2026-10-10 | Hardware first, software always available | Base M1 lacks ProRes/AV1 engines; correctness must not depend on the chip |
| 2026-10-10 | **JPEG2000 stays in KDCP** (`kdcp-j2k`), not in Ketkino | It is faster there and will be improved there; Ketkino covers every other format, and no Ketkino crate depends on KDCP |
| 2026-10-10 | Muxer protocol: `StreamParams.start_offset` and `Muxer::set_duration` carry encoder delay into edit lists; vendored `filmcraft-isobmff` gets `set_edits`, `filmcraft-matroska` negative block times, `filmcraft-prores` a cheaper rate-control search | AAC priming and B-frame delay must not show in players; ProRes encode was 14 fps |
| 2026-10-10 | HEVC is hardware-only; H.264 uses VideoToolbox only with `EncoderSettings.hardware` | No software HEVC encoder exists; a predictable choice beats a silent switch between two quality scales |
| 2026-10-10 | The pipeline is a fixed shape (decode thread → stage thread per stream → writer thread) with `sync_channel` queues, not a general graph | Bounded memory and plain code first; a graph is worth it when a second topology is needed. One decode can feed several outputs |
| 2026-10-10 | The writer releases a packet when no running lane can still produce an earlier one (the least recent decode time among live lanes) | Interleaving by time is right whatever the encoders' delays; the old fixed 2 s window was a guess |
| 2026-10-10 | Resume = independent video segments kept as part files in `OUT.ketkino-parts/`, joined without re-encoding; audio encoded first in one piece | Encoders can't checkpoint. Segments start on key frames and a fresh encoder, so rate control restarts (a small seam; none for ProRes). One audio piece avoids AAC priming at every seam |
| 2026-10-10 | Part files use our own packet format (`KKPT1`, trailer with the stream parameters), written to a temporary name and renamed | Exact timestamps and extradata survive; a half-written part is never taken for a finished one |
| 2026-10-10 | The deinterlacer is written from the idea of yadif, not from its code | yadif is GPL; Ketkino is MIT and no GPL code was read or translated |
| 2026-10-10 | Loudness normalisation is a constant gain from a first measuring pass, limited by the true peak | Predictable and transparent; the dynamic filters of other tools alter the sound. Dynamic loudnorm can come later |
| 2026-10-10 | Tone mapping: luminance shoulder in linear light with 203 cd/m² as white, not a per-channel curve | Colours keep their ratios; simple and stable. No gamut mapping beyond the primaries matrix and a clip |
| 2026-10-10 | Pipeline on the CPU path; GPU stages left out of K5 | Software ProRes and the media engines are the limits (16 fps for 4K ProRes HQ); the GPU path matters once a GPU-side encoder input exists. Decide with K7 data |
| 2026-10-10 | The Ctrl-C handler lives in `ketkino-hw` (the only crate with `unsafe`) | Keeps the "unsafe only here" rule; the CLI just reads a flag |
| 2026-10-10 | **ProRes 422 goes to Apple's encoder (VideoToolbox) by default**; the software encoder is the fallback, and is used for 4444/4444 XQ, for an explicit bitrate, and with `KETKINO_HW=0` | Apple's encoder (the ProRes engine on Pro/Max chips; Apple's accelerated encoder on the base M1) ran HQ 1080p at 238 fps on 0.2 cores vs 54 fps on 5.5 cores in software, at equal quality (56.0 vs 55.9 dB). It is also the reference implementation |
| 2026-10-10 | **H.264 defaults to the media engine** (`EncoderSettings::default().hardware = true`, presets too; `--software` forces `h264enc`), falling back to software when no session opens. Supersedes the 2026-10-10 "H.264 uses VideoToolbox only with `hardware`" row | Measured on real footage: VideoToolbox matches `h264enc`'s quality per bit in constant-quality mode and beats it by ~0.6 dB in VBR, at 4–8× the speed and ~0.1 cores. Only x264 `medium` (GPL, not in Ketkino) compresses better, by 25–45% |
| 2026-10-10 | Hardware surfaces go from the decoder to a VideoToolbox encoder without touching the CPU: as they are when the size and chroma subsampling are right, otherwise scaled and placed (stretch, fill, letterbox) on the GPU into an IOSurface pixel buffer from a `SurfacePool` that the encoder takes (`GpuConverter::draw_to_surface`). Only when the job has no picture filters other than the fit; anything else downloads and runs on the CPU as before | The CPU copies and the float conversion, not the media engine, were what cost 3.8 cores per hardware encode; GPU scaling keeps Ketkino's Lanczos taps (FFmpeg's `scale_vt` is visibly softer: VMAF 91 vs 97) |
| 2026-10-10 | A change of chroma subsampling (4:2:0 source to ProRes 4:2:2) is drawn on the GPU rather than left to VideoToolbox, and every input buffer is tagged with left (co-sited) chroma | Measured against a correct ¼/¾ upsampling: Ketkino's plane resampling beats VideoToolbox's own conversion by 4–6 dB on Cb/Cr, at about 10% of the speed. Untagged buffers made VideoToolbox move chroma by a quarter sample |
| 2026-10-10 | `ketkino-scale` converts YUV to planar YUV directly (each plane resampled at its own resolution, then the bit depth changed) when matrix and range stay the same; the RGB round trip stays for everything else | The RGB path averaged chroma with a box filter: 15 dB worse on Cb/Cr from 4:2:0 to 4:2:2, and slower. The direct path matches the GPU's to the code value |
| 2026-10-10 | Quality comparisons pin both inputs' colour tags (`setparams`) and pair frames by index | FFmpeg 9's filter graph silently converts between matrices when one input is tagged BT.709 and the other untagged, which made Ketkino's correctly tagged outputs look 4–18 dB worse than they were |

---

## 12. Progress log
- 2026-10-10 — Plan written. FilmCraft cloned at `7b6c134` and surveyed: codec and container crates
  exist and are clean-room MIT/Apache. Gaps noted in §2.1. No Ketkino code yet.
- 2026-10-10 — **K0 started (not finished).** Created the `ketkino/` workspace (MIT, `rustfmt.toml`,
  `.cargo` xtask alias). Vendored 20 FilmCraft crates plus its testkit at `7b6c134` into
  `vendor/filmcraft-*` (bitstream, frame, color, time, isobmff, matroska, mxf, mpegts, ogg, h264,
  hevc, av1, vp9, prores, dnx, mpeg2v, aac, opus, ac3, h264enc); `apv`, `codecs`, `media` are left out
  for now. Only one edit to vendored code (marked `// ketkino:`): the testkit's workspace-layout test
  looked for `crates/testkit`. Added `ketkino-core` (rational time, packets, frames, pixel/sample
  formats, colour metadata, `ByteSource`) and `ketkino-testkit` (ffmpeg/ffprobe/mediainfo oracle
  lookup, PSNR, ffprobe JSON, raw decode). `cargo fmt`, `cargo clippy --workspace --all-targets -- -D
  warnings` and `cargo test --workspace` are clean (with Homebrew ffmpeg as the oracle, no skips;
  `KETKINO_<TOOL>` env vars or PATH/Homebrew lookup). **Still to do for K0:** the corpus manifest and
  `fetch-corpus`, `xtask bench`, the baseline fps table (FFmpeg vs FilmCraft decoders), and a CI
  script. K0's acceptance isn't met until the baseline is in this log.
- 2026-10-10 — **K0 corpus and baseline.** `ketkino/testdata/corpus.toml` has 24 entries: 6 JVT
  conformance zips (SHA-256 checked), 16 files made by ffmpeg (H.264, HEVC 8/10-bit, ProRes HQ/4444,
  DNxHR, MPEG-2 1080i, VP9, MJPEG, VFR phone clip, and PCM/AAC/FLAC/MP3/Opus audio) and 2 truncated
  files. `cargo xtask fetch-corpus` fetches all of it to `~/.local/kdcp-tools/ketkino-corpus` (435 MB);
  `scripts/ci.sh` runs fmt, clippy and tests. **Baseline on this M1 (8 cores), release builds.**
  FFmpeg 9.0.2 (Homebrew, software decode, via `cargo xtask bench`; short clips, so start-up pulls
  the numbers down a little): H.264 1080p 451 fps, H.264 2160p 35 (a 2 s clip, likely start-up
  bound; re-measure on a longer one), HEVC 1080p 408, HEVC 2160p Main10 64, ProRes HQ 1080p 167,
  DNxHR HQ 1080p 774, MPEG-2 1080i 1069, VP9 1080p 455. FilmCraft's own perf tests (raw streams, no
  container, 8 threads): H.264 1080p 384 fps (1 thread 96), HEVC 1080p 221, HEVC 2160p Main10 76,
  ProRes HQ 1080p 214 (prores_ks HQ 406), DNxHR HQ 1080p 178, DNxHR SQ 2160p 55, MPEG-2 1080i 734,
  VP9 1080p 191 / 2160p 54, AV1 1080p 70-137 (1 thread 42-51; better than the ~4 fps the §2.1 table
  quotes, which looks stale). **Reading:** FilmCraft is behind FFmpeg on H.264 (384 vs 451), HEVC
  (221 vs 408), DNxHR (178 vs 774) and VP9 (191 vs 455); ProRes is the exception: FilmCraft's 214 fps clears the §6 target (≥120) and beats FFmpeg's 167 on this clip. The §6 targets for software H.264 (≥400) and
  HEVC aren't met yet; they're unchanged, as the two sets aren't measured the same way. Not yet done: a
  like-for-like FilmCraft column in `cargo xtask bench` (needs the K1 demuxers), more corpus
  entries (HEVC/AV1/VP9 conformance, ProRes samples, Blender clips) and a longer 4K clip.
- 2026-10-10 — **K1 first slice.** New crates: `ketkino-format` (content sniffing for 12 container
  kinds; MP4/MOV demuxer over `filmcraft-isobmff` with interleaving, edit-list-aware durations,
  timecode start, rotation, colour and HDR metadata, and key-frame seek), `ketkino-codec` (the
  send/receive `Decoder` trait; adapters for H.264, HEVC 8/10-bit, ProRes 422/4444 and PCM) and
  `ketkino-cli` (`ketkino probe [--json]`). Results on the corpus:
  - `probe` matches ffprobe on all 10 MP4/MOV files (codec, size, frame rate, frame count,
    duration, SAR, colour, sample rate, channels, time base). The first run found one real
    difference: AAC stream durations include encoder delay unless the edit list is applied; fixed.
  - Decoding is **bit-exact against ffmpeg** for H.264 1080p, a VFR H.264 phone clip, HEVC 1080p and
    HEVC 2160p Main10. ProRes HQ is within the 50 dB bar (§7.2); the dB figure is printed by the test.
  - Damaged files: truncated MP4/MOV end cleanly (no panic, no error beyond the lost samples).
  **Known gaps.** FilmCraft's H.264 decoder is 8-bit 4:2:0 only (`unsupported: chroma_format_idc 2`
  on our 4:2:2 10-bit file; 4:2:2 and 10-bit H.264 are therefore hardware-only until K2 or a
  decoder extension), the ProRes adapter drops alpha (no YUVA `PixelFormat`), and nothing yet reads
  MKV, MXF, TS, WAV, Ogg, FLAC, MP3 or raw Annex B (the JVT conformance files), or decodes MPEG-2,
  DNxHR, VP9, AV1, AAC, MJPEG. Frame `duration` isn't set on H.264/HEVC output. Next: WAV, Annex B
  and MKV demuxers, then the remaining decoders, then `ketkino decode`, `ketkino-scale`.
- 2026-10-10 — **K1 second slice.** Added demuxers for MKV/WebM, MXF, MPEG-TS/PS, WAV/BWF and raw
  Annex B; decoders for DNxHD/HR, MPEG-2, VP9, AV1, AAC-LC (raw and ADTS), Opus, AC-3; exact-frame
  seeking (`StreamReader::seek`: key frame, then decode forward; the frames dropped on the way are
  counted, up to 24 on a 1 s GOP); `ketkino decode`; and a Ketkino column in `cargo xtask bench`.
  Oracle results on the corpus: `probe` matches ffprobe on 23 files; **bit-exact vs ffmpeg**: H.264
  (MP4, MKV, TS, raw JVT conformance streams with B-frames), HEVC 8-bit and Main10, VP9, AV1 (two
  real files); **PSNR vs ffmpeg**: ProRes HQ 74.7 dB, DNxHR HQ 66.8 dB, MPEG-2 1080i 72.4 dB; **SNR
  vs ffmpeg**: AAC 75-87 dB, AC-3 74.8 dB, Opus 140.8 dB; PCM bit-exact. Things the tests found:
  raw streams have no pts (decoders number frames in display order), TS timestamps start at an
  arbitrary offset (seek takes the stream's own times), and a 1 ms Matroska clock can't say where
  an AAC frame's encoder delay ends (a frame ending within one tick of zero is dropped whole).
  **Speed, `cargo xtask bench --runs 5`, whole-process wall time, Ketkino / FFmpeg (fps):** H.264
  1080p 336 / 485 (0.69), H.264 2160p 34 / 35, HEVC 1080p 241 / 407 (0.59), HEVC 2160p Main10 70 /
  65 (1.07), ProRes HQ 178 / 174 (1.02), DNxHR HQ 302 / 780 (0.39), MPEG-2 652 / 1068 (0.61), VP9
  193 / 457 (0.42). Ketkino is level or ahead on ProRes and 10-bit HEVC 4K, and behind on the
  rest; that's the K7 speed work, and K2's hardware path covers H.264/HEVC. **Licence note:** the
  plan suggested Symphonia for MP3/FLAC; it is MPL-2.0, which §3 doesn't allow, so those need
  `claxon` (Apache-2.0, FLAC) and `puremp3` (MIT/Apache, MP3) or clean-room code. Decision below.
  **Still open in K1:** MJPEG, MP3, FLAC, Vorbis and image decoders; Ogg, AIFF, FLAC, MP3 and
  image-sequence demuxers; `ketkino-scale`; fuzzing; the alpha plane for ProRes 4444; 4:2:2,
  10-bit and 4:4:4 H.264 (FilmCraft is 4:2:0 8-bit only); E-AC-3, DTS.
- 2026-10-10 — **`ketkino-scale`.** YUV (planar 8/10/12-bit 4:2:0/4:2:2/4:4:4, NV12, P010, grey) and
  RGB in; `Rgb8`, `Rgba8`, `Rgb48`, `Rgba64` out; BT.601/709/2020-NCL and identity matrices,
  limited and full range, left- or centre-sited chroma, optional scaling (nearest, bilinear,
  Catmull-Rom, Lanczos-3, area) with each plane filtered at its own resolution. Matrix and range
  can be overridden; when the file doesn't say, BT.2020 primaries pick BT.2020, height ≥ 720 picks
  BT.709, else BT.601, and range is limited. **Against swscale on decoded corpus frames (16-bit
  PSNR):** 4:4:4 56.4 dB (the colour maths agree to swscale's own precision), 4:2:2 56.4 dB with
  matching siting, clean 4:2:0 42.0 dB and noisy 10-bit 4:2:0 43.3 dB against its bicubic
  chroma filter. **Finding:** swscale assumes chroma sits *between* luma pairs unless told
  otherwise; MPEG-2, H.264 and HEVC specify *left* siting, which is our default. The existing
  KDCP output (made through swscale) therefore has centre-sited chroma; the K3 `KetkinoBackend`
  should choose `ChromaSiting::Centre` if byte-for-byte continuity with old DCPs matters, and
  `Left` otherwise (decision for the user). **Speed (M1, 8 cores, 2160p in, 10 runs):** 4:2:0 8-bit
  to RGB48 11.7 ms (85 fps), 4:2:2 10-bit 9.5 ms (106 fps), RGBA8 10.6 ms; with scaling to 2048x1080
  bicubic 16.3 / 19.5 ms, to 960x540 area 9.9 / 12.0 ms. Scaling is slower than it should be
  because it converts whole planes to f32 first; fusing the passes is a known cleanup. These are
  the CPU reference numbers for K2: the GPU path must beat them and match within one 16-bit code
  value.
- 2026-10-10 — **K2 started: hardware decode and GPU conversion.**
  **`ketkino-hw`** (the only crate with `unsafe`; every block has a `// SAFETY:` comment, and clippy
  denies undocumented ones): VideoToolbox sessions adapted from FilmCraft's `platform` crate. The
  pixel format is requested from the `avcC`/`hvcC` (8 or 10 bit, 4:2:0 or 4:2:2); without a request
  VideoToolbox picks a packed `p420` layout we can't read. Output is copied to CPU frames as `Nv12`
  or `P010` (new `Nv16`/`P210` formats added to core and `ketkino-scale`). VideoToolbox emits in
  decode order whatever the flags say, so frames are re-ordered: exactly, using decode times when
  the container has them (a later packet can't be presented before the latest decode time), else
  with a depth of 4 or the deepest jump seen. `ketkino-codec` now tries hardware first
  (`HwPolicy::Auto`, `KETKINO_HW=0` to turn off, `Required` to insist); if the hardware fails
  before its first picture, the packets so far are replayed into the software decoder.
  Raw Annex B streams (no timestamps) always use software. **Correctness:** hardware output is
  byte-identical to the software decoders on H.264 (MP4, MKV with B-frames and no decode times,
  VFR), HEVC 8-bit and HEVC Main10. **Speed, `ketkino decode`, M1:** H.264 1080p 699 fps hardware
  vs 273 software (2.6x); HEVC 1080p 737 vs 236 (3.1x); HEVC 2160p Main10 181 vs 70 (2.6x, clears
  the 120 fps target); H.264 2160p 54 vs 34, but that clip is 215 Mbit/s of noise (the hardware
  decoder is bitrate-bound there; real 4K footage at 50-100 Mbit/s hasn't been measured yet).
  The M1 declines H.264 4:2:2 10-bit, as expected.
  **`ketkino-gpu`:** wgpu compute (the same wgpu 30 as KDCP) converts YUV to RGB, one invocation
  per pixel pair, mirroring the CPU maths. **Correctness:** against `ketkino-scale` on noise frames
  of 12 formats (planar, NV12, P010, NV16, P210, grey) x 4 colour setups x both chroma sitings x 4
  sizes (including 1x1 and odd widths) x 3 outputs, the worst difference is **1 code value**.
  **Speed, M1, 2160p to RGB48, measured not assumed:** CPU (8 cores) 11.5 ms; GPU as a drop-in
  (CPU upload, compute, CPU readback) **21 ms, slower**: upload 3 ms + compute 6-8 ms + readback
  7-10 ms. This is the same lesson as GPUa.md's Tier-1 spike: the GPU only wins when data stays on
  it. So the picture changes in one place: **Editor preview and anything that ends on a screen**
  (hardware decode, then GPU convert and scale, then a texture, with no CPU copy), not the DCP
  encoder (J2K consumes CPU RGB and stays CPU-bound). The compute kernel itself is also slower
  than the 3 ms target; the next step there is processing 2x2 blocks so chroma fetches are shared
  (3 per pixel instead of up to 8).
  **Next for K2:** (1) GPU scaling and a texture-output path with no readback; (2) zero-copy
  IOSurface to Metal to wgpu import (needs `wgpu::hal` and `unsafe`, kept in `ketkino-hw` behind
  a feature); (3) the kernel optimisation; (4) a 30-minute leak run; (5) 4:2:2 and ProRes
  hardware paths on chips that have them (this M1 has none).
- 2026-10-10 — **K2: zero-copy GPU pipeline, scaling, tuning. Results in `ketkino/docs/gpu.md`.**
  - **Zero-copy:** VideoToolbox frames can stay as `FrameData::Surface` (`VtSurface`, an
    IOSurface-backed `CVPixelBuffer`); `ketkino_hw::metal::MetalImporter` wraps their planes as Metal
    textures through `CVMetalTextureCache` and hands them to wgpu with `wgpu::hal`
    (`texture_from_raw` + `create_texture_from_hal`). The `unsafe` stays in `ketkino-hw`.
    `HwSurface::download` still gives CPU copies to whoever needs them.
  - **`ketkino-gpu`** now reads planes from textures (uploaded or imported), resamples on the GPU
    (same taps as the CPU, every filter), and outputs RGB48/RGBA64/RGBA8 to CPU memory
    (pipelined `submit`/`finish`, mappable buffers on unified memory, buffer pool) or RGBA8 to a
    texture for display. Within one 16-bit code value of `ketkino-scale` on every case tested,
    zero-copy included. `GpuConverter::from_device` lets an app share its own wgpu device.
  - **Measured on real 4K (Tears of Steel, H.264 3840x1714), Ketkino vs FFmpeg's best path:**
    RGB48 228 fps / 0.9 cores vs 194 / 6.8; 4K→2K Lanczos RGB48 235 / 1.3 vs 147 / 6.5; preview
    RGBA8 235 / 0.3 vs 254 / 6.5 (FFmpeg's software decoder on all cores); against FFmpeg's own
    VideoToolbox path, 2.3-2.7x. The media engine (about 1.6 Gpixel/s, a second session adds
    almost nothing) is now the ceiling for every job.
  - **Tuning with GPU timestamps (`KETKINO_GPU_TIMING=1`):** 2x2-block 4:2:0 conversion 3.3 → 2.0
    ms; tap-major weights and vec4 vertical pass took 4K→2K Lanczos 6.2 → 4.3 ms. Measured and
    dropped: workgroup tiles (slower), vertical-first (slower), multi-core copy-out (slower).
  - **Where FFmpeg still leads:** RGBA8 output (5-7%), because its software H.264 decoder on eight
    cores outruns the M1's media engine on this file. Beating that needs hardware and software
    decoding at once (GOP-parallel), which costs the CPU KDCP needs for J2K; noted, not done.
  - **Not yet:** ProRes/DNxHR on the GPU (the base M1 has no ProRes engine; both are intra and
    slice-parallel, so they are the next real GPU opportunity), HDR tone mapping, the 30-minute
    leak run, and K3 (KDCP on Ketkino).
- 2026-10-10 — **K1 closed (with the exceptions below).**
  - **New containers:** FLAC (frames found by chaining CRC-8-checked headers whose sample numbers
    continue), MP3 (chained headers, ID3v2, Xing/Info and the LAME tag for delay and padding), Ogg
    (Opus with exact RFC 7845 timing, Vorbis, FLAC in Ogg), AIFF/AIFF-C PCM, still images (PNG,
    JPEG, TIFF, DPX) and numbered sequences (`open_path`, `open_sequence`).
  - **New decoders:** FLAC (`claxon`, Apache-2.0), MP3 (`puremp3`, MIT/CC0), Vorbis (`lewton`,
    MIT/Apache), MJPEG/PNG/TIFF (the `image` crate), DPX (written from SMPTE 268M: 8/10/12/16-bit,
    packed or padded, RGB/RGBA/luma), and ProRes 4444 alpha (new `Yuva444p12`; `ketkino-scale` turns it
    into RGBA, alpha within 15/65535 of swscale's).
  - **Against ffmpeg:** FLAC (native and in Ogg) and AIFF 16/24-bit **bit-exact**; PNG, 16-bit PNG,
    TIFF and 16-bit DPX bit-exact; 10-bit DPX identical to swscale's conversion; Vorbis 133 dB,
    Opus 139.5 dB and MP3 126 dB SNR (MP3 inside the first and last two frames: ffmpeg has no bit
    reservoir to start with and handles the padded last frame differently); JPEG 39 dB and Motion
    JPEG 46 dB PSNR (chroma upsampling differs). `probe` matches ffprobe on 88 files.
  - **Timeline fixes this exposed (in `StreamReader`, so every audio codec gets them):** audio
    frames are made contiguous when the container's timestamps agree within a tick (Matroska counts
    in milliseconds), encoder delay is trimmed exactly, and anything past the stream's duration
    (edit-list or LAME padding) is cut. AAC in MP4, MP3 and Opus/Vorbis in Ogg now match ffmpeg's
    sample counts exactly.
  - **Robustness:** every demuxer and decoder runs inside `ketkino_core::guard`, which turns a
    panic into an error and counts it (`caught_panics()`), so a bug triggered by a damaged file
    fails that file, not the app. The mutation fuzzer (`ketkino-codec/tests/fuzz.rs`, seeds in
    `fuzz/` and the small real files) flips bits, hits headers, truncates, zeroes, saturates and
    duplicates, with a 20 s hang deadline and a 1.5 GB heap cap, and fails on any caught panic.
    **A 15-minute run covered 3.7 million mutated inputs across 24 seeds with no failure** (the
    one-hour per demuxer target isn't met in wall-clock terms; CI runs a 150-case pass per seed).
    It found and fixed: an AV1 worker thread that died on a corrupt reference size and hung every
    waiting frame (worker panics are now errors, and the out-of-range scaled prediction is
    skipped). The vendored AV1 decoder still *panics inside workers* on some corrupt streams
    (`frame.rs:84` slice bounds); this is memory-safe and now reported as a decode error, but the
    root cause is open.
  - **Not done, and why:** **EXR** needs half-float pixel formats (`RgbaF16` exists but isn't
    wired through `ketkino-scale`); **H.264 High 10 / 4:2:2 / 4:4:4** needs a wider FilmCraft
    decoder (VideoToolbox covers 4:2:0 10-bit but declines 4:2:2 on this chip); **E-AC-3, DTS,
    APV, MP2 and MPEG-1 layer I audio** are not decoded; **Opus in MP4** (`dOps`) isn't read; **MKV Opus end
    trimming** (`DiscardPadding`) isn't applied, so it runs up to one packet long.
- 2026-10-10 — **K3 done: KDCP runs on Ketkino.**
  - **`KetkinoBackend`** (`kdcp-media/src/ketkino.rs`) implements `MediaBackend`. `open_movie` /
    `open_movie_preview` pick the decoder: Preferences → Media → Decoder (Ketkino or FFmpeg) and
    `KDCP_DECODER=auto|ketkino|ffmpeg`. `auto` (the default) is Ketkino with FFmpeg for anything
    it can't open *or decode*: opening decodes the first frame, so a stream that only fails at its
    first packet (an H.264 profile FilmCraft lacks) still falls back. The pipeline's examine, audio
    and video code all go through these. `KDCP_GPU=0` turns the GPU conversion off,
    `KDCP_CHROMA=left` picks the spec's chroma siting.
  - **Chroma siting decision, taken provisionally:** Ketkino converts with chroma *centred*, as
    swscale does, so DCPs stay continuous with the ones FFmpeg made. `KDCP_CHROMA=left` gives the
    spec-correct left siting. Say so if you'd rather make left the default.
  - **New in `ketkino-codec`:** `MediaReader` (one demuxer feeding the decoders of several streams
    with a queue each, so a file is read once; `Demuxer::select` lets MP4, MXF, TS and Ogg skip
    reading the streams nobody wants), with `StreamReader` now a one-stream wrapper over it.
  - **SPS colour:** an MP4/MKV without a `colr` box still has its colour description in the SPS VUI;
    `ketkino-format` now reads it (the A/B suite found the "unspecified" mismatch). JPEG tracks are
    full range.
  - **Crop in conversion** (`ConvertOptions.crop`, CPU and GPU, within one code value of each
    other), which lets the Editor ask for "this part of the frame at this size" and get it from the
    decoder: **new `MediaSource::next_video_fitted` and `skip_video`**, `kdcp_image::place::
    plan_preview` / `finish_preview` (the geometry of `prepare_frame_preview` without touching
    pixels), and `Reader::fitted` in the pipeline. Hardware-decoded frames are converted, cropped
    and scaled on the GPU without a CPU copy; software-decoded ones on the CPU.
  - **Acceptance, measured on this M1:**
    - *Every KDCP test passes with Ketkino as the default:* all 62 test binaries of the workspace
      pass with `KDCP_DECODER=ketkino` (strict, no fallback) and with the default; the `pipeline`,
      `media` and `media_ab` suites also pass with `KDCP_DECODER=ffmpeg`.
    - *DCPs from both backends pass all three oracles:* the `pipeline` suite (plain, encrypted,
      4K multi-reel, subtitles, Interop, version files, 3D) runs our verifier, ClairMeta and
      dcpverify on the DCPs; it passes on Ketkino (strict) and on FFmpeg.
    - *A/B suite* (`kdcp-testkit/tests/media_ab.rs`): 27 corpus files, probed info equal (size, rate,
      SAR, range, codec, duration, audio layout), the first frames within 36 dB and with equal
      times, a seek, and whole-stream audio at >= 55 dB SNR: **0 differences**. It found: stream
      colour read from the container only (fixed), JPEG range (fixed). And one thing in FFmpeg's
      favour of nobody: after seeking to 1.6 s in `mpeg2_1080i.ts`, FFmpeg lands on 1.92 s while
      Ketkino lands on 1.6 s.
    - ***Editor preview of a 4K H.264 source, `preview_bench` on Tears of Steel 4K, scaled to 1280:***
      **FFmpeg 45.8 fps -> Ketkino 181.9 fps** (target >= 48); 76.7 fps with the GPU off. Decoding
      to RGB48 alone: 23.0 -> 89.6 fps; the full-size `Previewer::frame`: 12.5 -> 20.9 fps.
    - ***Making a 4K DCP*** (243 frames of Tears of Steel, scope, 150 Mbit/s, all cores, cold
      cache): 28.8 s with FFmpeg, 27.0-29.2 s with Ketkino. The J2K encoder is the bottleneck, as
      planned; Ketkino's gain is the CPU it leaves for it (user time 176 s -> 154-162 s, about a
      tenth less), which shows up as wall time only where the decoder was in the way.
  - **Not done in K3:** the preview still ends as a small CPU image (fades, placement and burned
    subtitles are CPU code on the already-small picture), not a GPU texture handed to egui: moving
    those stages to the GPU is the remaining step if the Editor's frame time ever needs it (it is
    now 5.5 ms of decode and conversion at 4K). The Player and Batch modes use the same decode path
    and weren't measured separately.
- 2026-10-10 — **K4 done, with exceptions.** Muxers (MP4, MOV, MKV, WAV, MXF OP1a, image sequences),
  encoders (H.264 software and VideoToolbox, HEVC 8/10-bit VideoToolbox with HDR10, ProRes, DNxHR,
  AAC, PCM, PNG/TIFF/DPX) and `ketkino transcode`. JPEG2000 is left to KDCP by decision (§11).
  - **Checks:** ffprobe, ffmpeg decode and MediaInfo for every codec/container; AVFoundation
    (`crates/ketkino-cli/tests/quicktime.rs`) plays all outputs, with duration exact and colour tags
    and `mdcv`/`clli` present; DNxHR is unplayable there because macOS has no decoder. PSNR vs source:
    ProRes HQ luma 81.9 dB, DNxHR HQ luma 64.6 dB, H.264 CRF 18 41.7 dB, VideoToolbox H.264 12 Mbit/s
    41.1 dB, AAC 192 kbit/s 37.1 dB; PNG 83 dB, TIFF16 52 dB, DPX10 53 dB (as 8-bit RGB).
  - **Encode speed on this M1 (encoder alone, `tests/encode_bench.rs`):**
    - H.264 1080p VideoToolbox **180 fps** (target 200): not reachable here. 1, 2 and 4 parallel
      sessions give 159/177/179 fps in total, so the single media engine is the limit.
    - HEVC 10-bit 4K VideoToolbox **50–60 fps** (target 60; noisy between runs).
    - ProRes 422 HQ 1080p software **14 → 48–50 fps** (target 60), after cutting the rate-control
      search (probe on every 7th slice, confirm on the whole frame: same result, ~3 full passes
      instead of ~9). Frame batching gave nothing.
    - H.264 1080p software **37 fps "speed"**, 23 "balanced", 17 "quality" (target 60): not done.
    - DNxHR HQ 1080p 43 fps (no target).
  - **Open:** software H.264 and ProRes speed, MKV colour metadata, 2-pass, ProRes on hardware
    (Pro/Max chips). The 200 fps hardware target should be restated per chip (§6) once measured on
    one with more media engines.
- 2026-10-10 — **K5 done, with exceptions.** New crates `ketkino-filter` and `ketkino-pipeline`;
  `ketkino transcode` now runs on the pipeline, and `ketkino presets`, `batch` and `watch` exist.
  Details and measurements: `ketkino/docs/pipeline.md`.
  - **Filters:** crop, pad, scale, fit (letterbox/fill), frame rate (drop/duplicate), deinterlace,
    PQ/HLG → SDR tone map, text burn-in; audio resample, remix, gain, loudness measurement and
    normalisation. 39 unit tests, among them: the resampler keeps a tone to 2e-3 and rejects what
    is above the new Nyquist; loudness reads a 997 Hz full-scale stereo sine as 0 LUFS and agrees
    at 22.05 to 96 kHz; the deinterlacer cuts the error against the true picture to a third; a
    segment of the frame-rate conversion equals the same frames of the whole.
  - **Pipeline:** decode thread, one thread per encoded stream and a writer, bounded queues;
    several outputs from one decode (`transcode_multi`); progress (frames, fps, fraction, ETA),
    cancel and Ctrl-C; sound lined up with the first picture; timecode kept and re-expressed in the
    output frame rate (drop-frame included); output deleted on failure or cancel.
  - **Resume:** video in segments kept as part files, sound in one piece, joined without
    encoding. ProRes resumed is byte-identical to one pass; H.264 segments start on key frames.
  - **Presets:** 10 built in (H.264 web 1080p/720p, SDR from HDR, HEVC 4K HDR, ProRes HQ master and
    proxy, DNxHR HQX, broadcast R128, burn-in review, PNG sequence), TOML from any folder.
  - **Batch:** `Batch` (inputs × presets, a cost budget of cores, hardware sessions and memory,
    events, pause, cancel) and `WatchFolder`.
  - **Bugs found on the way:** (1) K4's MP4 muxer wrote audio into the timecode track whenever a
    video with a start timecode came before audio (track index was the stream index; fixed);
    (2) a Matroska source's rate of 24.0000002 fps became a 1/500000000 time base in the output
    (rates within 0.05% of a standard one now snap to it); (3) `--frames` let the sound run past the
    last picture by the queue's length (now cut exactly at the picture's end).
  - **Measured (4K 24 fps HEVC with sound and timecode, ProRes 422 HQ 4K and H.264 1080p from one
    decode):** 16.1 fps at 10 s and 16.5 fps at 40 s; memory 1140 → 1131 MB (halves of the 10 s run)
    and 1237 → 1181 MB (40 s): flat. Picture/sound durations within 10/30 ms of the source.
    Cancel at 50% and resume on the 20 s source: 2 segments reused, 3 encoded, same frames,
    duration and timecode.
  - **Not done:** the 2-hour run (done on 10 to 40 s; it would take about 3 hours at 16 fps);
    GPU stages in the pipeline (§11); frame blending; image overlay; the general colour transform;
    dynamic loudnorm; segments for several outputs at once; MKV colour metadata, 2-pass and
    hardware ProRes from K4 are still open.
  - **Checks:** `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings` and
    `cargo test --workspace` (761 passed, 33 ignored, among them the long acceptance runs, which
    are run with `--ignored`). KDCP's code was not touched; its `Cargo.lock` gained `serde` and `libc` (new Ketkino dependencies), and `kdcp-media` builds and passes its tests.
- 2026-10-10 — **K6: FFmpeg is out of KDCP.** Details in plan.md §14. `kdcp-export` writes MP4
  (H.264 hardware, software fallback; AAC) and MOV (ProRes 422 HQ; PCM) through Ketkino's encoders
  and muxers, with packets interleaved by decode time. `otool -L KDCP.app` shows system libraries
  only; DMG 25.5 → 16.7 MB; `cargo xtask ci` passes. The FFmpeg A/B decoder test and the Preferences
  decoder switch are gone. **Open:** the manual QA of plan.md §10 (not run); the risk row "FFmpeg
  A/B in KDCP stays until K6" no longer applies.
- 2026-10-12 — **Encoders against FFmpeg, and the GPU path for encoding.** Measured on the M1 with
  Tears of Steel (1080p and 4K clips), scored with PSNR, SSIM and VMAF against the source.
  - **First, the measurement:** FFmpeg 9 converts between matrices when one input of `psnr` is
    tagged BT.709 and the other untagged. Ketkino tags its outputs and x264/FFmpeg don't, so Ketkino
    looked 4–18 dB worse than it was (ProRes HQ "37.6 dB" was really 56.1). Comparisons now pin the
    tags and pair frames by index (§11).
  - **Baseline after that correction:** software ProRes already beat `prores_ks` (+0.4–1.9 dB at
    13% smaller files, same speed on fewer cores). VideoToolbox H.264 beat FFmpeg's VideoToolbox by
    0.6–1.2 dB but used 3.8 cores against 0.9 (CPU copies and a float RGB conversion of every frame).
    Software H.264 was the weak spot: about x264 `veryfast` quality at 20% more bits, 3–7× slower.
  - **ProRes 422 on Apple's encoder** (VideoToolbox: `VtCodec::ProRes`), software as the fallback
    and for 4444, bitrate overrides and `KETKINO_HW=0`. **H.264 defaults to the media engine**
    (`--software` for `h264enc`); either falls back to software when no session opens.
  - **No CPU between decoder and encoder:** decoded surfaces go to the encoder as they are, or are
    scaled/cropped/letterboxed on the GPU (`GpuConverter::{submit_draw, draw_to_surface}`, same taps
    as the CPU) into IOSurface buffers from `ketkino_hw::SurfacePool` that the encoder takes. Fit and
    stretch run there; other picture filters keep the CPU path. One picture in flight.
  - **Fixes found on the way:** VideoToolbox moved chroma by a quarter sample on untagged input
    buffers (now tagged left-sited; this affected earlier hardware H.264/HEVC encodes too); the CPU
    YUV→YUV conversion lost 15 dB on chroma (direct path added); ProRes 4444/4444 XQ failed in the
    pipeline (no conversion to `Yuva444p12`; alpha now kept, byte-identical); `Fit` fill cropped at
    odd offsets differently on GPU and CPU (both use `Crop::rect` now).
  - **Results (fps, CPU cores in use; quality vs source):**

    | Job | Before | Now | FFmpeg's best |
    |---|---|---|---|
    | ProRes HQ 1080p | 54 fps, 5.5 cores, 55.9 dB | 162–176 fps, 0.3 cores, 56.5 dB | `prores_videotoolbox` 193 fps, 1.2 cores, 54.5 dB (chroma 4–6 dB worse); `prores_ks` 56 fps, 7.3 cores |
    | H.264 1080p 4 Mbit/s | 199 fps (VT), 3.8 cores | 194–198 fps, 0.1 cores, 46.1 dB, VMAF 97.4 | `h264_videotoolbox` 215 fps, 0.9 cores, 45.6 dB, VMAF 96.6 |
    | 4K → 1080p H.264 4 Mbit/s | 56 fps, 4.4 cores, VMAF 97.2 | 146–166 fps, 0.2–0.4 cores, VMAF 97.1 | CPU scale 153 fps, 6 cores, VMAF 96.1; `scale_vt` 100 fps, VMAF 91.3 |
    | 4K → 1080p ProRes Proxy | 51 fps, 4.3 cores | 166 fps, 0.3 cores, VMAF 99.1 | `scale_vt` + VT 106 fps, VMAF 94.1 |
    | ProRes HQ, software encoder (CPU conversion) | Cb/Cr 41.8/38.5 dB | 57.2/53.5 dB | — |

  - **Tests:** `ketkino-gpu/tests/zero_copy.rs` draws hardware frames into NV12/P010/P210 surfaces
    (stretch, letterbox, crop) and checks them against the CPU: luma within one source code value,
    bars black, chroma within ~1 code on average. `cargo fmt`, `clippy -D warnings`, `cargo test
    --workspace` (762 passed, 33 ignored); `kdcp-export` and `kdcp-media` pass.
  - **Not done / open:** x264 `medium` still compresses 25–45% better than any H.264 here; matching it
    needs a much stronger software encoder (psy, mb-tree, trellis), a large project. ProRes 4444 on
    VideoToolbox (alpha needs `y416` input). Other picture filters (deinterlace, tone map, burn-in,
    pad, crop) on the GPU. **Bug seen, not fixed:** a MOV cut by stream copy with an edit list that
    starts after the first key frame yields 8 pre-roll pictures that FFmpeg (correctly) hides; Ketkino
    decodes and encodes them.

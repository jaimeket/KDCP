# KDCP features

[← KDCP](../../README.md)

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

## Picture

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

![The same 2.40:1 clip fitted into a Flat container: letterboxed, "Fills 100.0% of the container width, 77.0% of its height"](screenshots/fit.png)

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
  (see [Benchmarks](benchmarks.md)).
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

## Sound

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

![An AC-3 5.1 file: codec, layout and the dialnorm note, mapped automatically to L R C LFE Ls Rs](screenshots/audio.png)

## Subtitles

- **Inputs:** SRT, ASS/SSA and DCP subtitle XML (SMPTE and Interop).
- **As a DCP subtitle track:** SMPTE ST 428-7 timed-text MXF (encrypted along with the DCP when
  asked), or Interop `DCSubtitle` XML plus the font, split per reel.
- **Burned into the picture**, with the bundled Liberation Sans.
- **Placement and style:** X/Y offset and scale, line spacing, fade in and fade out (written as
  `FadeUpTime`/`FadeDownTime`, and applied when burning in).
- **Converter:** `kdcp subs in.srt -o out.xml|out.mxf` with the standard, frame rate, language,
  size, fades and offset.
- **Player:** subtitles from the DCP, and external subtitle files added for a check.

![Spanish SRT subtitles burned in, previewed in the Editor](screenshots/subtitles.png)

## DCP output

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

![DCP settings: the ISDCF name built live, SMPTE/Interop, 3D, VF, encryption and reels](screenshots/dcp.png)

## IMF output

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

## Encryption and KDMs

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

![KDM mode: what to unlock, validity, formulation, output naming and the cinemas database](screenshots/kdm.png)

## Player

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

![The Player playing a DCP made by KDCP, with its Spanish subtitle track and sound meters](screenshots/player.png)

## Batch

- One queue for every job in the app, whichever mode started it.
- Reorder, pause, resume and cancel. Jobs can be added as project folders or dropped in.
- **Survives a quit or crash:** unfinished jobs come back as "paused (interrupted)", and the
  frame cache makes resuming cheap.
- Apply a template to many projects, or turn many files into one DCP each (ads, trailers).
- Verify after making, with a notification when done. `kdcp batch run` does the same headless.

![Batch mode with a DCP being made](screenshots/batch.png)

## Verification and QC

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

## Working with existing DCPs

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

## Export

- `kdcp export`, and Export in the app: a DCP → **MP4 (H.264 + AAC)** or **ProRes MOV**, for
  screeners.
- Options: half resolution, burned-in subtitles, choice of composition, and encrypted DCPs with
  a KDM.
- H.264 and AAC are encoded by Apple's VideoToolbox and AudioToolbox.

## Command line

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

## The app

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

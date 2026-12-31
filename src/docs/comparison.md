# KDCP, easyDCP and DCP-o-matic compared

[← KDCP](../../README.md)

Compared with **easyDCP Creator+ 4.3.5** (Fraunhofer IIS; inspected and benchmarked here) and
**DCP-o-matic 2.16** (its speed and platforms: 2.18.53). "Separate" means the feature exists as
another product or app from the same maker. The other tools' columns come from their manuals, from running them here, and from
the inspection logged in [plan.md](../../plan/plan.md). "Not checked" means we haven't confirmed it either way.

| Feature | KDCP 1.1 | easyDCP Creator+ | DCP-o-matic 2 |
|---|---|---|---|
| **Licence / price** | MIT, free | Commercial (demo watermarks output) | GPL, free |
| **Platforms** | macOS, Apple Silicon native | macOS (Apple Silicon and Intel), Windows | macOS (Apple Silicon and Intel), Windows, Linux |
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
| **Speed, 60 s of 2K real footage** | **29 s** (Standard); 41 s (Maximum, 150 Mbit/s) | 59 s | 100 s (150 Mbit/s) |

## Where KDCP is ahead

- KDMs, DKDMs, Player, Batch and QC are all in one app.
- Speed: more than twice as fast as both on the [same clips](benchmarks.md), at close to the same size.
- Sound formats are decoded natively, with exact sync.
- The fitting tools.
- Free and open source (DCP-o-matic is too).

## Where it is behind

- Other platforms.
- Network rendering, and entropy coding on the GPU.
- CCAP tracks.
- HDR in IMF.
- Sign language video needs a VP9 file made elsewhere.

<p align="center">
  <img src="src/assets/brand/logo.svg" alt="KDCP" width="320">
</p>

# KDCP

KDCP makes, plays, checks and edits **Digital Cinema Packages (DCPs)** on Apple Silicon Macs.
It is free, open source (MIT) and written in Rust.

One app has four modes, and the same program is a full command-line tool:
- **Editor:** turn video, sound and subtitles into a DCP, or edit an existing DCP.
- **Player:** play and check DCPs, including encrypted ones.
- **Batch:** queue many projects.
- **KDM:** make the keys that let cinemas play encrypted DCPs.

![The Editor: a Tears of Steel clip fitted into a 2K Scope DCP, with the fit readouts, the timeline and live hints](src/docs/screenshots/editor.png)

**[Download KDCP 1.1.0](https://github.com/jaimeket/KDCP/releases/latest)** ·
[Features](src/docs/features.md) ·
[Benchmarks](src/docs/benchmarks.md) ·
[Comparison](src/docs/comparison.md) ·
[Changelog](CHANGELOG.md) ·
[Development](src/docs/development.md)

## Install

You need a Mac with **Apple Silicon** (M1 or later) and **macOS 13** or later. KDCP is developed
and measured on 16 GB of RAM. While it makes a DCP, it needs free disk space of about 1.5× the
DCP's size.

1. Download the `.dmg` from the [latest release](https://github.com/jaimeket/KDCP/releases/latest),
   open it and drag KDCP to Applications.
2. KDCP is not notarized by Apple, so macOS blocks it the first time. Try to open it once, then go
   to **System Settings › Privacy & Security** and click **Open Anyway**.

To build it yourself, see [Development](src/docs/development.md).

## What it does

- **Reads common formats:** ProRes, H.264, HEVC, DNxHD/HR, AV1 and more, image sequences, and sound
  from PCM and MP3 to AAC, AC-3 and E-AC-3. Nothing else needs to be installed.
- **Fits the picture precisely:** scale in percentages with the aspect ratio locked, and see how much
  is filled and cropped as you change it.
- **Makes complete DCPs:** SMPTE and Interop, 2K and 4K, 3D, subtitles, encryption, reels and version
  files, with the ISDCF name built for you.
- **Edits a DCP without its source:** trim, change reels, encrypt or decrypt, re-encode, or replace
  subtitles. The original is never changed.
- **Makes KDMs and DKDMs,** with a database of cinemas and screens.
- **Checks the result:** a built-in verifier, and a QC report on bit rate, loudness, silence and phase.
- **Exports:** MP4 and ProRes screeners, and IMF packages (Application 2E, SDR).

The [feature guide](src/docs/features.md) covers each of these in detail, with screenshots.

## Benchmarks

KDCP 1.1.0 was faster than easyDCP Creator+ and DCP-o-matic on the same clips. Each pair
compares settings that give files of similar size.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="src/docs/charts/speed-dark.svg">
  <img src="src/docs/charts/speed-light.svg" width="760" alt="Time to make the DCP. 2K: KDCP Standard 29 s, easyDCP 59 s; KDCP Maximum 41 s, DCP-o-matic 100 s. 4K: KDCP Standard 53 s, easyDCP 124 s; KDCP Maximum 58 s, DCP-o-matic 228 s.">
</picture>

<details>
<summary>The same numbers as a table</summary>

| | KDCP | Other app | KDCP is |
|---|---|---|---|
| **easyDCP Creator+ 4.3.5**, 60 s at 2K | **29 s** | 59 s | **2.1× faster** |
| **easyDCP Creator+ 4.3.5**, 30 s at 4K | **53 s** | 124 s | **2.3× faster** |
| **DCP-o-matic 2.18.53**, 60 s at 2K | **41 s** | 100 s | **2.5× faster** |
| **DCP-o-matic 2.18.53**, 30 s at 4K | **58 s** | 228 s | **3.9× faster** |

</details>

Measured on 31 December 2026 on an M1 Mac mini (8 cores, 16 GB), with ProRes clips from *Tears of
Steel*. All three apps ran natively on Apple Silicon. KDCP used its Standard quality against easyDCP,
and Maximum against DCP-o-matic. Picture quality was not compared, and both clips come from one film.

[Full results and method](src/docs/benchmarks.md) · [Feature-by-feature comparison](src/docs/comparison.md)

## Command line

Everything the app does can be scripted. The program is inside the app:

```bash
alias kdcp=/Applications/KDCP.app/Contents/MacOS/kdcp

# Make a DCP
kdcp new film --name "My Film"
kdcp add film trailer.mov
kdcp set film dcp.content_kind=trailer dcp.container=scope
kdcp make film -o out

# Check it, cut the first second, and export a screener
kdcp verify out
kdcp qc out --html report.html
kdcp edit out -o edited --trim-start 1s
kdcp export out -o screener.mp4
```

Run `kdcp help` for every command, or see the
[command reference](src/docs/features.md#command-line).

## How far to trust it

- **Tested with other tools:** the test suite checks DCPs made by KDCP with ClairMeta, libdcp's
  `dcpverify` and asdcplib, as well as KDCP's own verifier.
- **Still to be checked by hand:** edited DCPs played from start to finish in KDCP's and DCP-o-matic's
  players, and listening tests of 5.1 and 7.1 DCPs made from AC-3, E-AC-3 and AAC 7.1.
- **Immersive audio (IAB)** has only been tested with synthetic tracks. Try the DCP on a real processor
  before relying on it.

**Not supported yet:** Intel Macs, Windows, Linux, closed captions (CCAP), HDR in IMF, and rendering
across several computers. The [roadmap](src/docs/development.md#roadmap) lists what is planned.

## Licence

MIT. See [LICENSE](src/LICENSE) and [ATTRIBUTION.md](src/ATTRIBUTION.md). Screenshots show *Tears of
Steel* (© Blender Foundation, mango.blender.org, CC BY 3.0).

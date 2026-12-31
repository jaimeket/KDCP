# KDCP benchmarks

[← KDCP](../../README.md)

Apple **M1 Mac mini (8 cores, 16 GB)**, macOS 15. Footage: *Tears of Steel* (Blender
Foundation, CC BY 3.0).

## Against easyDCP and DCP-o-matic

KDCP 1.1.0, easyDCP Creator+ 4.3.5 and DCP-o-matic 2.18.53, on 31 December 2026. All three ran on the
same clips, one at a time, with no swapping, each as a native Apple Silicon app. Times run from source
file to finished DCP on the internal SSD, with every frame encoded.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="charts/speed-dark.svg">
  <img src="charts/speed-light.svg" width="760" alt="Time to make the DCP. 2K: KDCP Standard 29 s, easyDCP 59 s; KDCP Maximum 41 s, DCP-o-matic 100 s. 4K: KDCP Standard 53 s, easyDCP 124 s; KDCP Maximum 58 s, DCP-o-matic 228 s.">
</picture>

**2K:** 60 s (1440 frames) of Tears of Steel, ProRes 422 HQ 1920×800, into 2K Scope.

| | Time | fps | Picture |
|---|---|---|---|
| **KDCP Standard** (the default; 3 runs) | **28.6–28.8 s** | **50.2** | 437 MB |
| easyDCP (250 setting; 2 runs) | 58.8–59.8 s | 24.3 | 412 MB |
| **KDCP Maximum, 150 Mbit/s** (2 runs) | **40.8–41.2 s** | **35.1** | 1120 MB |
| DCP-o-matic, 150 Mbit/s (2 runs) | 100.4–100.5 s | 14.3 | 1124 MB |

**4K:** 30 s (720 frames) of Tears of Steel 4K, ProRes 422 HQ 3840×1714, into 4K Flat (3996×2160).

| | Time | fps | Picture |
|---|---|---|---|
| **KDCP Standard** (2 runs) | **52.6–53.2 s** | **13.6** | 743 MB |
| easyDCP (250 setting; 2 runs) | 123.7–124.3 s | 5.8 | 739 MB |
| **KDCP Maximum, 250 Mbit/s** (2 runs) | **57.6–58.1 s** | **12.4** | 905 MB |
| DCP-o-matic, 250 Mbit/s (2 runs) | 225.6–230.8 s | 3.2 | 912 MB |

- **KDCP is 2.1× (2K) and 2.3× (4K) faster than easyDCP.** The fair match is Standard: easyDCP's
  "250 Mbit/s" is a ceiling, and it encodes to a quality level. KDCP's picture is 6% larger at 2K
  and 1% larger at 4K.
- **KDCP is 2.5× (2K) and 3.9× (4K) faster than DCP-o-matic.** The fair match is Maximum:
  DCP-o-matic fills the bandwidth. These two took turns in the same session.

### Limits

- Older DCP-o-matic versions are slower on Apple Silicon: 2.16.8, an Intel build under Rosetta, took
  195.8 s at 2K and 366.5 s at 4K.
- easyDCP ran as the demo, on the CPU (8 cores), with forced re-encoding.
- Picture quality was not compared: the tools handle colour differently, and the easyDCP demo
  puts a watermark on the picture (a colour-managed comparison is planned).
- Both clips come from one film.
- KDCP ran with `--no-verify`; verifying a 60 s 2K DCP took 0.4 s in October.

### Compared with KDCP 1.0

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="charts/progress-dark.svg">
  <img src="charts/progress-light.svg" width="760" alt="KDCP Standard. 2K: 29 s with 1.1, 50 s with 1.0. 4K: 53 s with 1.1, 94 s with 1.0.">
</picture>

On the same clips in October 2026, Standard took 50.0 s at 2K and 94.2 s at 4K.
A faster encoder and picture preparation on the GPU made the difference; easyDCP's times (60 s and 123 s) have
hardly changed. The older runs, including High and the bit-rate sweep, are in the progress log in
[plan.md](../../plan/plan.md) §14.

## Encoder alone

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="charts/encoder-dark.svg">
  <img src="charts/encoder-light.svg" width="760" alt="Frames per second. 2K: KDCP 38.0, OpenJPEG 17.9. 4K: KDCP 14.1, OpenJPEG 5.4.">
</picture>

JPEG2000 encoding only (`bench_encoders`, 48 frames from three points of the film, 3 runs,
OpenJPEG in the same session):

| Encoder | 2K Scope, 150 Mbit/s | 4K Scope, 250 Mbit/s | PSNR |
|---|---|---|---|
| KDCP native | **38.0 fps** | **14.1 fps** | −0.07 / −0.08 dB vs OpenJPEG |
| OpenJPEG 2.5 | 17.9 fps | 5.4 fps | reference |
| Speed-up | **2.12×** | **2.6×** | |

## Picture preparation: CPU or GPU

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="charts/gpu-dark.svg">
  <img src="charts/gpu-light.svg" width="760" alt="Frames per second, GPU against CPU. 2K Standard 59.0 and 35.0, 2K Maximum 41.5 and 29.4, 4K Standard 15.6 and 9.4, 4K Maximum 14.6 and 9.6.">
</picture>

Real makes (2026-12-31; 20 s of film at 2K, 8 s at
4K, no verification):

| | CPU | GPU | |
|---|---|---|---|
| 2K Scope, 150 Mbit/s, Standard | 35.0 fps | **59.0 fps** | +69% |
| 2K, Maximum | 29.4 fps | **41.5 fps** | +41% |
| 4K Scope, 250 Mbit/s, Standard | 9.4 fps | **15.6 fps** | +66% |
| 4K, Maximum | 9.6 fps | **14.6 fps** | +52% |

## Sound decoding

- AudioToolbox decodes AAC and E-AC-3 in a few milliseconds per second of sound, which is not
  measurable in a make.
- MP3 decoding used to cost 7 s of a 28 s make (failing packets). It now costs nothing
  measurable.

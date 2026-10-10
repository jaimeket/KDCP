# Ketkino on the GPU: measured results

Apple M1 (8 CPU cores, 8-core GPU), macOS 15.6, release builds, 2026-10-10. Every number below
was measured; reproduce with the commands at the end. "CPU" is the average number of CPU cores
busy (user + system time / wall time) for the whole run, FFmpeg included.

## The pipeline

```
VideoToolbox decode ──► CVPixelBuffer (IOSurface) ──► CVMetalTextureCache ──► wgpu texture
      (media engine)          no copy                    no copy                  │
                                                                                  ▼
                       RGB48 / RGBA8 in CPU memory ◄── mappable buffer ◄── compute: resample + YUV→RGB
                       or an RGBA8 texture for display (nothing leaves the GPU)
```

- Output is the same as the CPU reference (`ketkino-scale`) within one 16-bit code value, for
  every format, matrix, range, chroma siting, filter and size tested (`ketkino-gpu` tests).
- Hardware frames come out byte-identical to the software decoders (`ketkino-codec` hw tests).

## Real 4K footage: Tears of Steel 4K (H.264, 3840x1714, ~73 Mbit/s), first 480 frames

| Job | Ketkino | FFmpeg 9.0.2, best of its paths |
|---|---|---|
| Decode to RGB48 in CPU memory | **228 fps, 0.9 cores** (HW + GPU) | 194 fps, 6.8 cores (software + swscale); 89 fps (VideoToolbox + swscale) |
| 4K → 2K Lanczos-3, RGB48 (a 2K DCP from a 4K master) | **235 fps, 1.3 cores** | 147 fps, 6.5 cores (software + swscale); 87 fps (VideoToolbox + swscale) |
| Editor preview 960 wide, RGBA8 | 235 fps, **0.3 cores** (texture, no readback) | 254 fps, 6.5 cores (software + swscale); 91 fps (VideoToolbox + swscale) |
| Decode to RGBA8 for display | 235 fps, **0.4 cores** | 248 fps, 6.3 cores; 86 fps (VideoToolbox) |
| VideoToolbox decode alone | 235 fps | 103 fps |

**Reading it:**
- Against FFmpeg's hardware path, Ketkino is 2.3-2.7x faster: FFmpeg feeds VideoToolbox one frame
  at a time and converts on the CPU; Ketkino keeps several frames in flight and never copies
  them before the GPU.
- Against FFmpeg's best (its hand-tuned software H.264 decoder on all cores), Ketkino wins on
  everything that ends in RGB48 (1.2x full size, 1.6x scaled) and is 5-7% behind on RGBA8,
  while using a tenth of the CPU. For KDCP this is the point: the J2K encoder needs those cores.
- The media engine is the ceiling: about 1.6 Gpixel/s (235 fps at 3840x1714, 190 at 3840x2160,
  700 at 1080p) whatever the codec, and a second session adds almost nothing. The GPU work now
  finishes inside that budget for every job above.

## GPU time per frame (3840x2160 10-bit HEVC source, `KETKINO_GPU_TIMING=1`)

| Job | Before tuning | After | What changed |
|---|---|---|---|
| YUV → RGB48, full size | 3.3 ms | 2.0 ms | 4:2:0 in 2x2 blocks: chroma fetched once per block (1.5 fetches/pixel instead of up to 8) |
| 4K → 2K Lanczos-3 | 6.2 ms | 4.3 ms | Weights stored tap-major (coalesced loads); vertical pass four columns per thread with vec4 loads |
| 4K → 960 bilinear | 1.9 ms | 1.7 ms | (same) |

Tried and dropped, because they measured slower:
- Workgroup-memory tiles for the horizontal pass: 11.0 vs 6.4 ms.
- Vertical-first ordering: 4.7 vs 4.3 ms.
- Copying the read-back frame on several cores: 207 vs 228 fps (it is bandwidth-bound).
- GPU conversion as a drop-in with CPU upload and readback: 21 ms vs 11.5 on the CPU. The GPU
  only wins when frames arrive and stay on it.

## Reproduce

```
cargo xtask fetch-corpus
KETKINO_BENCH_FRAMES=480 cargo run --release -p ketkino-gpu --example pipeline_bench -- <file>
KETKINO_GPU_TIMING=1 cargo run --release -p ketkino-gpu --example gpu_only -- <file>
cargo run --release -p ketkino-gpu --example hw_sessions -- <file> <sessions> <frames>
```

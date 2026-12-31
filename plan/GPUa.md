# GPUa: Phase 2.5 working log (fast JPEG2000 encoder)

> **2026-12-11: round 4 planned, the Metal front end (plan.md Phase 14).** It's the one part of
> the encode never tried on the GPU (old step 2.5d). Tier-1 on the GPU stays closed on the M1
> (R3.3). Start with M1, the ceiling probe: if a free front end doesn't give +15%, stop.

> **2026-12-09: speed round 3 under way.** R3.0 baseline done after a reboot (2K 38.0 fps =
> 2.12× OpenJPEG, 4K 14.1 = 2.6×). R3.1.1 done (+1.5–3% Tier-1). The rest of the NEON work was
> dropped (user decision). R3.1.4 measured and replaced by a Standard early-stop margin of 0.7:
> **+9% at 2K Standard, the app default, at the same size.** R3.2 found the front end is
> 31% (2K) / 41% (4K) of a frame. The colour conversion is now 2× faster: **real `kdcp make`
> +4.5% (2K)**. Fusion and NEON were measured and dropped. Read "Round 3 log (2026-12-09)" below,
> then "Resume here".
>
> **2026-12-09: R3.3 GPU Tier-1 closed on the M1 (no-go, measured).** The MQ coder is the
> serial core of Tier-1. On the GPU it alone takes 64–83 ms per 2K frame in the cooperative
> layout, against ~16 ms of all-core CPU Tier-1. Details in "R3.3" below; the probe
> (`gpu_mq_probe`) is kept to re-run on a Pro/Max Mac.
>
> **2026-12-09: λ estimate for Maximum and High done (R3.1.5).** Maximum, and High at 2K, now
> estimate each frame's λ from a sample of its own blocks instead of the previous frame's.
> Maximum: benches +5–10% (2K) and +8% (4K) at −0.01 dB; real make at 250 Mbit/s +3% (2K) and
> +8.6% (4K). High 2K: real make +3–6%, same quality.
>
> **2026-12-09: resize done (R3.2 closed).** Our own Lanczos3 replaces `fast_image_resize` for
> the picture: **real `kdcp make` +11% at 2K (34.6 → 38.6 fps), +10% at 4K (13.5 → 14.8)**,
> same bit rates, within 2e-6 of the old output.
>
> **2026-12-09: MP3 sound fixed.** Trimmed MP3 sources gave DCPs with **silent sound**, and
> untrimmed ones had glitches (puremp3). Now nanomp3, matching ffmpeg at 128 dB, and audio
> trims are exact. Real make 25 → 34 fps on ToS (the 7 s of failed decoding is gone).

> **2026-10-09: Phase 2.5 closed by user decision** at 1.56× (2K) and 1.7× (4K) OpenJPEG, with
> quality within 0.1 dB. The native encoder is the default (`kdcp_j2k::EncoderKind::Native`).
> Further speed work is deferred to plan.md Phase 8+ ("Native encoder speed, round 2"). Resume
> from "Resume here" below when that starts.

> **2026-10-09: re-scoped to "route B" (user decision).** Make the **native CPU encoder** at least
> 2× OpenJPEG. GPU work is parked for the future (plan.md Phase 8+); its findings stay below.

> **If you are an agent picking this up:** read `plan.md` §0 and Phase 2.5 first, then this file
> from top to bottom. This file is the detailed, step-by-step state of Phase 2.5. `plan.md`
> holds the plan; this file holds where we are, what we measured and what we learned.
> **Update it after every step** (and commit it) so work never restarts from zero.

## Status

| Step | Status | Notes |
|---|---|---|
| 2.5a Baseline + test material | **done 2026-10-08** | Baseline 19.1 fps 2K / 6.5 fps 4K; Tier-1 = 75% of time |
| 2.5b Native CPU encoder: correctness | **done 2026-10-08** | 2K + 4K; PSNR within 0.08 dB of OpenJPEG; ClairMeta/dcpverify/our verifier clean; 9.7 fps 2K (unoptimised) |
| 2.5c Native CPU encoder: speed | **closed 2026-10-10 at 2.0× (2K) / 2.25× (4K)** | Native is the default encoder; round 2 done in Phase 8 (see "Phase 8 speed round 2 log") |
| 2.5d GPU front end (ICT/DWT/quant) | **done 2026-12-31, on by default** | Real makes +41–69% (2K), +52–66% (4K); see "Round 4 log: Metal front end" |
| 2.5e GPU Tier-1 | **spike done 2026-10-08: correct but slow** | Byte-identical to CPU; GPU-only 7.4 fps vs CPU 16 fps on M1; hybrid split slower than CPU. **Awaiting user decision** (see Resume here) |
| 2.5f Pipeline + integration | not started | |
| 2.5g Report | not started | |
| R3.0 Round 3 baseline | **done 2026-12-09** (after reboot) | 2K 38.0 fps (OpenJPEG 17.9, 2.12×), 4K 14.1 (OpenJPEG 5.4, 2.6×); `bench_t1` full 174 ms, early stop 136 ms |
| R3.1 NEON Tier-1 | **closed 2026-12-09** | R3.1.1 active-column bitmask kept, portable (no NEON needed): −1.5% full, −3% early stop, byte-identical. R3.1.2/3 dropped (user decision, < 2% expected) |
| R3.1.4 Early-stop waste | **done 2026-12-09** | The scene-cut λ estimate was not needed; Standard's floor margin went 0.5 → 0.7 instead, with λ re-matched (2K 990, 4K 1150): +9% 2K / +5–8% 4K at the same size, −0.04/−0.06 dB |
| R3.1.5 λ estimate for Maximum and High | **done 2026-12-09** | Sampled estimate (1 block in 8, coded to ¼ of the hint): Maximum kept bytes 76% → 84%, recodes gone; benches 2K +5–10% (−0.01 dB), 4K +8% (−0.01 dB); real make at 250 Mbit/s 2K +3%, 4K +8.6%. High 2K: stretch +3–5%, real make +3–6%, same quality; High 4K stays on the hint (no gain) |
| R3.2 Front end | **done 2026-12-09** | Colour: FMA DCDM + vectorisable passes, 2K 18.7 → 11.3 ms, 4K 75 → 44 ms (1 thread), real make +4.5%. **Resize: own Lanczos3, 1.6–2.4× faster, real make +11% (2K) / +10% (4K).** Fusion into the DWT and hand NEON measured, no gain |
| R3.3 Cooperative GPU Tier-1 | **closed on the M1 2026-12-09 (no-go)** | MQ-only probe: one SIMD group per block can't go below 64–83 ms per 2K frame (CPU all-core Tier-1 ≈ 16 ms/frame). A CPU-modelling / GPU-MQ split doesn't pay either: a CPU rate estimate for early stop costs as much as MQ. Probe `gpu_mq_probe` kept for Pro/Max Macs |

**Current step:** **B: CPU encoder deep optimisation.**
- **Targets (M1, Tears of Steel):** ≥38 fps 2K Scope 150 Mbit/s and ≥13 fps 4K Scope
  250 Mbit/s.
- **Stretch goal:** ≥24 fps 4K.
- **Quality:** PSNR within 0.3 dB of OpenJPEG. **Next action:** see "Resume here" at the bottom.

## Targets (from plan.md Phase 2.5)

- **Conformance:** zero findings from ClairMeta, dcpverify and our verifier. Every frame decodes
  in OpenJPEG.
- **Quality:** PSNR within 0.3 dB of OpenJPEG at the same byte budget.
- **Speed (M1, real footage, rescaled 2026-10-08 after measuring the real baseline):**
  - **2K Scope at 150 Mbit/s: ≥57 fps** (3× the 19.1 fps OpenJPEG baseline).
  - **4K Scope at 250 Mbit/s: ≥19.5 fps** (3× 6.5).
  - **Stretch goal: real-time 4K, ≥24 fps.** The original "≥24 fps 2K" stretch was
    already nearly met by OpenJPEG on real footage, so it isn't meaningful.
- **Fallback rule:** if GPU Tier-1 isn't faster than CPU Tier-1, ship the hybrid. If <2×
  OpenJPEG overall, ship the fastest working encoder and move on to Phase 3.

## Machine

- Apple M1, 8 CPU cores (4P + 4E), **8-core GPU, Metal 3**, **16 GB** unified memory,
  macOS 15.6.1.
- Rust 1.99. Native Homebrew in `/opt/homebrew`. Oracle tools are in `~/.local/kdcp-tools`
  (see `plan.md` §6).

## Benchmarks

Fill in as measured. fps = frames per second over a batch, all cores unless stated.

| Date | Encoder | Material | Res | Mbit/s | fps | Notes |
|---|---|---|---|---|---|---|
| 2026-10-08 | OpenJPEG 2.5.3 (vendored, cc opt 2) | synthetic noise (worst case) | 2K Flat | 150 | 5.9 | Phase 1 bench; 0.85 s/frame single core. Not representative. |
| 2026-10-08 | OpenJPEG (release, -O3) | Tears of Steel 1080p, 48 frames from 15/45/75% | 2K Scope 2048×858 | 150 | 17.8 | 751/762 KB, PSNR 66.11 dB, 0 violations |
| 2026-10-08 | OpenJPEG (release, -O3) | ToS | 2K Scope | 250 | 17.4 | 1263/1271 KB, PSNR 73.88 dB |
| 2026-10-08 | OpenJPEG (release, -O3) | ToS | 2K Flat 1998×1080 (letterboxed) | 150 | 18.3 | PSNR 67.24 dB |
| 2026-10-08 | OpenJPEG (release, -O3) | ToS upscaled ×2 | 4K Scope 4096×1716 | 250 | 6.4 | 24 frames, PSNR 67.77 dB |
| 2026-10-08 | **OpenJPEG + `-mcpu=apple-m1`** (now default) | ToS | **2K Scope** | 150 | **19.1** | **the baseline for 2.5 targets** |
| 2026-10-08 | **OpenJPEG + `-mcpu=apple-m1`** | ToS upscaled | **4K Scope** | 250 | **6.5** | **4K baseline** |

| 2026-10-08 | **native** (2.5b, unoptimised) | ToS | 2K Scope | 150 | **9.7** | 750/759 KB, **PSNR 66.04 dB** (OpenJPEG 66.11), 0 violations |
| 2026-10-08 | **native** (2.5b, unoptimised) | ToS upscaled | 4K Scope | 250 | **3.1** | 1251/1264 KB, PSNR 67.69 dB (OpenJPEG 67.77), 0 violations |

| 2026-10-08 | native + row-wise DWT | ToS | 2K Scope | 150 | 10.8 | identical output |
| 2026-10-08 | native + fast Tier-1 (flag words, LUT contexts, multi-bit MQ renorm) | ToS | 2K Scope | 150 | 14.1 | byte-identical codewords to the reference T1 |
| 2026-10-08 | native + early stop (bound only) | ToS | 2K Scope | 150 | 14.5 | PSNR 66.03 (lossless vs full) |
| 2026-10-08 | **native + early stop (bound ∧ decay 0.25, margin 0.5)**, the current default | ToS | 2K Scope | 150 | **17.6** | PSNR 65.93 (−0.11 vs full native, −0.18 vs OpenJPEG). Measured while a 20 GB download/unzip was running |

| 2026-10-08 | **gpu** (WGSL T1, one invocation per block, all blocks on GPU) | ToS | 2K Scope | 150 | 5.5 | PSNR 66.04 (no early stop) |
| 2026-10-08 | gpu + early stop, GPU share 1.0 | ToS | 2K Scope | 150 | 5.8 | |
| 2026-10-08 | gpu hybrid split, share 0.15 / 0.25 / 0.35 | ToS | 2K Scope | 150 | 11.7 / 10.1 / 8.4 | **slower than CPU-only** |
| 2026-10-08 | gpu + blocks sorted by plane count/size, share 1.0 | ToS | 2K Scope | 150 | **7.4** | kernel ≈ 175 ms/frame (5424 blocks) |
| 2026-10-08 | native (same build) | ToS | 2K Scope | 150 | 16.0–17.6 | |
| 2026-10-09 | native, route B (linear distortion, stripe-column flags, table MQ), benchmark encodes per scene run | ToS | 2K Scope | 150 | 18.2 (OpenJPEG 18.0 same run) | PSNR 65.85 (OpenJPEG 66.11, −0.26) |
| 2026-10-09 | native after branch-free MQ | ToS | 2K Scope | 150 | 24.1 (OpenJPEG 17.6) | 1.37× |
| 2026-10-09 | native + cleanup/setup work | ToS | 2K Scope | 150 | 27.7 (single run) | later runs show the machine is noisy: use `--repeat 3` |
| 2026-10-09 | **native + contiguous horizontal DWT, vectorised ICT/gather** (`--repeat 3`, 3 runs) | ToS | 2K Scope | 150 | **24.2–26.1** (OpenJPEG 17.7–17.9 same session) | **≈1.4×**. A/B vs previous commit in the same session: 23.0–23.7 → 25.3–26.1. PSNR 65.85–65.90 |
| 2026-10-09 | **native + register column flags, SC12, branch-free MQ byte output** (`--repeat 3`, 2 runs) | ToS | 2K Scope | 150 | **27.3–27.6** (OpenJPEG 18.1–18.5) | **1.5×**, PSNR 65.87–65.90 (−0.22), 0 violations |
| 2026-10-09 | native + faster rate control (`--repeat 3`, 2 runs) | ToS | 2K Scope | 150 | **26.6–27.3** (OpenJPEG 17.4–17.6) | **≈1.55×**, PSNR 65.88–65.90, 0 violations |
| 2026-10-09 | **native + early-stop estimate fix** (`--repeat 3`, 2 runs) | ToS | 2K Scope | 150 | **27.9** (OpenJPEG 17.8–18.0) | **≈1.56×**, **PSNR 66.03–66.04 (−0.08)**, 0 violations |
| 2026-10-09 | **native + early-stop estimate fix** (`--repeat 2`, 24 frames) | ToS upscaled | **4K Scope** | 250 | **9.6** (OpenJPEG 5.6 same session) | **≈1.7×**, **PSNR 67.67 (−0.10)**; before the fix 9.0 fps, 67.45 (−0.32, out of spec) |
| 2026-10-09 | thread scaling, 24 frames: native / OpenJPEG | ToS | 2K Scope | 150 | 1T 4.7/3.8, 2T 8.7/7.3, 4T 15.5/12.9, 8T 19.6/17.4 | E-cores add only about 25% over 4 P-cores |
| 2026-10-09 | **Phase 8 round 2** start (same code as Phase 2.5 close) | ToS | 2K Scope | 150 | 28.9–33.9 (OpenJPEG 18.1) | machine noise ±10%; single thread 7.9 |
| 2026-10-09 | + lean MQ (context records, 64-bit C, rare-path byte output) | ToS | 2K Scope | 150 | 31.8 (OpenJPEG 18.2) | 1T 7.6 → 8.1–8.2, output identical |
| 2026-10-09 | + line-based DWT, gather in Tier-1 tasks, streamed ICT, sorted-hull RC | ToS | 2K Scope | 150 | **36.3–37.0** (OpenJPEG 18.2–18.4) | **2.0×**, PSNR 66.03–66.04, 0 violations; 1T 8.4 |
| 2026-10-09 | same | ToS upscaled | 4K Scope | 250 | **13.7** (OpenJPEG 6.1) | **2.25×**, PSNR 67.67 (−0.10) |
| 2026-12-09 | **Round 3 baseline** (R3.0, after reboot, + R3.1.1 bitmask), `--repeat 3` | ToS | 2K Scope | 150 | **38.0** (OpenJPEG 17.9) | **2.12×**, PSNR 67.05 / 67.12 (−0.07), 0 violations, 759 KB; no swap activity during the run |
| 2026-12-09 | same, `--repeat 3`, 24 frames | ToS upscaled | 4K Scope | 250 | **14.1** (OpenJPEG 5.4) | **2.6×**, PSNR 68.19 / 68.27 (−0.08), 0 violations; ~350 MB swapped out during the run (Docker Desktop VM running), so treat OpenJPEG 5.4 as slightly low |

**Command:**
`cargo run --release -p kdcp-testkit --example bench_encoders -- --media ~/.local/kdcp-tools/media/tears_of_steel_1080p.mov --res 2k --container scope --mbps 150 [--encoders openjpeg,...] [--frames 48] [--repeat N]`.
PSNR is X'Y'Z' 12-bit (peak 4095), our decode vs the encoder input.

**Profile of the OpenJPEG encode** (macOS `sample`, 8 s, 2K Scope 150 Mbit/s, excluding thread
waits):
- `opj_t1_cblk_encode_processor` (Tier-1 coding passes + MQ): **73.9%**, plus
  `opj_mqc_byteout` 1.4%.
- `opj_tcd_makelayer` (rate control): 7.7%.
- DWT (`opj_dwt_encode_*`): about 6%.
- Tier-2 (`opj_t2_encode_packet`, tag trees): about 4%.
- ICT (`opj_mct_encode_real`): 0.3%.

## Decisions

- 2026-10-08: The encoder lives in `kdcp-j2k` (`native` + `gpu` modules) behind `J2kEncoder`.
  GPU via wgpu/WGSL on Metal.
- 2026-10-08: HTJ2K (Part 15) is not allowed (DCI requires Part 1).
- 2026-10-08: Speed targets rescaled to the real-footage baseline (see Targets).
- 2026-10-08: **2.5c stops at OpenJPEG parity; 2.5d/e (GPU) next.** On CPU, Tier-1 is about
  77% of native time. The remaining CPU wins are micro-optimisations worth tens of percent;
  the 3× goal needs the GPU. CPU tuning can resume later (ideas listed under Resume here).
- 2026-10-08: **Do the GPU Tier-1 spike before the GPU front end.** Tier-1 is the risk and
  about 80% of the time; GPU ICT/DWT can win at most about 10% now. The spike uploads
  CPU-quantised coefficients, codes every block in a WGSL kernel (one invocation per block),
  checks byte-identity against `t1::encode_block(…, None)`, and times it. Go/no-go for GPU T1.
- 2026-10-08: **Early stop defaults: margin 0.5 × previous-frame λ, decay 0.25** (env overrides
  `KDCP_J2K_SKIP_MARGIN`, `KDCP_J2K_DECAY`; `KDCP_J2K_STATS=1` prints per-frame stats).
- 2026-10-08: `-mcpu=apple-m1` for vendored C, set in `src/.cargo/config.toml`. It's the
  baseline ISA for all Apple Silicon, so it's safe to ship.
- 2026-10-08: Test media lives on the user's external drive at
  **`/Volumes/PortableSSD/KDCPtest`** (user request). `~/.local/kdcp-tools/media` is a
  symlink to it, so media tests skip when the drive isn't mounted. The internal disk has only
  about 26 GB free, so don't download large files there.

## Findings / gotchas

- **GPU Tier-1 spike (2026-10-08):**
  - **Correctness:** the WGSL port matched `t1::encode_block` byte for byte on 400 random
    blocks on the first run.
  - **Speed:**
    - On the M1 (8-core GPU) the kernel takes about 175–190 ms per 2K frame, against about
      65 µs per block (about 0.35 s per frame on one core) on the CPU. One GPU invocation
      per block is roughly 3000× slower than a CPU core per block.
    - The cause is SIMD divergence: 32 lanes run 32 different control flows, so they
      effectively serialise, and memory latency isn't hidden. Global-memory flag words and
      byte RMW add to it.
  - **Hybrid split** (GPU codes a share of each frame's blocks while the CPU codes the rest)
    was *slower* than CPU-only. The GPU portion finishes last, and GPU load seems to cost CPU
    throughput (shared power and memory on the SoC).
  - Sorting blocks by plane count and size helped about 25% (5.8 → 7.4 fps).
  - **Conclusion:** a naive per-block GPU EBCOT can't beat 8 M1 CPU cores. A redesign would
    need *cooperative* per-block coding: one SIMD group per block, lanes building
    contexts/symbols in parallel, the MQ coder sequential. The SP/cleanup passes have a real
    serial dependency inside each stripe (neighbour significance changes during the scan),
    so the gain is uncertain (research reports 1.4–5× for Tier-1 against *one* CPU core).
    Larger Apple GPUs (Pro 16–19, Max 32–40, Ultra 60–80 cores) scale the GPU side 2–10×
    while CPU cores grow less, so the result may differ on those Macs. Only the M1 is
    available to test.
- **Rate control discards about 47% of coded bytes at 150 Mbit/s** (about 11% at 250). Early
  stopping is worth most at lower bitrates.
- **Early-stop rules:**
  - Stopping on the slope of cleanup passes alone is **wrong**: a cleanup pass with no new
    significance has zero gain, while later refinement passes still matter (it collapsed to
    30–47 dB).
  - The sound rule is an upper bound: remaining distortion ÷ this plane's bytes. It's
    lossless but rarely fires (+5%).
  - The bound combined with a decay prediction (next plane slope ≈ 0.25 × this plane's)
    gives +25% for about 0.1 dB.
  - A plane's *average* slope can hide an early pass that rate control would keep, which is
    the source of that 0.1 dB.
- Refinement passes can have **negative** distortion gain (the new reconstruction point can be
  further from the value than the old midpoint). Don't treat "gain ≤ 0" as "done".
- **9/7 normalisation used by real decoders:** low-pass × 1/K, **high-pass × K/2** (OpenJPEG's
  inverse uses × 2/K). With × K (my first reading of Annex F) everything decoded, but edges
  and detail came back about 2× too strong (27 dB). Found by decoding flat/ramp images;
  regression test `reconstruction_tests::flat_and_ramps_round_trip_through_openjpeg`.
- **Zero-coding context (Table D.1):** LL and LH use ΣH as the primary sum and HL swaps H/V.
  Swapping for LH instead made decoding worse (21.8 dB); verified empirically against
  OpenJPEG.
- **QCD:** our step sizes (OpenJPEG's formula `floor(8192 / norm)`, 13 fractional bits)
  reproduce OpenJPEG's QCD byte for byte (unit test `steps_match_openjpeg_qcd`).
- **Codestream layout = OpenJPEG cinema mode:**
  - Main header: SOC SIZ COD QCD TLM [POC] COM.
  - Tile-parts: one per component (2K: 3); for 4K a POC splits into the 2K resolutions then
    the 4K level, giving 6 tile-parts.
  - Our 4K POC bytes are identical to OpenJPEG's.
- **MQ decoder convention:** MPS is the *upper* sub-interval (encoder does `C += Qe`), so
  the decoder compares C_high with Qe. The decoder is only used in tests.
- **Tier-1 is the whole game** (about 75%). The GPU wavelet alone would win at most about
  6%. Steps 2.5d (GPU front end) only pay off together with 2.5e (GPU Tier-1), or by freeing
  CPU time for Tier-1.
- **Big algorithmic win available:** OpenJPEG codes *all* bit planes of every code block, then
  rate control discards the low planes to hit the budget (at 150 Mbit/s most of the coded
  data is thrown away). Our encoder should estimate the truncation point first (rate model /
  slope prediction from a quick pass or the previous frame) and stop coding passes early.
  This applies to the CPU and GPU paths alike. Keep a safety margin plus a re-code loop for
  the rare overshoot.
- **OpenJPEG overshoots `max_cs_size` by a few bytes** (+4 bytes measured), which would
  violate the DCI limit at 250 Mbit/s. Fixed in `openjpeg.rs` with a 1 KiB margin. Our own
  encoder must do *exact* rate control.
- Real footage encodes about 3× faster than random noise. Always benchmark on real footage.
- Tears of Steel is 1920×800 (2.40:1), so Scope (2048×858, Fill) is its natural container.

- JPEG2000 for DCI must have **MCT = 1** (the ICT on X'Y'Z'). libdcp's verifier rejects MCT = 0.
  Learned in Phase 2.

## Test material (`/Volumes/PortableSSD/KDCPtest`, CC-BY Blender Foundation; see README.txt there)

- `tears_of_steel_1080p.mov`: H.264 1920×800, 24 fps, 12:14. Used for all benchmarks so far.
- Downloading (started 2026-10-08): the Tears of Steel 4K master (`tearsofsteel_4k.mov`), the
  official **Tears of Steel 4K DCP** (`ToS_4k_DCP/`, a real third-party DCP, also useful for
  Phase 5 Player tests), and `Sintel.2010.1080p.mkv`. Check the folder: if a `.zip` is still
  there, the unzip didn't finish (rerun with `curl -C -` to resume).

## File map (what exists for this phase)

- `src/crates/kdcp-j2k/src/native/`: **our encoder**:
  - `layout.rs`: resolutions, subbands, precincts, code-block geometry.
  - `quant.rs`: 9/7 norms, steps and QCD values, ICT norms.
  - `dwt.rs`: forward/inverse 9/7 lifting (K/2 normalisation!).
  - `mq.rs`: MQ encoder + test decoder.
  - `t1.rs`: EBCOT passes, with rate and distortion per pass.
  - `t2.rs`: bit writer with stuffing, tag trees, packet headers.
  - `encoder.rs`: `NativeEncoder`. Runs ICT → DWT → T1 → PCRD (bisection on λ, per-component
    λ for the component limit) → CPRL packets → codestream. Includes the 4K POC.

- `src/crates/kdcp-j2k/src/openjpeg.rs`: the current encoder (FFI to OpenJPEG).
- `src/crates/kdcp-j2k/src/inspect.rs`: codestream parser + DCI checks (reuse for our encoder).
- `src/crates/kdcp-j2k/benches/encode.rs`: criterion benchmark (synthetic).
- `src/crates/kdcp-testkit/examples/bench_encoders.rs`: **the** real-footage benchmark
  (encoders are selected by name in `encoder()`; add `native`/`gpu` there when they exist).

## Route B log (2026-10-09)

**Tier-1 micro-benchmark:** `cargo run --release -p kdcp-testkit --example bench_t1 -- --media
~/.local/kdcp-tools/media/tears_of_steel_1080p.mov` (4 frames, one core, 2K Scope). "Full" codes
every pass; its checksum must stay `5ddcff5332d1faa6` (bit-identical codewords).

| Change | Full ms/frame | Early stop ms/frame |
|---|---|---|
| Start (fast T1 from 2.5c) | 501 | 302 |
| Linear f32 distortion (no per-coefficient f64 recon) | 378 | — |
| Stripe-column flags (one `u64` per 4-row column; whole-column skips) | 341 | 255 |
| Table-driven MQ (`STATES[94]`, combined index+MPS) | 322.7 | 248.4 |
| Branch-free MQ (`select_unpredictable`, registers kept off the stack) | 268.6 | 203.1 |
| SP/MR walk eligible rows via lane bitmasks (no gain by itself) | 269.4 | 204.4 |
| Cleanup: lane masks + per-column max for run-length test; real "nothing to code" fast path | 242.1 | 190.3 |
| Block setup in one pass without `/`/`%`; vectorised energy sum | 232.0 | 170.7 |
| Column flags word kept in a register; neighbour updates via per-row mask tables | 219.6 | 168.2 |
| 12-bit SC table (`SC12[f & 0xFFF]`) instead of gathering 8 bits | 216.2 | 166.2 |
| **MQ: branch-free common byte output** (pre-sized buffer, conditional store; carry/0xFF/multi-byte go to `renorm_slow`) | **197.9** | **151.9** |

**Early-stop bug fixed (2026-10-09).** Blocks stopped whenever an *estimate* was ≤ 0:
- `remaining` (energy minus linear gain estimates) can drift to ≤ 0.
- A plane's gain can be ≤ 0, because refinement terms can be negative.

That happened at any margin: even margin 1e-9 lost 0.22 dB at 4K. Non-positive estimates are now
treated as "unknown" (∞).
- 4K went from 67.45 to 67.67 dB, and 2K from 65.88 to 66.04 dB.
- Both are a little faster, because fewer bad stops mean fewer wasted planes.
- Also: `KDCP_J2K_SKIP_MARGIN=0` now really disables early stop. Before, it meant
  `cut = Some(0)`, which still stopped on those estimates, so every "margin 0" measurement before
  this date was not full coding.

**Partial recoding replaces the full-frame redo.** When the frame's λ falls below the cut, only
blocks that stopped early and had their last coded pass selected are recoded (cut = λ/2), and
rate control runs again (`encode_frame_with`, up to 3 rounds).
- Recoding restarts a block from its top plane, so more aggressive settings stay slower. Sweep
  at 2K: (0.5, 0.25) 28.2 fps, (0.7, 0.25) 26.7, (0.5, 0.15) 26.2, (0.7, 0.15) 23.6.
- The defaults stay at 0.5/0.25.
- Resumable Tier-1 state would be needed to exploit tighter cuts. It's memory-heavy: about
  10 KB/block × 22k blocks.

**Rate control** (2026-10-09): flat hull arrays for bisection (`FlatHulls`, debug-asserted equal
to `selected_bytes`), and packet assembly indexes blocks by (comp, res, band, precinct) instead
of scanning all blocks per packet: 7–13 → 4.6–8.6 ms/frame.

**Tried: caching "last byte was 0xFF" in a register** instead of loading `buf[len-1]`. It was
measurably slower (199 → 215 ms full), even though the profile blamed that load (sampling
skid). Always A/B.

**Where Tier-1 time goes now** (full mode, 198 ms):
- MQ alone, as a serial dependency chain: about 7 ns/symbol × 19 M symbols ≈ 133 ms.
- Modelling alone: about 150 ms.
- They overlap out of order. Both must shrink for big wins; decoupling them (symbol buffers
  + two interleaved MQ streams) would lose that overlap.

**Profiling works now** (2026-10-09). Script: `src/scripts/profile_lines.py` (usage in its
docstring). Recipe:
- Install `cargo install samply`, then build with
  `CARGO_PROFILE_RELEASE_DEBUG=line-tables-only cargo build --release -p kdcp-testkit --example bench_t1`.
- Record with `samply record --save-only --unstable-presymbolicate -r 4000 -o t1.json.gz ./target/release/examples/bench_t1 --media …`.
- Run `dsymutil` on the binary.
- Aggregate leaf `frameTable.address` per sample from the gecko JSON and map each address with
  `atos -i -o bench_t1.dSYM/Contents/Resources/DWARF/bench_t1 -l 0x100000000 <0x1000000000+addr>`.

  That gives per-source-line costs including inlined frames; the scratch script was in the
  session's scratchpad, so rewrite it as needed.
- The profile before the MQ byte-output change: MQ renorm call + `n < CT` mispredict about 28% of
  Tier-1; MR `mq.encode` about 10%; SP/cleanup `mq.encode(zc…)` about 15%.

**Tried and rejected (2026-10-09):**
- **Per-pass early stop**, predicting from the same pass type one plane up, or using the
  measured slope of the pass just coded: PSNR collapsed to 47–49 dB. Pass slopes inside a plane
  are not monotone, so only the plane-level rule is safe.
- **Arithmetic-coding bypass / any code-block mode switch:** the DCI profiles require
  code-block style 0. `inspect::dci_violations` now checks this.
- **Narrow DWT column strips:** slower than whole rows.
- **Nested block-level rayon tasks:** kept (helps latency), but no throughput change.
  E-cores only add about 25% (8 threads 26.6 vs 4 threads 21.3 fps).

**MQ coder in isolation** (`cargo run --release -p kdcp-j2k --example bench_mq`, mixed skewed
symbols): 8.6 → **5.5 ns/symbol**. All-MPS floor 4.2–4.5 ns (the serial A-register chain).
Two interleaved encoders give 5.0 ns, so it isn't worth restructuring for.

**Stage profile after this round** (one thread, ms/frame): ICT 1.9, DWT 8, gather 2.5–3,
Tier-1 115–125 (more on scene cuts), rate control 6–7. Tier-1 without MQ coding (MQ replaced by a
dummy) is about 156 of 232 ms in `bench_t1` full mode: context modelling, not the MQ coder, is the
larger half.

**Earlier stage profile** (`KDCP_J2K_PROFILE=1`, one thread, per frame, before branch-free MQ): ICT+DWT
21 ms, code-block gather 5 ms, Tier-1 160–255 ms, rate control 7–15 ms. `KDCP_J2K_STATS=1`
shows early stop keeps 83–87% of coded bytes (only about 15% wasted). The big lever is raw
Tier-1 speed, not skipping.

**Lessons:**
- Real Tier-1 data codes at about 0.5 bit/symbol, so any branch on the symbol value
  mispredicts. LLVM turns `if` selects back into branches; use
  `std::hint::select_unpredictable`.
- Any `&mut self` call in the MQ hot path (and a non-inlined `new()`) forces A/C/CT onto the
  stack. The byte-out path takes and returns values.

## Phase 8 speed round 2 log (2026-10-09)

**Where the time went at the start** (one thread, ms/frame, 2K): ICT 2.2, DWT 8.2, gather 3.0,
Tier-1 101, rate control 8.2. **With 8 threads** the memory-bound stages ballooned: ICT 7.9,
DWT 31.5, gather 7.2 (4 frames + 4 E-core frames in flight thrash L2/SLC). Fixing that was the
biggest multi-thread win; Tier-1 itself barely moved.

**Done (all byte-identical output; tests compare against the previous implementation):**
- **MQ coder:** per-context *records* (Qe, MPS, both successor indices, Qe renormalised and its
  shift) so a symbol needs one dependent load; 64-bit C so RENORME shifts at once and BYTEOUT
  catches up on a rare branch (`bytes_out`, using `C >> −CT`); A computed for both
  sub-intervals in parallel. Also: passing `&mut self.buf` to the slow path forced A/C/CT onto
  the stack every symbol; the buffer now moves by value. Isolated: 7.1 → 4.0 ns/symbol.
  In Tier-1 only about 3–7% (Tier-1 isn't MQ-latency-bound; see below).
- **Resumable Tier-1:** `CodedBlock.resume` keeps the MQ state, raw passes, remaining-energy
  estimate and the stop estimate; flags are rebuilt from magnitudes at the plane boundary.
  `resume_block` = coding with the lower threshold from the start (test). Recoding rounds
  continue blocks instead of restarting them.
- **Line-based DWT:** one sweep per level runs the 4 lifting steps on rows while in cache
  (row 2k+1 step 1, 2k step 2, 2k−1 step 3, 2k−2 step 4), scales, transforms horizontally and
  stores to the subband position. Level 1 streams rows from a source closure through an 8-row
  ring, so the ICT is computed row by row and the colour-transformed planes never exist.
- **Gather inside Tier-1 tasks:** `Job` points at its region of the transformed plane;
  `Job::values()` quantises it in the coding task.
- **Rate control:** hull points sorted by slope with prefix sums; bisection is a binary search
  (rc 8.3 → 5.1 ms).
- 8 threads after: ICT+DWT 16.0 ms (was 39.4), gather 0.2 (was 7.2).

**Tried and rejected:**
- Splitting the three passes into separate non-inlined functions (to keep MQ registers out of
  the stack): slightly slower.
- Branch-free significance (`encode_if` + masked neighbour updates, no `bit == 1` branch):
  185 → 211 ms. Mispredicts on the significance bit are not the main cost.
- Branch-free MR context selection: slower (LLVM's own choice was better).
- Thread-local scratch buffers for Tier-1 (no measurable gain: allocations are cheap).
- Early-stop margin 0.7/1.0 even with resume: more recoding rounds (rate control reruns),
  slower. Bytes kept at margin 0.5 is about 85% in steady state.

**Measurements that matter for the next step:**
- Tier-1 with the MQ replaced by a trivial accumulator: 130 ms of 186 (full, `bench_t1`).
  Modelling is the larger part; MQ alone is ~4 ns × ~20 M symbols ≈ 80 ms.
- Symbols per 2K frame (full): SP 5.1 M ZC + 1.9 M sign, MR 5.6 M, cleanup ~6 M column visits.
- Single thread is 8.4 fps; 8 threads ~36–37: E-cores add about 25%.
- The benchmark codes its first ~8 frames without a λ hint (frames start in parallel), i.e.
  fully: ~5% of a 48-frame run. Real makes are long enough for this not to matter.

## Round 3 log (2026-12-09): Apple Silicon acceleration

**The question:** should the colour/bit-depth prep and the DWT be rewritten in NEON assembly,
and the work split between CPU and GPU? Could KetKino or Kicoder supply parts of it?

**The answer from the measurements above:** no for colour and DWT on their own. Yes for NEON in
Tier-1, and yes for a GPU front end if it frees CPU cores for Tier-1.

**Amdahl's law for colour + DWT:**
- Single thread, 2K, ms/frame: ICT about 2, DWT 8, gather 3, Tier-1 101–125, rate control 5–8.
- RGB→XYZ, gamma 2.6 and 12-bit (`kdcp-image/src/colour.rs`) is LUT + 3×3 + rayon. It was
  0.3% in OpenJPEG's profile.
- Colour + ICT + DWT is about 8–10% of the encode. Making it free would gain at most about
  10%.
- `dwt.rs` is already line-based, de-interleaved and auto-vectorised (`lift_row`, `predict`,
  `update` are plain FMA loops). A 1.5–2× hand-written NEON version would gain about 4%
  overall.

**Assembly or intrinsics:** use `core::arch::aarch64` intrinsics, not `.s` files.
- They produce the same instructions and stay inside the existing exactness tests.
- They keep a scalar fallback, which Phase 9 (Intel, Windows, Linux) needs anyway.
- `asm!` is only a last resort for the MQ coder, if `cargo asm` shows LLVM doing badly. It is
  already at 4.0 ns/symbol isolated, and most MQ ideas are done (see round 2).

**KetKino and Kicoder:**
- KetKino (`ketkino/`) has no DWT, no entropy coding, no SIMD and no RGB→XYZ / gamma 2.6. Its
  WGSL shaders do YUV→RGB, resampling and packing.
- What KetKino can supply is a **GPU front end**:
  - `ketkino_hw::metal::MetalImporter`: VideoToolbox frames into wgpu without a copy.
  - `ketkino_gpu::GpuConverter::from_device`: shares a wgpu device with the caller.
  - `resample.wgsl`.
- The GPU only pays off when frames stay on it. A drop-in round trip was 21 ms against
  11.5 ms on the CPU (`ketkino/docs/gpu.md`).
- Kicoder is an app shell over a forked copy of `ketkino` (`Kicoder/src/ketkino`, copied
  2026-10-15). It has nothing for JPEG2000. JPEG2000 stays in KDCP (decision 2026-10-10).

**Where KDCP stands against easyDCP:** easyDCP (Kakadu) is CPU-only on Mac. KDCP already beats
it at the same size (4K 743 MB in 94 s against 739 MB in 123 s; plan.md §14). Any further win
comes from Tier-1 throughput.

**Round 3 target (M1):** 2K Scope 150 Mbit/s at ≥ 50 fps, 4K Scope 250 Mbit/s at ≥ 18 fps
(about +35%). Output byte-identical, or PSNR within 0.02 dB where rate control changes it.

**Plan, in order of payoff per effort:**
- **R3.0 Baseline.** Use `bench_encoders` (`--repeat 3`, with OpenJPEG in the same session),
  `bench_t1`, `KDCP_J2K_PROFILE` and `KDCP_J2K_STATS`. Add counters for symbols per pass and the
  share of empty columns per pass, then profile with samply (recipe above).
- **R3.1 NEON Tier-1** (`t1/fast.rs`), with `#[cfg(target_arch = "aarch64")]` and a scalar
  fallback, bit-exact against `encode_block_reference`:
  1. **Vectorised column skipping.** Test 8–16 column words at a time (`NEIGHBOURS4`, `SIG4`,
     cleanup's `need` / `colmax >> p`). Build an active-column bitmask with the narrowing
     movemask trick (`vshrn`), then walk it with `trailing_zeros`.
  2. **Per-plane bit nibbles.** One NEON pass per plane packs the 4 rows' bits of plane `p` per
     stripe column. That replaces the random `mags[k] >> p & 1` loads, and the run-length
     "first 1" row becomes a `clz`. (This was the old idea "column-level precomputed bit-plane
     nibbles"; never tried.)
  3. **Fewer `significant_except_own` read-modify-writes.** Batch the neighbour updates per
     column.
  4. **Early-stop hint at scene cuts** (see the finding below).
- **R3.2 Front end.**
  - First, on the CPU: fuse `XyzConverter` into the `forward_2d_from` row callback (the 12-bit
    frame is never stored) and quantise at `emit`.
  - Then, on the GPU and optional: VideoToolbox → `MetalImporter` → resize → XYZ/gamma/12-bit →
    ICT → 9/7 lifting → quantise, all on one wgpu device. Read back only the quantised
    coefficients. Expected gain about 10–15%, from CPU cores freed for Tier-1.
- **R3.3 Cooperative GPU Tier-1** (one SIMD group per code block). Only after R3.1/R3.2, and only
  with a Pro/Max GPU to test on.

**Not doing:** hand NEON or assembly for colour / DWT alone (about 4% at best). Moving
JPEG2000 into KetKino.

**Findings (2026-12-09):**
- **The machine was swapping, so these runs are not a baseline.** At 12 days of uptime it had
  7.7 of 8 GB swap in use and 7.4 GB in the compressor.
  - The same `bench_encoders` 2K 150 Mbit/s 48-frame run gave native 12.0 / 26.7 / 12.8 fps.
  - OpenJPEG gave 8.0–8.6 fps (logged baseline 18–19).
  - 16 frames gave native 35.1 fps.
  - **Check `sysctl vm.swapusage` before every timing run.**
- **`bench_t1` checksums changed.**
  - "full" is now `c9ad7cb13f7426ed` (240 ms/frame, 1781 KB).
  - Early stop is `b862cf5c5cc34b3d` (196 ms).
  - The old `5ddcff5332d1faa6` predates the round 2 changes. The times here are also inflated by
    the swapping.
  - Record new reference checksums from a clean run.
- **PSNR in `bench_encoders` is now 67.05 dB native / 67.12 OpenJPEG** (round 2 logged 66.03
  / 66.11). The figures moved since round 2; the gap is still −0.07 dB.
- **Early-stop waste at scene cuts.**
  - `KDCP_J2K_STATS` normally shows 83–88% of coded bytes kept.
  - After a cut where λ jumps 27 → 258, frames already in flight keep the old hint and keep
    only 50–53% for several frames. Frames encoded with no hint (the first of a run) keep
    about 65%.
  - Fix idea (R3.1.4): estimate λ for a frame from its own content before Tier-1, for example a
    quick λ from coefficient energy or from a few sampled blocks, instead of relying only on the
    previous frame. That also covers "a λ estimate for the first frames in flight" (round 2 idea
    3).
- Profile per frame under 8 threads (16 frames, swapping): DWT 9–29 ms, gather 0.1–0.9,
  Tier-1 92–134, rate control 4–11.

**R3.0 / R3.1.1 results (2026-12-09, after reboot):**
- **Machine:** 16 GB M1. After the reboot, swap still showed 1.7 GB in use and ~5.9 GB in the
  compressor (Docker Desktop's Linux VM autostarts), but `vm_stat` Swapouts stayed flat during
  `bench_t1` and the 2K run, so those numbers are clean. **The test is Swapouts not moving,
  not swap used being low.**
- **`bench_t1` reference checksums (4 frames, unchanged by R3.1.1):** full `c9ad7cb13f7426ed`
  (1781 KB/frame), early stop `b862cf5c5cc34b3d` (1328 KB), cut 30 `f37ad24eab3e5fdc`, cut 60
  `4023523b4e749883`. With `--frames 8` the short forms are f15f / 5078 / b4df / e645.
- **Column visits per 2K frame (full):** SP 4.7 M (39% empty), MR 4.7 M (47% empty), cleanup
  5.9 M (38% empty); 2.6 M cleanup columns take run-length mode, 95% of them "all zero".
- **R3.1.1 (active-column bitmask, kept):** each pass builds a 64-column bitmask per stripe
  branch-free and walks it with `trailing_zeros`. SP adds bit x+1 when column x gains a
  significant coefficient (its east neighbour gains a neighbour). Cleanup's pre-pass stores
  each column's `need` and clears VISITED for all columns, skipped ones included. Interleaved
  A/B, 8 frames, 3 rounds: full 173–177 → 171–172 ms, early stop 133–138 → 131.5–131.7, cut 30
  128 → 126–127, cut 60 100 → 98.5–99. Byte-identical.
- **NEON for the mask is not worth it.** Building the mask twice costs +2 ms/frame (~1.5%), so
  hand-written NEON could save ~1 ms at most. The portable version stays (Phase 9 needs it
  anyway).
- **Empty-column mispredicts were not the cost.** I expected 10–20 ms from them and got 2–4 ms.
  M1's branch predictor copes.
- **Profile by pass** (samply, full mode, line-0 samples charged to their pass): SP 45% of
  Tier-1, cleanup 29%, MR 23%, setup 3%. The hot lines are the `mq.encode` calls and the SP
  per-row eligibility loop: serial, symbol-by-symbol work that SIMD cannot widen.
- **What this means for R3.1.2/R3.1.3:** bit nibbles replace L1-resident `mags[k]` loads
  (32×32 block = 4 KB), so they are expected to give < 2%. The remaining Tier-1 lever is the
  serial MQ/modelling chain itself, which is what NEON can't help.

**R3.1.4: early-stop waste (2026-12-09).**
- **New `bench_encoders` options:** `--spots 0.3 --frames 192 --in-order` encodes one long
  stretch with cuts, scheduled like the pipeline (workers take the next frame in order).
  `--quality standard|high|maximum` picks the quality mode. The bench used to be Maximum only;
  the app defaults to Standard.
- **Maximum, 192-frame stretch (`KDCP_J2K_STATS`):** frames keep 76.6% of coded bytes on
  average. λ swings 2× between neighbouring frames, even inside a scene. 11 of 192 frames
  (post-cut) keep 41–45%, and there were 20 recoding rounds. A content-based λ estimate would
  win about 2–3% here, and only in Maximum.
- **Standard, same stretch:** every frame is floor-bound (budget λ 120–430 against floor 1024),
  so λ is known exactly. There were no recodes, yet frames kept only **71%**. **The waste comes
  from the fixed 0.5 margin, not from bad hints.** The scene-cut estimator would give Standard
  nothing, so it was not built.
- **Margin sweep, Standard (equal size via `KDCP_J2K_QUALITY_LAMBDA`):** margins 0.7, 0.75 and
  1.0 all sit on the same size/PSNR curve as 0.5, within 0.00–0.04 dB at equal size. A higher
  margin skips more planes and rate control keeps more of what's coded.
- **Kept:** Standard uses `floor_margin` 0.7 (`KDCP_J2K_FLOOR_MARGIN` overrides it). λ was
  re-matched to the old sizes: 2K 1024 → 990, 4K 1380 → 1150.

  | Case | Before | After |
  |---|---|---|
  | 2K scope Standard, 48 frames, 3 interleaved A/B pairs | 66.4–67.1 fps, 316 KB, 56.64 dB | 72.6–73.2 fps (+9%), 315 KB, 56.60 dB |
  | 2K 192-frame stretch | 54.2 fps, 469 KB, 55.17 dB | 60.3 fps, 467 KB, 55.12 dB |
  | 4K scope (upscaled) | 26.1 fps, 494 KB, 59.16 dB | 27.5–27.9 fps, 495–497 KB, 59.14–59.18 dB |
  | 4K flat native (`tearsofsteel_4k.mov`, calibration material) | 14.3 fps, 1045 KB, 53.92 dB | 14.6 fps (λ 1150), 1042 KB, 53.86 dB (that run swapped some, so its fps is rough) |
- **High keeps 0.5:** margin 0.7 cost it 0.12–0.15 dB at matched size, and its λ stays 256 / 345
  (now separate constants, no longer Standard × 0.25).
- **Maximum is unchanged:** the hint margin stays 0.5, since round 2 found 0.7/1.0 slower there
  because of recodes. 2K Maximum: 36.9 fps, 759 KB, 67.05 dB.
- **Gotcha: High and Maximum output varies slightly run to run** (517–521 KB, 61.53–61.62 dB
  at 2K High). The hint depends on which frame finished last. Compare those modes over 2–3
  runs, not one.

**R3.2: front end (2026-12-09).**
- **New `bench_frontend` example:** times each per-frame stage on one thread, the way a pipeline
  worker runs it (`RAYON_NUM_THREADS=1`).
- **Per frame before the change, ms (1 thread, Standard):**

  | Stage | 2K | 4K |
  |---|---|---|
  | crop + `to_f32` | 3.6 | 2.7 |
  | resize (Lanczos3) | 25.0 | 51.5 |
  | place | 3.0 | 9.3 |
  | **colour** | **18.7–25.9** | **75–80** |
  | encode | 90–128 | 200–210 |

  So the front end is 31% of a 2K frame and 41% of a 4K one. `bench_encoders` never saw this,
  because it prepares frames before timing. The round 3 plan assumed colour was 0.3% (from
  OpenJPEG's profile); it is 14% (2K) and 23% (4K).
- **Colour, what limited it:** the DCDM polynomial's serial multiply-then-add chain (~1.5
  ns/sample) and the 256 KB table gather (~0.9 ns/sample). Measured on one 4K frame, 1 thread:

  | Variant | ms | Output |
  |---|---|---|
  | current | 74–83 | reference |
  | vectorisable passes per row (indices / gather + matrix / DCDM) | 55–59 | identical |
  | hand NEON (`vld3q`/`vst3`, intrinsics) | 55 | identical |
  | **passes + fused multiply-add polynomial (kept)** | **33.5** | 0.0035% of codes differ, by 1 |
  | hand NEON + FMA | 45 | same as the kept variant |
  | 4097-entry table with interpolation | 49–62 | ≈1% differ, by 1 |

- **Kept:** `dcdm_encode_fast` uses `mul_add`, on aarch64 or x86 with the `fma` feature (plain
  arithmetic otherwise, so x86 builds without FMA can differ by one code at rounding
  boundaries). The converter runs three passes per row, groups of 16 rows per rayon task, and a
  fixed-size table, so lookups have no bounds checks. `fast_dcdm_matches_dcdm_encode` still
  passes. In the pipeline, colour is 2K 11.3 ms, 4K 44 ms.
- **Real `kdcp make`** (30 s of ToS, 2K scope Standard, 720 frames, 3 alternating pairs):
  23.8–24.3 → **25.0–25.3 fps (+4.5%)**, identical mean/peak bit rate.
- **NEON is not worth it here.** LLVM's auto-vectorised FMA code beat hand intrinsics by 25%,
  and intrinsics need an `unsafe` exception (`unsafe_code = "deny"`). Dropped, as the user asked
  if it didn't pay off.
- **Fusing colour into the DWT is not worth it.** Reusing the X'Y'Z' buffer (no allocation or
  page faults) made no measurable difference, and fusion would mainly save that. Page reclaims
  are ~2.9 K per 4K frame (~46 MB): the allocator already reuses most buffers.
- **FMA in the DWT lifting does nothing** (2K 8.3 ms, 4K 36.9 ms either way): it's
  memory-bound, so reverted. At 4K the DWT is 12% of a frame (28 MB planes per component).
- **u16 resize is no faster.** `fast_image_resize` 6.1 has NEON only for integer types (none
  for `F32x3`), but `U16x3` was no faster (2K 15.7 vs 18.5 ms, 4K 48 vs 46). It also changes
  1.1% of codes, by up to 228 near black. Dropped.
- **Real make phases (30 s clip):** picture 0–21.0 s (34.5 fps, CPU-saturated, 4.4 cores
  busy), then **sound 21.0–28.4 s: 26% of the make**, then hashing 0.2 s.
  - The ToS sound is MPEG audio decoded by `puremp3`, which panics or asserts on thousands of
    packets (caught, packets skipped).
  - Sound runs after picture, not alongside it.
  - This is outside R3.2 but is the biggest real-world lever found. Check whether it also
    decodes from the file start to reach the trim point.

**Sound: MP3 decoding was broken (2026-12-09).** Following up the 7.4 s sound phase:
- **No sound at all after a seek.** `bench_audio` (new example: one seek, then in order, like
  the sound pass) gave **0 audio blocks** after seeking to 180 s in ToS, and spent 8 s failing
  through every packet to the end of the file. **Every DCP made from an MP3 source with a trim
  had a silent sound track.**
  - Cause: after the seek, the first frames need bit-reservoir data that wasn't decoded, and
    puremp3 panicked (`decoder.rs:320`, negative index).
  - `Mp3Decoder::send` then returned early without clearing its byte feed, so every later packet
    was misaligned ("Only MPEG Layer III", `!mixed_block` assertions) and it never recovered.
- **Glitches even without a seek.** Decoded from the start, puremp3 got **55 of 380 frames
  wrong** (down to 4 dB SNR against ffmpeg; the median frame was 121 dB). It did the same fed
  one continuous stream, so this is puremp3 itself (mixed/short blocks), not the wrapper.
- **Fix:** `ketkino-codec/src/mp3.rs` now uses **nanomp3** (a safe pure-Rust port of minimp3,
  MIT OR Apache-2.0, like Ketkino; puremp3 removed).
  - It holds back one packet, because a frame is recognised once the next header is seen.
  - Packet timestamps carry over, extrapolated for frames that don't start on a packet.
  - Frames that can't be decoded become silence of the frame's length. The sound pass
    concatenates samples and ignores timestamps, so dropping a frame would shift the rest of
    the audio out of sync.
  - Symphonia (MPL-2.0) was not used: it would add a licence obligation to the MIT bundle.
- **Seek fixes in `kdcp-media`:**
  - Audio-only seeks land 0.25 s early (`AUDIO_PREROLL_SECONDS`), so the reservoir is full at
    the target.
  - Audio is now cut at the exact target (`audio_from`). Before, it used video's half-frame
    tolerance, so **every trimmed movie's sound started ~21 ms (half a frame at 24 fps) early**,
    whatever the codec.
- **Result on ToS** (against ffmpeg, interleaved f32):

  | Case | Before | After |
  |---|---|---|
  | from 0 s, 10 s | 22.6 dB, 55/380 frames bad | **127.7 dB, 0 bad** |
  | seek to 180 s, 30 s | no audio, 8.0 s | **127.6 dB, 0 bad, lag 0, 0.46 s** |

- **Real `kdcp make`** (same 30 s ToS project, 2 alternating pairs): **28.6–29.7 s → 20.9–21.0 s
  (24.2–25.2 → 34.3–34.4 fps, +37%)**, picture identical. The DCP's sound track, unwrapped with
  `asdcp-unwrap` and measured with sox: **before peak 0.000000 (silent), after peak 0.37 / RMS
  0.065.**
- **Tests:**
  - `mp3_with_transients_in_mov_matches_ffmpeg` (ketkino oracle, new corpus file
    `gen/mp3_transients.mov`): old code 13.3 dB, fail; new 129.2 dB.
  - `mp3_audio_after_a_seek_matches_ffmpeg_from_the_exact_time` (kdcp-testkit `media.rs`):
    start time within 1 µs of the target, SNR > 90 dB.
  - The old `mp3_matches_ffmpeg` test used a pure sine, which puremp3 decodes correctly, so it
    never caught this.

**R3.2: resize (2026-12-09).**
- **Before:** `fast_image_resize` 6.1 does `F32x3` in plain scalar code (f64 sums, one channel
  at a time; it has SIMD only for integer pixels), and `resize` copied the whole source first
  to get the mutable buffer that `from_slice_u8` wants.
- **Now (`kdcp-image/src/resize.rs`):** our own separable Lanczos3.
  - The weights are built exactly as `fast_image_resize` builds them (Pillow's method: window
    3 × max(scale, 1) each side, zero end weights trimmed, normalised in f64), then stored in
    f32.
  - Each output row is made with no intermediate image: a vertical pass sums whole source rows
    into one row buffer (vectorises fully), then a horizontal pass filters that buffer.
  - The horizontal pass sums each pixel as 4 lanes (R, G, B and the next pixel's R) with FMA,
    4 pixels per step, with the window length fixed at compile time (7, 9, 11, 13, 15; other
    sizes fall back to a plain loop). Groups of 16 output rows per rayon task.
- **Speed, one thread, ms per frame:**

  | Case | Old | New |
  |---|---|---|
  | 1920×800 → 2048×853 (2K scope) | 17.8 | 11.2 (1.6×) |
  | 1920×800 → 4096×1707 (4K scope) | 46.2 | 27.2 (1.7×) |
  | 4096×1714 → 2048×857 | 52.8 | 22.1 (2.4×) |
  | 3840×2160 → 2048×1152 | 64.7 | 27.3 (2.4×) |

- **Real `kdcp make`** (same 30 s ToS project, Standard, Swapouts unchanged):
  - 2K scope, 2 alternating pairs: **20.7–20.8 s → 18.5–18.7 s (34.6 → 38.4–38.8 fps, +11%)**.
  - 4K scope, 1 pair: **53.2 s → 48.7 s (13.5 → 14.8 fps, +10%)**.
  - Mean/peak bit rates identical (2K 90.9/169.4, 4K 150.3/248.1 Mbit/s).
  - The make gains more than the 1-thread front-end numbers suggest, probably because the old
    path also copied every source frame and touched more memory under a full machine.
- **Output:** within 2e-6 of `fast_image_resize` (test `matches_fast_image_resize`: noise plus
  hard edges, up, down, large down, one axis unchanged, odd and 1×1 sizes). A 12-bit code step
  is about 2.4e-4, so codes can only change at rounding boundaries.
- **What didn't work** (all measured, all slower):
  - The first 4-lane attempt: LLVM saw the 4th lane was never stored, dropped it and went back
    to scalar code. Storing all 4 lanes over the next pixel's red is what keeps it vector.
  - One pixel at a time was bound by its 7-long FMA chain; 4 pixels per step overlap the chains.
  - Hand NEON (`vfmaq_n_f32`, 1 or 2 sums per pixel, overlapping or 3-lane stores): 15–30%
    slower than the auto-vectorised code. It also needs an `unsafe` call into a
    `#[target_feature(enable = "neon")]` function. Dropped.
  - Filtering horizontally first is no cheaper for upscales: the vertical pass at the 4096
    output width costs what the horizontal pass saves.
- `fast_image_resize` stays for the bilinear 16-bit preview resize.

**R3.1.5: λ estimate for Maximum and High (2026-12-09).**
- **Problem:** Maximum has no λ floor, so its early stop used the previous frame's λ × 0.5.
  λ swings 2× between neighbouring frames and jumps at cuts, so frames kept only ~76% of the
  bytes they coded and there were ~20 recoding rounds per 192 frames.
- **Now (`Estimate` in `native/encoder.rs`; Maximum, and High at 2K, see below):**
  1. One code-block in 8 (every 8th job, so every band is sampled) is coded first, down to
     ¼ of the previous frame's λ.
  2. Rate control on those blocks alone, against their share of the budget by area, estimates
     this frame's λ.
  3. The other blocks stop at margin × the estimate: **0.6 at 2K, 0.5 at 4K**.
  4. Recoding still catches blocks that stopped too early. If λ falls more than 4× in one
     frame, the sample is too short to show it, the estimate comes out near 0 and the frame is
     coded in full (safe, just slow).
  - `encode_frame_with`'s recode cut is now a closure, since the cut is only known after the
    sample. A sampled block can have stopped above the cut, so the larger of the two is
    recorded for the recode check.
  - `KDCP_J2K_ESTIMATE=0` turns it off; `KDCP_J2K_ESTIMATE_EVERY`, `_MARGIN` and `_SAMPLE_CUT`
    tune it. `KDCP_J2K_STATS` prints final, estimated and hint λ per frame.
- **Estimate accuracy** (final λ / estimate, 192-frame 2K stretch with cuts): sample 1 in 16,
  5–95% range 0.69–1.26, worst 0.55; 1 in 4, 0.88–1.23, worst 0.78. Median ≈ 1.0. Combining
  with the hint (min or geometric mean) was no better.
- **Sweep** (2K Maximum, 150 Mbit/s, 192-frame stretch; old hint 40.0–40.6 fps, kept 76.5%,
  ~20 recode rounds):

  | Sample, margin | fps | Kept | Recode rounds | PSNR |
  |---|---|---|---|---|
  | 1/16 coded in full, 0.5 | 40.3 | 74% | 0 | 60.36 |
  | 1/16, 0.5 | 42.0 | 79% | 0 | 60.36 |
  | 1/4, 0.7 | 43.1–43.4 | 83.5% | 19–20 | 60.34 |
  | **1/8, 0.6 (kept)** | **44.3** | **84.5%** | **0** | **60.35** |
  | 1/8, 0.65 | 44.1 | 85.5% | 21 | 60.34 |
  | 1/4 or 1/8, 0.75–0.8 | 37.8–39.3 | 77–80% | 89–125 | 60.34 |

  Above about 0.7, blocks stop right at the λ where they'd be selected and get recoded: the
  per-plane early-stop rule needs more slack than the estimate's error alone.
- **Standard 48-frame bench, 3 interleaved pairs:** 2K 37.9–39.5 → 40.6–42.0 fps (+5–7%),
  67.05 → 67.04 dB.
- **4K:** margin 0.6 gave +7–10% but cost 0.06–0.07 dB (67.94 → 67.87), and coding the sample
  in full didn't help, so the loss is the margin itself. Maximum is about quality, so 4K uses
  0.5: on the 48-frame bench it's neutral (pairs +8% and −5%), and on a 64-frame stretch with
  cuts 16.5–16.8 → 17.9–18.2 fps (+8%), 61.74 → 61.73 dB, recode rounds 10–13 → 0.
- **Real `kdcp make`** (30 s ToS, scope, Maximum at the default 250 Mbit/s, Swapouts flat):
  2K 31.5–31.7 s → 30.6–30.7 s (22.8 → 23.5 fps, +3%); 4K 62.0 s → 57.1 s (11.6 → 12.6 fps,
  +8.6%). Bit rates identical. At 250 Mbit/s more of each block is kept anyway, so 2K gains less
  than at 150.
- **Gotcha:** a 192-frame 4K `bench_encoders` run holds ~8 GB of frames and swaps (Swapouts
  jumped 0.55 M); use 64 frames at 4K.
- **Test:** `early_stop_keeps_quality_close` also runs the estimate with no hint, a hint 10×
  too high and one 10× too low, for Maximum and for High (2K): within budget, λ within 5%, PSNR
  within 0.5 dB of full coding.
- **High (added the same day, user request):**
  - High has a λ floor (256 at 2K, 345 at 4K), so the estimate only helps frames the budget
    pushes above it. On the 192-frame 2K stretch at 150 Mbit/s, 117 of 193 frames were.
  - The sample is coded to the larger of ¼ × hint and the floor's cut (floor × 0.5), so a
    floor-bound frame's sample costs nothing extra. The cut is the larger of margin × the
    **unclamped** estimate and the floor's cut, so floor-bound frames keep floor × 0.5.
    Clamping the estimate to the floor first made them use floor × 0.6, which cost 0.05 dB on
    the 48-frame bench (mostly floor-bound frames), as round 3 found for High's floor margin.
  - **2K, 192-frame stretch** (old hint 43.0–44.0 fps, 735 KB, 59.94 dB, kept 79%, no recodes
    either way): margin 0.5 was slower (42.6–43.4) at 738 KB / 59.99 dB; 0.55 44.8; **0.6
    45.2–45.5 fps (+3–5%), 736 KB, 59.96 dB, kept 83% (kept)**; 1/16 at 0.6 the same within
    noise.
  - **2K, 48-frame bench, 3 pairs:** equal within noise (50.9–54.2 vs 47.6–52.7 fps), 521 KB,
    61.62 dB both.
  - **4K, 64-frame stretch:** hint 19.4–19.5 fps, 61.22 dB; estimate 0.5 18.6 (slower), 0.6
    19.6 (−0.01 dB). No gain, so **High at 4K keeps the hint** (`Estimate::new` returns None).
  - **Real `kdcp make`**, 2K scope High (default bit rate), 2 pairs: 24.3–25.2 s → 23.7 s
    (28.6–29.6 → 30.4 fps, +3–6%), mean 150.9 Mbit/s both.

**R3.3: GPU Tier-1, go/no-go on the M1 (2026-12-09).**
- **Why a probe first:** a cooperative kernel (one SIMD group per block, lanes building
  contexts in parallel) still runs the MQ coder serially per block. Timing MQ alone on the GPU
  gives a floor for any such kernel, assuming all the context modelling were free.
- **Probe:**
  - Feature `mq-trace` (kdcp-j2k, off by default; kdcp-testkit forwards it) records each
    `MqEncoder::encode` symbol per thread.
  - `gpu/probe.rs` + `probe.wgsl` run only the MQ coder over those symbols, in two layouts: one
    lane per block, and one 32-lane workgroup per block with one lane coding.
  - Example `gpu_mq_probe` (needs `--features mq-trace`) records real ToS frames, checks every
    GPU and CPU-replayed codeword byte for byte against Tier-1 (0 mismatches), and times
    everything.
- **Results, per 2K frame (4 ToS frames, 5424 blocks, Swapouts flat):**

  | | Full coding (18.6 M symbols) | Early stop λ 15 (14.3 M) |
  |---|---|---|
  | CPU Tier-1, 1 thread | 181 ms | 148 ms |
  | CPU MQ replay, 1 thread / all threads | 99 / 18.4 ms | 76 / 13.8 ms |
  | CPU rate estimate only (context states + cost table), 1 thread | 92 ms | 70 ms |
  | **GPU MQ, one lane per block** | **18.0 ms** | **15.0 ms** |
  | **GPU MQ, one SIMD group per block (cooperative layout)** | **83 ms** | **64 ms** |
  | CPU Tier-1, all threads, alone → with the GPU busy | 36.9 → 38.0 ms | 29.0 → 29.5 ms |

- **Cooperative kernel: no-go on this M1.** Its floor (64–83 ms/frame, with modelling free) is
  4–5× the CPU's all-core Tier-1 time per frame (~16 ms in the real encoder, ~29 ms here
  without its frame-level parallelism). It could add at most a small fraction of a frame's
  worth of throughput.
- **New finding: the MQ coder runs well with one lane per block** (18 ms/frame, about all 8 CPU
  cores' worth): MQ diverges little. The 2026-10 spike was slow because of the context
  modelling, not MQ.
- **So, CPU modelling + GPU MQ? Also not worth it:**
  - Early stop needs each pass's byte count while coding. A CPU-side estimate from the context
    states costs about as much as the MQ coder itself (92 vs 99 ms): the per-context state chain
    is the cost, not the byte output.
  - Without early stop the CPU models ~30% more symbols at Maximum, and far more at Standard,
    which skips the most planes.
  - The GPU caps it: full 2K MQ at 18 ms/frame ≈ 55 fps, and ~13 fps at 4K, below the CPU's
    ~18 fps there. And 37 MB of symbols per 2K frame would have to be handed over.
- **GPU load barely slows the CPU now** (2–3%), unlike the hybrid of 2026-10. That is no
  longer the obstacle; the M1's GPU size is.
- **On a Pro/Max/Ultra Mac** (16–80 GPU cores against 8 here), re-run first:
  `cargo run --release -p kdcp-testkit --features mq-trace --example gpu_mq_probe -- --media
  <ToS 1080p> --frames 4`. The cooperative floor scales with GPU cores. If it falls well
  below the CPU's per-frame Tier-1 time there, the cooperative kernel is worth building.

## Round 4 log: Metal front end (plan Phase 14, from 2026-12-31)

M1 Mac mini, 8 cores, 16 GB. **Not freshly booted** (3 days up, 7.6 GB of old swap in use), but
Swapouts did not move during any run below. Real makes are 30 s of Tears of Steel at 2K Scope
150 Mbit/s and 15 s of the 4K master at 4K Scope 250 Mbit/s (shorter than the plan's 60 s, as in
round 3), without verification, with an empty frame cache, one after the other.

**M0. Baseline**
| | Standard | Maximum |
|---|---|---|
| 2K make | 36.6–36.7 fps | 30.1 |
| 4K make | 8.7–9.0 fps | 9.3 |

- `bench_encoders` (all cores, Standard): 2K 65.0 fps (OpenJPEG 17.1), 4K 15.1 (OpenJPEG 2.7).
- `bench_frontend` (1 thread, ms per frame): 2K crop 2.7, resize 8.8, place 2.2, colour 11.2, encode
  96.4 = 121.3. 4K 11.1, 36.3, 8.8, 45.0, 280.9 = 382.0. With ICT and DWT (about 10 and 37 ms, inside
  "encode") the front end is about 29% of a 2K frame and 36% of a 4K frame.

**M1. Ceiling probe: go.** Build feature `frontend-probe`, `KDCP_J2K_FRONTEND=probe-cpu|probe-gpu`.
Both encode the same stored coefficients; `probe-cpu` also runs the whole front end on every frame.
Three interleaved pairs each (ranges):
| | front end on the CPU | free | gain |
|---|---|---|---|
| 2K Standard | 36.8–37.1 fps | 60.4–61.2 | **+65%** |
| 2K Maximum | 29.8–30.2 | 41.8–42.8 | **+42%** |
| 4K Standard | 9.2–9.6 | 16.8–17.3 | **+81%** |
| 4K Maximum | 8.6–8.8 | 16.5–17.4 | **+94%** |

Far over the +15% gate, and more than the share of one-thread time suggests: with 8 frames in flight
the front end also takes memory bandwidth from Tier-1.

**M2. Kernels: go** (`kdcp-j2k/src/gpu/frontend.{rs,wgsl}`, `bench_gpu_frontend`). wgpu, no native Metal.
- **Design:** the DWT is a convolution (9 inputs give one low and one high output), not lifting: no
  barriers between steps. Quantisation is part of its last pass. The coefficient buffer is mapped
  (`MAPPABLE_PRIMARY_BUFFERS`) and Tier-1 reads it in place, so there is no readback copy.
| | 2K | 4K | gate |
|---|---|---|---|
| GPU per frame, three in flight | 5.5 ms | 23.2 ms | 50 ms (4K) |
| CPU per frame (upload, submit, wait) | 1.4 ms | 3.7 ms | 20% of the CPU front end |
| Coefficients that differ after truncation | 0.045% | 0.044% | |
| PSNR against the CPU path, worst frame | −0.002 dB | −0.001 dB | 0.02 dB |
| Size | −0.003% | −0.001% | 0.5% |

**M3. In the pipeline** (`kdcp-pipeline/src/gpu.rs`). Three frames on the GPU, three extra workers.
Uploads and results have separate buffer pools. The cache key names the front end. Any GPU error hands
the rest of the job to the CPU. Keeping VideoToolbox surfaces on the GPU was dropped: 4% at best.

**M4. Keep it.** Real makes from frame 5280 (480 frames at 2K, 192 at 4K), one run each, no swapping:
| | CPU | GPU | gain |
|---|---|---|---|
| 2K Standard | 35.0 fps | 59.0 fps | **+69%** |
| 2K Maximum | 29.4 | 41.5 | **+41%** |
| 4K Standard | 9.4 | 15.6 | **+66%** |
| 4K Maximum | 9.6 | 14.6 | **+52%** |

- Three earlier interleaved pairs of 30 s (2K) and 15 s (4K) agree: +61%, +42%, +59%, +56%.
- **Five minutes at 4K:** GPU 18.0 fps over 4,300 frames, CPU 9.3 over 2,700. At the same point (2,600
  frames) 16.7 against 9.3. Neither slowed down; no thermal warnings.
- **Nearly the whole film at 2K Standard on the GPU** (17,000 frames, 4 min 15 s): 66.6 fps, and the running average
  stayed at 72–76 fps from the first minute on. The CPU was not run over the same length.
- **Quality against the CPU path, worst frame:** 2K −0.004 dB (Standard), −0.005 (Maximum); 4K −0.0005 at both. Size
  within 0.004%. (`bench_gpu_frontend --quality standard` used to run Maximum; fixed.)
- **Oracles:** ClairMeta, dcpverify and our verifier pass all nine DCPs. dcpverify's only remark, frames close to
  250 Mbit/s at 4K, is as common on the CPU's (76 and 76 frames; 92 and 93). OpenJPEG decodes all 4,300 long-run frames.
- **Watch out:** always run long tests under a swap limit (plan.md §14, the kernel panic).

## Resume here

**Round 4 (2026-12-31) is done:** the front end is on the GPU, so the CPU's time is now nearly all Tier-1 and
rate control. The next gain has to come from there (item 4 below).

**Round 3 (2026-12-09), after R3.0, R3.1.1, R3.1.4, R3.1.5, R3.2 (colour, resize), R3.3 (no-go
on the M1) and the MP3 fix:**
1. **Where a 2K frame goes now** (`bench_frontend`, 1 thread, 112.8 ms): encode 89.0 ms (79%),
   colour 11.0 (10%), resize 8.6 (8%), crop + `to_f32` and place 4.2 (4%). The encoder is the
   lever again.
2. **Sound alongside picture:** under 1% left to win (the make is 18.7 s for an ~18.5 s
   picture pass). Not worth it.
3. **GPU Tier-1:** closed on the M1. On a Pro/Max Mac, run `gpu_mq_probe` first (see R3.3).
4. **Round 3 is done.** What's left is CPU Tier-1 itself: the serial modelling and MQ chain
   (round 2's idea 1, a modelling redesign) is the only big lever, and it is uncertain.
5. Before any timing run, check that `vm_stat` Swapouts doesn't move during the run.

**Phase 8 round 2 status (2026-10-09):** 2K 36.3–37.0 fps = **2.0× OpenJPEG** (target ≥38 fps
absolute: ~3% short, within machine noise); 4K 13.7 fps = **2.25×** (target ≥13 met). Quality
−0.07/−0.10 dB. Next ideas, by expected value:
1. Tier-1 modelling redesign (the remaining big lever, uncertain): e.g. per-column lookup of
   all 4 rows' contexts for SP/cleanup, fewer per-coefficient RMWs in `significant_except_own`.
2. Rate control/T2 remainder (5 ms single-thread): per-block hull allocation, packet copies.
3. A λ estimate for the first frames in flight (helps short clips and benchmarks).

**Older notes (Phase 2.5 close), in order.** Status (2026-10-09, end of session):
- 2K: 27.9 fps (1.56×), −0.08 dB. 4K: 9.6 fps (1.7×), −0.10 dB. Quality is well in spec.
- Targets: ≥38 fps 2K, ≥13 fps 4K.
- Re-profile first with the samply recipe above. Earlier note: ≈1.4× OpenJPEG at 2K, and the target is 2× (≥38 fps).
Tier-1 must get to about 80 ms/frame single-thread.
1. Tier-1 modelling (about 2/3 of Tier-1):
   - Per-symbol costs: `set_significant` does 8 read-modify-writes.
   - The `bit == 1` branch mispredicts.
   - SP recomputes eligibility per row.
   - Ideas: column-level precomputed bit-plane nibbles, i.e. pack the 4 rows' bits for plane p
     from `mags` once per plane per column.
2. Smarter early stop: decide per pass, not per plane, and skip coding MR/cleanup passes of the
   final plane when predicted useless.
3. MQ byte-out: the `n ≥ CT` branch mispredicts about once per byte. A 64-bit C with delayed
   byte output is possible, but its carry/0xFF equivalence needs care; the tests catch errors.
4. DWT (21 ms): NEON/column blocking; gather + rate control (12–20 ms).
5. 4K run (`--res 4k`) once 2K improves.

### Older resume notes (route decision)

**Decided 2026-10-09: option B.** (The options as they were presented follow, for the record.) The GPU spike works but is slower than the CPU on the M1.
Options presented to the user:
- **A. Cooperative GPU kernel:** a research-heavy redesign with an uncertain payoff on the
  M1; larger Macs might benefit.
- **B. CPU encoder deep optimisation** (recommended): Kakadu-class CPU encoders are known to
  be several times faster than OpenJPEG. Predictable, and it helps every Mac.
  - SIMD Tier-1 helpers.
  - Stripe-column bitmask tricks: test 4 coefficients at once, skip empty runs.
  - Fixed-point and LUT distortion.
  - Better early stop: per-pass prediction.
  - Within-frame parallelism.
- **C. Accept parity now**, move to Phase 3, and continue speed work in Phase 8.

The GPU code stays in the tree (`kdcp-j2k` feature `gpu`, `GpuEncoder`, `bench_encoders
--encoders gpu`, env `KDCP_GPU_SHARE`). It's tested for byte-identity and is not used by
default.

*(Older notes kept below.)* **2.5b is done; 2.5c reached parity (17.6 vs about 18 fps).** Next, 2.5d, the GPU front end.
1. Add `wgpu` to `kdcp-j2k` behind a `gpu` cargo feature (default on for macOS).
   `kdcp_j2k::gpu::GpuContext` holds the device/queue and compiled pipelines, created once.
2. WGSL kernels:
   - Upload of interleaved u16 X'Y'Z' → DC shift + ICT into 3 f32 planes.
   - Vertical and horizontal 9/7 lifting per level (same maths as `dwt.rs`, K/2 high-pass).
   - Quantisation (÷Δ per band) into code-block-ordered buffers for Tier-1.
3. Test: GPU coefficients must equal the CPU `forward_2d` within 1e-3 relative (float order
   differs), and the end-to-end codestream (GPU front end + CPU T1) must decode in OpenJPEG
   with PSNR within 0.05 dB of CPU native.
4. Bench `--encoders gpu-hybrid`, then go to 2.5e (Tier-1 in WGSL: one invocation per
   code-block first; must be byte-identical to `t1::encode_block` with `stop_below = None`).

**Deferred CPU ideas (2.5c leftovers):**
- Distortion via a LUT (OpenJPEG nmsedec-style) instead of f64 maths per coefficient.
- Fixed-point magnitudes (drop `absval`), and skipping all-zero stripes quickly.
- Within-frame code-block parallelism for single-frame latency.

The old step list is kept below for reference.

 Ideas, in expected
order of payoff; profile first (`sample` on `bench_encoders --encoders native --repeat 6`):
1. **Packet assembly is O(blocks × packets).** `assemble_tile_parts` scans every block for
   every precinct-band, and rate control can call it several times. Index blocks by
   (comp, res, band, precinct) once.
2. **Tier-1 micro-optimisation:**
   - Pack the flags so neighbour significance comes from a few words (OpenJPEG-style flag
     words with neighbour bits).
   - Use lookup tables for the ZC and SC contexts.
   - Avoid closures and bounds checks in the inner loops.
   - Keep `mags` and signs in i32.
3. **Skip passes that rate control will throw away:**
   - Estimate λ before Tier-1, from the previous frame's λ or a quick low-precision pass.
   - Stop coding a block once its passes are certainly below λ.
   - Keep a margin, and re-code if the budget isn't met.
4. **DWT:** process several columns at once (cache-friendly vertical lifting) and use NEON.
5. **Within-frame parallelism** (code-blocks across rayon) for single-frame latency. It
   doesn't change batch throughput in `bench_encoders`, which already runs frames in
   parallel.

The old step list is kept below for reference.

1. 2.5b: start `kdcp_j2k::native` (pure-Rust Part 1 encoder). Order of work:
   1. Codestream writer + bit I/O.
   2. ICT + 9/7 DWT with inverse round-trip tests.
   3. Quantisation with DCI step sizes (match OpenJPEG's QCD so decoders agree).
   4. MQ coder (test against the standard's test sequence).
   5. Tier-1 passes (verify by decoding single code blocks with OpenJPEG).
   6. Tier-2 CPRL + tag trees.
   7. Exact PCRD rate control.
   8. Add `native` to `bench_encoders` and the oracle tests.

# GPUa: Phase 2.5 working log (fast JPEG2000 encoder)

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
| 2.5d GPU front end (ICT/DWT/quant) | not started | |
| 2.5e GPU Tier-1 | **spike done 2026-10-08: correct but slow** | Byte-identical to CPU; GPU-only 7.4 fps vs CPU 16 fps on M1; hybrid split slower than CPU. **Awaiting user decision** (see Resume here) |
| 2.5f Pipeline + integration | not started | |
| 2.5g Report | not started | |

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

## Resume here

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

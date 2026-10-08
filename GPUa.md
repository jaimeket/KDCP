# GPUa: Phase 2.5 working log (GPU JPEG2000 encoder)

> **If you are an agent picking this up:** read `plan.md` §0 and Phase 2.5 first, then this file
> from top to bottom. This file is the detailed, step-by-step state of Phase 2.5. `plan.md`
> holds the plan; this file holds where we are, what we measured and what we learned.
> **Update it after every step** (and commit it) so work never restarts from zero.

## Status

| Step | Status | Notes |
|---|---|---|
| 2.5a Baseline + test material | in progress | |
| 2.5b Native CPU encoder: correctness | not started | |
| 2.5c Native CPU encoder: speed | not started | |
| 2.5d GPU front end (ICT/DWT/quant) | not started | |
| 2.5e GPU Tier-1 | not started | |
| 2.5f Pipeline + integration | not started | |
| 2.5g Report | not started | |

**Current step:** 2.5a. **Next action:** see "Resume here" at the bottom.

## Targets (from plan.md Phase 2.5)

- **Conformance:** zero findings from ClairMeta, dcpverify and our verifier. Every frame decodes
  in OpenJPEG.
- **Quality:** PSNR within 0.3 dB of OpenJPEG at the same byte budget.
- **Speed (M1, 2K Flat, 150 Mbit/s, real footage):** ≥3× the OpenJPEG all-core baseline, with
  a stretch goal of ≥24 fps.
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
| 2026-10-08 | OpenJPEG 2.5.3 (vendored, cc opt 2) | synthetic noise (worst case) | 2K Flat | 150 | 5.9 | Phase 1 bench; 0.85 s/frame single core |

## Decisions

- 2026-10-08: The encoder lives in `kdcp-j2k` (`native` + `gpu` modules) behind `J2kEncoder`.
  GPU via wgpu/WGSL on Metal.
- 2026-10-08: HTJ2K (Part 15) is not allowed (DCI requires Part 1).

## Findings / gotchas

- JPEG2000 for DCI must have **MCT = 1** (the ICT on X'Y'Z'). libdcp's verifier rejects MCT = 0.
  Learned in Phase 2.

## File map (what exists for this phase)

- `src/crates/kdcp-j2k/src/openjpeg.rs`: the current encoder (FFI to OpenJPEG).
- `src/crates/kdcp-j2k/src/inspect.rs`: codestream parser + DCI checks (reuse for our encoder).
- `src/crates/kdcp-j2k/benches/encode.rs`: criterion benchmark.

## Resume here

1. 2.5a: write `cargo xtask fetch-media`, download CC-BY footage, benchmark OpenJPEG on real
   footage at 2K/4K and 150/250 Mbit/s, and try `-O3`/`-mcpu=native` for OpenJPEG.

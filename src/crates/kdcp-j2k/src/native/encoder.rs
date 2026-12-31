//! The native encoder: X'Y'Z' 12-bit frame → DCI JPEG2000 codestream.

use super::dwt::forward_2d_from;
use super::layout::{Band, Resolution, codeblocks, resolutions};
use super::quant::{ICT_NORMS, Step, band_norm};
use super::t1::{CodedBlock, encode_block, resume_block};
use super::t2::{BlockContribution, encode_packet};
use super::visual::band_weight;
use crate::{Error, J2kEncoder, J2kParams, Profile, Result, Xyz12Image};

const PRECISION: u32 = 12;
/// Guard bits (QCD): RDD 52 (Bv2.1) wants 1 in a 2K codestream and 2 in a 4K one.
fn guard_bits(profile: Profile) -> u32 {
    match profile {
        Profile::Cinema2K => 1,
        Profile::Cinema4K => 2,
    }
}
pub(super) const CB_EXP: u32 = 5; // 32×32 code-blocks

/// Our own pure-Rust JPEG2000 Part 1 encoder (DCI cinema profiles).
///
/// Keeps the last frame's rate-control threshold (λ) as a hint, so Tier-1 can skip bit-planes
/// that rate control is going to discard. Share one encoder across all frames (and threads) of a
/// job. The hint only affects speed; output is checked and re-encoded in full if it was wrong.
#[derive(Debug, Default)]
pub struct NativeEncoder {
    /// f64 bits of the last frame's λ (0 = none yet).
    lambda_hint: std::sync::atomic::AtomicU64,
}

/// Fraction of the predicted λ below which a bit-plane is skipped. Smaller = safer, slower.
/// Fraction of the previous frame's λ used as the early-stop threshold (`KDCP_J2K_SKIP_MARGIN`
/// overrides it for tuning). 0.5 measured best with the 0.25 decay (GPUa.md).
pub(crate) fn skip_margin() -> f64 {
    static M: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *M.get_or_init(|| {
        std::env::var("KDCP_J2K_SKIP_MARGIN")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.5)
    })
}

/// Fraction of a quality floor λ used as the early-stop threshold. Unlike the hint, the floor is
/// known in advance, so the margin only has to cover the per-plane slope estimate. Standard
/// uses 0.7: at equal file size it matched 0.5's PSNR within 0.05 dB and was 5–10% faster
/// (GPUa.md, round 3). High keeps the 0.5 of the hint (0.7 cost it 0.1 dB). Set
/// `KDCP_J2K_FLOOR_MARGIN` to override Standard's for tuning; a skip margin ≤ 0 disables both.
pub(crate) fn floor_margin(quality: crate::Quality) -> f64 {
    static M: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    if skip_margin() <= 0.0 || quality != crate::Quality::Standard {
        return skip_margin();
    }
    *M.get_or_init(|| {
        std::env::var("KDCP_J2K_FLOOR_MARGIN")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.7)
    })
}

/// Early stop for the budget-bound modes, Maximum (no λ floor) and High (λ floor, but busy
/// frames go above it). They used to rely on the previous frame's λ alone, which swings 2×
/// between neighbouring frames and jumps at cuts, so frames kept only ~76% of what they coded
/// and needed recoding rounds (GPUa.md, round 3). Instead, one code-block in `every` is coded
/// first, down to `sample_cut` × the previous frame's λ, or the floor's cut if higher (cheap,
/// and safe unless λ falls 4× in one frame: then the estimate comes out near 0 and the frame is
/// coded in full). Rate control on those blocks alone, against their share of the budget,
/// estimates this frame's λ to within about ±25%; the other blocks stop at `margin` × that
/// estimate (never below the floor's cut). Recoding still catches blocks that stopped too
/// early.
///
/// `KDCP_J2K_ESTIMATE=0` turns it off (hint as before); `KDCP_J2K_ESTIMATE_EVERY`,
/// `_MARGIN` and `_SAMPLE_CUT` override the defaults for tuning.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Estimate {
    every: usize,
    margin: f64,
    sample_cut: f64,
    /// Early-stop λ from the quality's floor alone (floor × [`floor_margin`], 0 = no floor).
    floor_cut: f64,
}

impl Estimate {
    /// For Maximum, and High at 2K (Standard is always at its floor, so it has nothing to
    /// estimate; High at 4K gained nothing over the hint). 1 block in 8. Maximum's margin is 0.6
    /// at 2K (+5–10%, −0.01 dB) and 0.5 at 4K, where 0.6 cost 0.07 dB while 0.5 still gains ~8%
    /// on footage with cuts. High at 2K uses 0.6 for frames above its floor.
    fn new(params: &J2kParams) -> Option<Self> {
        use crate::Quality;
        let e = Self::from_env()?;
        let margin = match (params.quality, params.profile) {
            (Quality::Standard, _) | (Quality::High, Profile::Cinema4K) => return None,
            (Quality::Maximum | Quality::High, Profile::Cinema2K) => 0.6,
            (Quality::Maximum, Profile::Cinema4K) => 0.5,
        };
        let floor = params.quality.lambda_floor(params.profile).unwrap_or(0.0);
        Some(Estimate {
            margin: e.margin.unwrap_or(margin),
            every: e.every,
            sample_cut: e.sample_cut,
            floor_cut: floor * floor_margin(params.quality),
        })
    }

    fn from_env() -> Option<EstimateEnv> {
        static E: std::sync::OnceLock<Option<EstimateEnv>> = std::sync::OnceLock::new();
        *E.get_or_init(|| {
            let var = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<f64>().ok());
            if var("KDCP_J2K_ESTIMATE") == Some(0.0) || skip_margin() <= 0.0 {
                return None;
            }
            Some(EstimateEnv {
                every: var("KDCP_J2K_ESTIMATE_EVERY").map_or(8, |v| v.max(1.0) as usize),
                margin: var("KDCP_J2K_ESTIMATE_MARGIN"),
                sample_cut: var("KDCP_J2K_ESTIMATE_SAMPLE_CUT").unwrap_or(0.25),
            })
        })
    }
}

/// [`Estimate`] settings read once from the environment (margin: `None` = by profile).
#[derive(Clone, Copy, Debug)]
struct EstimateEnv {
    every: usize,
    margin: Option<f64>,
    sample_cut: f64,
}

impl NativeEncoder {
    pub fn new() -> Self {
        Self::default()
    }
}

/// A coded block plus where it sits, for rate control and packet assembly.
pub(super) struct Block {
    pub comp: usize,
    pub res: usize,
    pub band: usize,
    /// Precinct index within the resolution.
    pub precinct: usize,
    /// Position in its precinct-band grid (raster index) and that grid's size.
    pub grid_index: usize,
    pub coded: CodedBlock,
    pub zero_bitplanes: i32,
    pub weight: f64,
}

/// A frame after the front end: the transformed Y, Cb and Cr planes, in Mallat layout.
#[derive(Debug)]
pub struct Planes {
    width: usize,
    height: usize,
    data: Coefficients,
    /// Coefficients are already divided by their band's quantiser step.
    quantised: bool,
}

#[derive(Debug)]
enum Coefficients {
    Own([Vec<f32>; 3]),
    /// The three planes one after the other, already quantised.
    #[cfg(feature = "gpu")]
    Gpu(crate::gpu::frontend::Mapped),
}

impl Planes {
    #[cfg(feature = "gpu")]
    pub(crate) fn from_gpu(
        width: usize,
        height: usize,
        data: crate::gpu::frontend::Mapped,
    ) -> Self {
        Planes {
            width,
            height,
            data: Coefficients::Gpu(data),
            quantised: true,
        }
    }

    /// Component `c`'s transformed plane, row-major.
    pub fn plane(&self, c: usize) -> &[f32] {
        match &self.data {
            Coefficients::Own(p) => &p[c],
            #[cfg(feature = "gpu")]
            Coefficients::Gpu(m) => {
                let size = self.width * self.height;
                &m.data()[c * size..][..size]
            }
        }
    }

    /// Level shift, irreversible colour transform (G.2) and 9/7 DWT of `image`.
    pub fn new(image: &Xyz12Image, params: &J2kParams) -> Result<Self> {
        let (width, height) = check_size(image.width(), image.height(), params)?;
        let levels = params.profile.decomposition_levels() as u32;
        let pixels = image.data().as_chunks::<3>().0;
        let t0 = std::time::Instant::now();
        // The colour transform runs row by row as the DWT of each component reads it (the
        // colour-transformed planes are never stored).
        let data = [0, 1, 2].map(|c| {
            forward_2d_from(width, height, levels, &mut |y, row| {
                ict_row(&pixels[y * width..][..width], c, row)
            })
        });
        if std::env::var_os("KDCP_J2K_PROFILE").is_some() {
            eprintln!(
                "profile: ict+dwt {:.1} ms",
                t0.elapsed().as_secs_f64() * 1e3
            );
        }
        Ok(Planes {
            width,
            height,
            data: Coefficients::Own(data),
            quantised: false,
        })
    }

    /// Divides every coefficient by its band's quantiser step.
    pub fn quantise(mut self, params: &J2kParams) -> Self {
        let planes = match &mut self.data {
            Coefficients::Own(planes) if !self.quantised => planes,
            _ => return self,
        };
        let levels = params.profile.decomposition_levels() as u32;
        let res = frame_resolutions(self.width, self.height, levels);
        for band in res.iter().flat_map(|r| &r.bands) {
            let delta = Step::for_band(band.level, band.orient, PRECISION).delta(PRECISION) as f32;
            let (ox, oy) = band_origin(band, &res, levels);
            let (bw, bh) = (band.rect.width() as usize, band.rect.height() as usize);
            for plane in planes.iter_mut() {
                for row in plane.chunks_exact_mut(self.width).skip(oy).take(bh) {
                    row[ox..ox + bw].iter_mut().for_each(|v| *v /= delta);
                }
            }
        }
        self.quantised = true;
        self
    }
}

fn check_size(w: u32, h: u32, params: &J2kParams) -> Result<(usize, usize)> {
    let (max_w, max_h) = params.profile.max_size();
    if w > max_w || h > max_h {
        return Err(Error::TooLarge {
            width: w,
            height: h,
            profile: params.profile,
        });
    }
    Ok((w as usize, h as usize))
}

fn frame_resolutions(w: usize, h: usize, levels: u32) -> Vec<Resolution> {
    let precincts: Vec<(u32, u32)> = (0..=levels)
        .map(|r| if r == 0 { (7, 7) } else { (8, 8) })
        .collect();
    resolutions(w as u32, h as u32, levels, &precincts, (CB_EXP, CB_EXP))
}

impl J2kEncoder for NativeEncoder {
    fn encode(&self, image: &Xyz12Image, params: &J2kParams) -> Result<Vec<u8>> {
        self.encode_planes(&Planes::new(image, params)?, params)
    }
}

impl NativeEncoder {
    /// [`J2kEncoder::encode`] from the front end's result.
    pub fn encode_planes(&self, planes: &Planes, params: &J2kParams) -> Result<Vec<u8>> {
        use std::sync::atomic::Ordering;
        let hint = f64::from_bits(self.lambda_hint.load(Ordering::Relaxed));
        // A margin ≤ 0 disables early stopping (full coding of every block).
        let from_hint = (hint > 0.0 && skip_margin() > 0.0).then_some(hint * skip_margin());
        // With a quality floor, rate control never goes below it, so Tier-1 may skip every
        // pass below it from the first frame on (with its own safety margin, see above).
        let from_floor = params
            .quality
            .lambda_floor(params.profile)
            .filter(|_| skip_margin() > 0.0)
            .map(|f| f * floor_margin(params.quality));
        let cut = match (from_hint, from_floor) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        // Where the budget sets λ (Maximum, High), estimate it from the frame itself rather
        // than the hint.
        let estimate = Estimate::new(params);
        // Blocks that stopped too early are recoded inside (see `encode_frame_with`).
        let (stream, lambda) = match estimate {
            Some(e) => encode_frame_estimated(planes, params, e, hint)?,
            None => encode_frame(planes, params, cut)?,
        };
        self.lambda_hint.store(lambda.to_bits(), Ordering::Relaxed);
        Ok(stream)
    }
}

/// Encodes one frame; `cut` is the λ below which bit-planes are skipped. Returns the stream and
/// the smallest per-component λ rate control settled on.
fn encode_frame(planes: &Planes, params: &J2kParams, cut: Option<f64>) -> Result<(Vec<u8>, f64)> {
    use rayon::prelude::*;
    // Code-blocks are rayon tasks too: when frames are encoded in parallel, a core that runs
    // out of frames steals blocks from frames still in progress (efficiency cores are slow).
    let recode = |j: &Job, c: f64, prev: CodedBlock| {
        resume_block(&j.values(), j.w, j.h, j.orient, Some(c / j.weight), prev)
    };
    let first_cut = || cut.unwrap_or(0.0);
    encode_frame_with(
        planes,
        params,
        &|jobs: &[Job]| {
            jobs.par_iter()
                .with_min_len(256)
                .map(|j| encode_block(&j.values(), j.w, j.h, j.orient, cut.map(|c| c / j.weight)))
                .collect()
        },
        cut.map(|_| (&first_cut as &dyn Fn() -> f64, &recode as &Recode)),
    )
}

/// [`encode_frame`] with the early-stop λ estimated from a sample of the frame's own blocks
/// (see [`Estimate`]).
fn encode_frame_estimated(
    planes: &Planes,
    params: &J2kParams,
    e: Estimate,
    hint: f64,
) -> Result<(Vec<u8>, f64)> {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    let recode = |j: &Job, c: f64, prev: CodedBlock| {
        resume_block(&j.values(), j.w, j.h, j.orient, Some(c / j.weight), prev)
    };
    let used = AtomicU64::new(0);
    let est = AtomicU64::new(0);
    let first_cut = || f64::from_bits(used.load(Ordering::Relaxed));
    let budget = params.max_codestream_bytes();
    let sample_cut = (hint > 0.0 && e.sample_cut > 0.0)
        .then_some(hint * e.sample_cut)
        .map(|c| c.max(e.floor_cut))
        .or((e.floor_cut > 0.0).then_some(e.floor_cut));
    encode_frame_with(
        planes,
        params,
        &|jobs: &[Job]| {
            let sampled: Vec<CodedBlock> = jobs
                .par_iter()
                .step_by(e.every)
                .with_min_len(16)
                .map(|j| {
                    encode_block(
                        &j.values(),
                        j.w,
                        j.h,
                        j.orient,
                        sample_cut.map(|c| c / j.weight),
                    )
                })
                .collect();
            // The sample's share of the budget, by area (blocks differ in size).
            let area = |js: &mut dyn Iterator<Item = &Job>| js.map(|j| j.w * j.h).sum::<usize>();
            let share = area(&mut jobs.iter().step_by(e.every)) as f64
                / area(&mut jobs.iter()).max(1) as f64;
            let flat = FlatHulls::from_hulls(
                sampled
                    .iter()
                    .zip(jobs.iter().step_by(e.every))
                    .map(|(c, j)| hull(c, j.weight))
                    .collect::<Vec<_>>()
                    .iter(),
            );
            let lambda = bisect(|l| flat.bytes_at(l), (budget as f64 * share) as usize);
            est.store(lambda.to_bits(), Ordering::Relaxed);
            // The margin applies to the unclamped estimate: a frame that will sit at the floor
            // keeps the floor's own cut (a larger margin there costs High 0.05 dB).
            let cut = (lambda * e.margin).max(e.floor_cut);
            // Recoding checks each block against one cut, so record the higher of the two: a
            // sampled block that stopped above `cut` must still be caught.
            used.store(
                cut.max(sample_cut.unwrap_or(0.0)).to_bits(),
                Ordering::Relaxed,
            );
            let mut rest: Vec<Option<CodedBlock>> = jobs
                .par_iter()
                .enumerate()
                .with_min_len(256)
                .map(|(i, j)| {
                    (i % e.every != 0).then(|| {
                        encode_block(&j.values(), j.w, j.h, j.orient, Some(cut / j.weight))
                    })
                })
                .collect();
            let mut sampled = sampled.into_iter();
            rest.iter_mut()
                .map(|c| {
                    c.take()
                        .unwrap_or_else(|| sampled.next().expect("one per sample"))
                })
                .collect()
        },
        Some((&first_cut as &dyn Fn() -> f64, &recode as &Recode)),
    )
    .inspect(|(_, lambda)| {
        if std::env::var_os("KDCP_J2K_STATS").is_some() {
            eprintln!(
                "stats: lambda final {lambda:.4} estimate {:.4} hint {hint:.4}",
                f64::from_bits(est.load(Ordering::Relaxed))
            );
        }
    })
}

/// One code-block, ready for Tier-1 (on the CPU or the GPU). Its quantised coefficients are
/// read from the transformed plane by the task that codes it ([`Job::values`]), so they are
/// produced while in cache instead of in a separate pass over the whole frame.
pub(crate) struct Job<'a> {
    /// The component's transformed plane, from the block's top-left sample on.
    pub(super) src: &'a [f32],
    pub(super) stride: usize,
    pub(super) delta: f32,
    pub w: usize,
    pub h: usize,
    pub orient: super::layout::Orient,
    pub weight: f64,
    pub(super) comp: usize,
    pub(super) res: usize,
    pub(super) band: usize,
    pub(super) precinct: usize,
    pub(super) grid_index: usize,
    pub(super) mb: i32,
}

/// Codes more of a block that stopped early, down to a new early-stop λ (see the recoding
/// rounds in [`encode_frame_with`]).
pub(crate) type Recode = dyn Fn(&Job, f64, CodedBlock) -> CodedBlock + Sync;

impl Job<'_> {
    /// The block's quantised coefficients (row-major, `w × h`).
    pub(crate) fn values(&self) -> Vec<f32> {
        let mut vals = Vec::with_capacity(self.w * self.h);
        for y in 0..self.h {
            let row = &self.src[y * self.stride..y * self.stride + self.w];
            vals.extend(row.iter().map(|v| v / self.delta));
        }
        vals
    }
}

/// The whole frame encoder with a pluggable Tier-1 stage (`code` must return one
/// [`CodedBlock`] per job, in order).
pub(crate) fn encode_frame_with(
    planes: &Planes,
    params: &J2kParams,
    code: &dyn Fn(&[Job]) -> Vec<CodedBlock>,
    redo: Option<(&dyn Fn() -> f64, &Recode)>,
) -> Result<(Vec<u8>, f64)> {
    {
        let (w, h) = (planes.width, planes.height);
        let levels = params.profile.decomposition_levels() as u32;
        let res = frame_resolutions(w, h, levels);
        let profile = std::env::var_os("KDCP_J2K_PROFILE").is_some();
        let t0 = std::time::Instant::now();
        // Gather every code-block's quantised coefficients.
        let mut jobs = Vec::new();
        for (c, plane) in (0..3).map(|c| planes.plane(c)).enumerate() {
            for (r, resolution) in res.iter().enumerate() {
                for (b, band) in resolution.bands.iter().enumerate() {
                    let step = Step::for_band(band.level, band.orient, PRECISION);
                    let delta = step.delta(PRECISION);
                    let mb = step.max_bitplanes(guard_bits(params.profile)) as i32;
                    let mut weight =
                        (delta * band_norm(band.level, band.orient) * ICT_NORMS[c]).powi(2);
                    if let Some(distance) = params.viewing_distance {
                        weight *= band_weight(band.level, band.orient, c, h as u32, distance);
                    }
                    let (ox, oy) = band_origin(band, &res, levels);
                    for (precinct, region) in precinct_regions(resolution, band, r as u32) {
                        let cbs = codeblocks(region, resolution.cbw, resolution.cbh);
                        let gw = cbs.iter().map(|c| c.0).max().map_or(0, |m| m + 1) as usize;
                        for (gx, gy, rect) in cbs {
                            let (bw, bh) = (rect.width() as usize, rect.height() as usize);
                            let start = (oy + rect.y0 as usize) * w + ox + rect.x0 as usize;
                            jobs.push(Job {
                                src: &plane[start..],
                                stride: w,
                                delta: if planes.quantised { 1.0 } else { delta as f32 },
                                w: bw,
                                h: bh,
                                orient: band.orient,
                                weight,
                                comp: c,
                                res: r,
                                band: b,
                                precinct,
                                grid_index: gy as usize * gw + gx as usize,
                                mb,
                            });
                        }
                    }
                }
            }
        }

        let t_gather = t0.elapsed();
        // Tier-1 for every code-block.
        let coded = code(&jobs);
        let t_t1 = t0.elapsed();
        let mut blocks: Vec<Block> = jobs
            .iter()
            .zip(coded)
            .map(|(j, coded)| Block {
                comp: j.comp,
                res: j.res,
                band: j.band,
                precinct: j.precinct,
                grid_index: j.grid_index,
                zero_bitplanes: j.mb - coded.num_bitplanes as i32,
                coded,
                weight: j.weight,
            })
            .collect();

        // Rate control: choose truncation points under the per-frame and per-component budgets.
        let mut hulls: Vec<Vec<HullPoint>> =
            blocks.iter().map(|b| hull(&b.coded, b.weight)).collect();
        let overhead = headers_overhead(&res);
        let budget = params.max_codestream_bytes();
        let comp_budget = params.max_component_bytes();
        let mut lambda = vec![0.0f64; 3];
        let mut last_comp_sizes = [0usize; 3];
        let mut stream = Vec::new();
        let mut block_cuts: Option<Vec<f64>> = None;
        for round in 0..4 {
            for attempt in 0..8 {
                if attempt == 0 {
                    let flat = FlatHulls::new(&hulls);
                    let l = bisect(|l| flat.bytes_at(l), budget.saturating_sub(overhead))
                        .max(params.quality.lambda_floor(params.profile).unwrap_or(0.0));
                    debug_assert_eq!(
                        flat.bytes_at(l),
                        selected_bytes(&blocks, &hulls, &[l, l, l])
                    );
                    lambda = vec![l; 3];
                }
                let choice = choose(&blocks, &hulls, &lambda);
                let parts = assemble_tile_parts(
                    &blocks,
                    &choice,
                    &[&res, &res, &res],
                    &progressions(levels, params.profile),
                );
                stream = codestream(w as u32, h as u32, params.profile, levels, &res, &parts);
                let over_total = stream.len() > budget;
                let mut changed = false;
                // Tile-parts are ordered progression-major, component-minor: part i is component i % 3.
                let mut comp_sizes = [0usize; 3];
                for (i, part) in parts.iter().enumerate() {
                    comp_sizes[i % 3] += part.len();
                }
                last_comp_sizes = comp_sizes;
                for (c, size) in comp_sizes.iter().enumerate() {
                    if *size > comp_budget {
                        // Aim straight at the limit with this component's own hulls: a 5% step
                        // can fall short of it in 8 attempts when one component holds most of
                        // the energy (e.g. luma-only noise), and the frame would exceed the
                        // DCI component limit.
                        let flat = FlatHulls::from_hulls(
                            blocks
                                .iter()
                                .zip(&hulls)
                                .filter(|(b, _)| b.comp == c)
                                .map(|(_, h)| h),
                        );
                        // Packet headers and markers of this component's tile-parts.
                        let overhead_c = size.saturating_sub(flat.bytes_at(lambda[c]));
                        let target = comp_budget.saturating_sub(overhead_c + 8 * attempt);
                        let l = bisect(|l| flat.bytes_at(l), target);
                        lambda[c] = l.max(lambda[c].max(1e-12) * 1.001);
                        changed = true;
                    } else if over_total {
                        lambda[c] = lambda[c].max(1e-12) * 1.05;
                        changed = true;
                    }
                }
                if !over_total && !changed {
                    break;
                }
                if !changed {
                    break;
                }
            }

            // Blocks that stopped early (λ was predicted from the previous frame) but whose
            // last coded pass was selected may have wanted more passes: code them in full and
            // run rate control again. Cheaper than redoing the whole frame.
            let Some((first_cut, recode)) = redo else {
                break;
            };
            let cuts = block_cuts.get_or_insert_with(|| vec![first_cut(); blocks.len()]);
            let choice = choose(&blocks, &hulls, &lambda);
            let again: Vec<usize> = (0..blocks.len())
                .filter(|&i| {
                    let b = &blocks[i];
                    b.coded.stopped_early
                        && lambda[b.comp] < cuts[i]
                        && choice[i].0 as usize == b.coded.passes.len()
                })
                .collect();
            if again.is_empty() || round == 3 {
                break;
            }
            if std::env::var_os("KDCP_J2K_STATS").is_some() {
                eprintln!("stats: recoding {} blocks (round {round})", again.len());
            }
            use rayon::prelude::*;
            // λ only rises as blocks gain passes, so half the current λ is a safe new cut.
            let previous: Vec<CodedBlock> = again
                .iter()
                .map(|&i| std::mem::take(&mut blocks[i].coded))
                .collect();
            let recoded: Vec<CodedBlock> = again
                .par_iter()
                .zip(previous)
                .map(|(&i, prev)| recode(&jobs[i], lambda[jobs[i].comp] * 0.5, prev))
                .collect();
            for (&i, coded) in again.iter().zip(recoded) {
                cuts[i] = lambda[jobs[i].comp] * 0.5;
                blocks[i].zero_bitplanes = jobs[i].mb - coded.num_bitplanes as i32;
                hulls[i] = hull(&coded, blocks[i].weight);
                blocks[i].coded = coded;
            }
        }
        if stream.len() > budget {
            return Err(Error::OpenJpeg(format!(
                "native encoder: rate control failed ({} > {budget})",
                stream.len()
            )));
        }
        if let Some(c) = (0..3).find(|&c| last_comp_sizes[c] > comp_budget) {
            return Err(Error::OpenJpeg(format!(
                "native encoder: component {c} is {} bytes, over the {comp_budget} limit",
                last_comp_sizes[c]
            )));
        }
        if profile {
            let t_end = t0.elapsed();
            eprintln!(
                "profile: gather {:.1} t1 {:.1} rc {:.1} ms",
                t_gather.as_secs_f64() * 1e3,
                (t_t1 - t_gather).as_secs_f64() * 1e3,
                (t_end - t_t1).as_secs_f64() * 1e3
            );
        }
        if std::env::var_os("KDCP_J2K_STATS").is_some() {
            let choice = choose(&blocks, &hulls, &lambda);
            let coded_passes: usize = blocks.iter().map(|b| b.coded.passes.len()).sum();
            let kept_passes: u64 = choice.iter().map(|c| c.0 as u64).sum();
            let coded_bytes: usize = blocks.iter().map(|b| b.coded.data.len()).sum();
            let kept_bytes: usize = choice.iter().map(|c| c.1).sum();
            eprintln!(
                "stats: passes kept {:.0}% bytes kept {:.0}% coded_passes {coded_passes} lambda {:?}",
                kept_passes as f64 * 100.0 / coded_passes as f64,
                kept_bytes as f64 * 100.0 / coded_bytes as f64,
                lambda
            );
        }
        Ok((stream, lambda.iter().copied().fold(f64::INFINITY, f64::min)))
    }
}

/// Top-left of a band inside the Mallat-layout plane.
pub(super) fn band_origin(band: &Band, res: &[Resolution], levels: u32) -> (usize, usize) {
    use super::layout::Orient::*;
    // Band at decomposition level n lives in the quadrant of the level-(n−1) LL image.
    let n = band.level;
    let r_up = (levels - n + 1) as usize; // resolution whose image contains this band
    let ll_w = res
        .get(r_up)
        .map_or(0, |r| r.rect.width() as usize)
        .div_ceil(2);
    let ll_h = res
        .get(r_up)
        .map_or(0, |r| r.rect.height() as usize)
        .div_ceil(2);
    match band.orient {
        Ll => (0, 0),
        Hl => (ll_w, 0),
        Lh => (0, ll_h),
        Hh => (ll_w, ll_h),
    }
}

/// Precinct indices and their region within `band`, row-major by precinct.
pub(super) fn precinct_regions(
    res: &Resolution,
    band: &Band,
    r: u32,
) -> Vec<(usize, super::layout::Rect)> {
    let mut out = Vec::new();
    for py in 0..res.ph {
        for px in 0..res.pw {
            out.push((
                (py * res.pw + px) as usize,
                res.precinct_in_band(band, r, px, py),
            ));
        }
    }
    out
}

/// The irreversible colour transform (G.2): R, G and B weights of Y, Cb and Cr.
pub(super) const ICT: [(f32, f32, f32); 3] = [
    (0.299, 0.587, 0.114),
    (-0.168_75, -0.331_26, 0.5),
    (0.5, -0.418_69, -0.081_31),
];

/// Component `c` (Y, Cb or Cr) of one row of the DC-shifted irreversible colour transform.
fn ict_row(pixels: &[[u16; 3]], c: usize, out: &mut [f32]) {
    let (kr, kg, kb) = ICT[c];
    for (o, px) in out.iter_mut().zip(pixels) {
        let r = px[0] as f32 - 2048.0;
        let g = px[1] as f32 - 2048.0;
        let b = px[2] as f32 - 2048.0;
        *o = kr * r + kg * g + kb * b;
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct HullPoint {
    passes: u32,
    rate: usize,
    /// Slope (distortion reduction per byte) from the previous hull point.
    slope: f64,
}

/// Lower convex hull of a block's rate–distortion points.
pub(super) fn hull(b: &CodedBlock, weight: f64) -> Vec<HullPoint> {
    let mut pts: Vec<(u32, usize, f64)> = vec![(0, 0, 0.0)];
    let mut d = 0.0;
    for (i, p) in b.passes.iter().enumerate() {
        d += p.distortion * weight;
        let cand = (i as u32 + 1, p.rate, d);
        while pts.len() >= 2 {
            let (a, last) = (pts[pts.len() - 2], pts[pts.len() - 1]);
            if slope(a, last) <= slope(last, cand) {
                pts.pop();
            } else {
                break;
            }
        }
        if cand.1 > pts.last().expect("non-empty").1 || cand.2 > pts.last().expect("non-empty").2 {
            pts.push(cand);
        }
    }
    pts.windows(2)
        .map(|w| HullPoint {
            passes: w[1].0,
            rate: w[1].1,
            slope: slope(w[0], w[1]),
        })
        .collect()
}

fn slope(a: (u32, usize, f64), b: (u32, usize, f64)) -> f64 {
    let dr = b.1 as f64 - a.1 as f64;
    if dr <= 0.0 {
        f64::INFINITY
    } else {
        (b.2 - a.2) / dr
    }
}

/// Truncation point for each block at the given per-component λ: the last hull point whose
/// slope is still ≥ λ.
pub(super) fn choose(
    blocks: &[Block],
    hulls: &[Vec<HullPoint>],
    lambda: &[f64],
) -> Vec<(u32, usize)> {
    blocks
        .iter()
        .zip(hulls)
        .map(|(b, h)| {
            h.iter()
                .take_while(|p| p.slope >= lambda[b.comp])
                .last()
                .map_or((0, 0), |p| (p.passes, p.rate))
        })
        .collect()
}

fn selected_bytes(blocks: &[Block], hulls: &[Vec<HullPoint>], lambda: &[f64]) -> usize {
    choose(blocks, hulls, lambda)
        .iter()
        .map(|&(n, r)| if n > 0 { r + 4 } else { 0 })
        .sum()
}

/// Every hull point of every block as (slope, bytes it adds over the previous point), sorted by
/// decreasing slope with running byte totals. Because a block's hull slopes decrease, the bytes
/// selected at λ are the total over points with slope ≥ λ: a binary search per bisection step
/// instead of walking every block.
pub(super) struct FlatHulls {
    slope: Vec<f64>,
    /// `total[i]`: bytes of the first `i` points.
    total: Vec<usize>,
}

impl FlatHulls {
    pub(super) fn new(hulls: &[Vec<HullPoint>]) -> Self {
        Self::from_hulls(hulls.iter())
    }

    fn from_hulls<'a>(hulls: impl Iterator<Item = &'a Vec<HullPoint>>) -> Self {
        let mut pts: Vec<(f64, usize)> = Vec::new();
        for h in hulls {
            let mut prev = 0;
            for (i, p) in h.iter().enumerate() {
                // `selected_bytes` counts rate + 4 for a block with any pass selected.
                let add = if i == 0 { p.rate + 4 } else { p.rate - prev };
                pts.push((p.slope, add));
                prev = p.rate;
            }
        }
        pts.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        let mut total = Vec::with_capacity(pts.len() + 1);
        total.push(0);
        let mut acc = 0;
        for &(_, b) in &pts {
            acc += b;
            total.push(acc);
        }
        FlatHulls {
            slope: pts.into_iter().map(|p| p.0).collect(),
            total,
        }
    }

    pub(super) fn bytes_at(&self, lambda: f64) -> usize {
        self.total[self.slope.partition_point(|&s| s >= lambda)]
    }
}

/// Smallest λ (largest selection) whose estimated size fits `budget`, by bisection on log λ.
pub(super) fn bisect(size: impl Fn(f64) -> usize, budget: usize) -> f64 {
    let (mut lo, mut hi) = (-40.0f64, 60.0f64); // log2 λ
    for _ in 0..60 {
        let mid = (lo + hi) / 2.0;
        if size(2f64.powf(mid)) > budget {
            lo = mid
        } else {
            hi = mid
        }
    }
    2f64.powf(hi)
}

/// Rough size of markers and empty packet headers, reserved before bisection.
pub(super) fn headers_overhead(res: &[Resolution]) -> usize {
    let packets: u32 = res.iter().map(|r| r.pw * r.ph).sum::<u32>() * 3;
    256 + packets as usize * 2
}

/// Resolution ranges written as separate progressions: everything for 2K; for 4K the 2K part
/// (resolutions 0..levels) then the extra 4K level, as DCI requires (signalled with POC).
#[allow(clippy::single_range_in_vec_init)] // one range per progression; 2K has exactly one
fn progressions(levels: u32, profile: Profile) -> Vec<std::ops::Range<usize>> {
    match profile {
        Profile::Cinema2K => vec![0..levels as usize + 1],
        Profile::Cinema4K => vec![0..levels as usize, levels as usize..levels as usize + 1],
    }
}

/// One tile-part per (progression, component): the component's packets for those resolutions
/// in CPRL order. `res` is each component's geometry.
pub(super) fn assemble_tile_parts(
    blocks: &[Block],
    choice: &[(u32, usize)],
    res: &[&[Resolution]; 3],
    progressions: &[std::ops::Range<usize>],
) -> Vec<Vec<u8>> {
    // Blocks of each (component, resolution, band, precinct), found once instead of scanning
    // every block for every packet.
    let mut index: std::collections::HashMap<(usize, usize, usize, usize), Vec<usize>> =
        std::collections::HashMap::new();
    for (i, blk) in blocks.iter().enumerate() {
        index
            .entry((blk.comp, blk.res, blk.band, blk.precinct))
            .or_default()
            .push(i);
    }
    // With subsampled components, a component's precincts are visited in the order of its own
    // grid: every step scales by the same factor.
    let orders = res.map(|r| cprl_order(r, r.len() as u32 - 1));
    let mut parts = Vec::new();
    for range in progressions {
        for c in 0..3 {
            let mut part = Vec::new();
            for &(r, p) in orders[c].iter().filter(|(r, _)| range.contains(r)) {
                let resolution = &res[c][r];
                let mut bands = Vec::new();
                for (b, band) in resolution.bands.iter().enumerate() {
                    let region = resolution.precinct_in_band(
                        band,
                        r as u32,
                        (p as u32) % resolution.pw,
                        (p as u32) / resolution.pw,
                    );
                    let cbs = codeblocks(region, resolution.cbw, resolution.cbh);
                    let gw = cbs.iter().map(|c| c.0).max().map_or(0, |m| m + 1) as usize;
                    let gh = cbs.iter().map(|c| c.1).max().map_or(0, |m| m + 1) as usize;
                    let mut contrib: Vec<Option<BlockContribution>> =
                        (0..gw * gh).map(|_| None).collect();
                    for &i in index.get(&(c, r, b, p)).map_or(&[][..], Vec::as_slice) {
                        let blk = &blocks[i];
                        let (n, rate) = choice[i];
                        contrib[blk.grid_index] = Some(BlockContribution {
                            passes: n,
                            data: &blk.coded.data[..rate],
                            zero_bitplanes: blk.zero_bitplanes,
                        });
                    }
                    bands.push((
                        gw,
                        gh,
                        contrib
                            .into_iter()
                            .map(|c| c.expect("every grid cell has a block"))
                            .collect(),
                    ));
                }
                part.extend_from_slice(&encode_packet(&bands));
            }
            parts.push(part);
        }
    }
    parts
}

/// (resolution, precinct) visiting order within a component for CPRL (B.12.1.5), single tile
/// at the origin with unit sub-sampling.
fn cprl_order(res: &[Resolution], levels: u32) -> Vec<(usize, usize)> {
    let full = res.last().expect("at least one resolution").rect;
    // Step sizes on the reference grid: precinct size scaled up to full resolution.
    let steps: Vec<(u64, u64)> = res
        .iter()
        .enumerate()
        .map(|(r, rr)| {
            (
                1u64 << (rr.ppx + levels - r as u32),
                1u64 << (rr.ppy + levels - r as u32),
            )
        })
        .collect();
    let xstep = steps.iter().map(|s| s.0).min().expect("non-empty");
    let ystep = steps.iter().map(|s| s.1).min().expect("non-empty");
    let mut order = Vec::new();
    let mut y = 0u64;
    while y < full.y1 as u64 {
        let mut x = 0u64;
        while x < full.x1 as u64 {
            for (r, rr) in res.iter().enumerate() {
                let (sx, sy) = steps[r];
                if rr.pw == 0 || rr.ph == 0 || !x.is_multiple_of(sx) || !y.is_multiple_of(sy) {
                    continue;
                }
                let (px, py) = ((x / sx) as u32, (y / sy) as u32);
                if px < rr.pw && py < rr.ph {
                    order.push((r, (py * rr.pw + px) as usize));
                }
            }
            x += xstep;
        }
        y += ystep;
    }
    order
}

/// Main header + one tile-part per component + EOC, laid out like OpenJPEG's cinema mode.
fn codestream(
    w: u32,
    h: u32,
    profile: Profile,
    levels: u32,
    res: &[Resolution],
    parts: &[Vec<u8>],
) -> Vec<u8> {
    let mut s = Vec::with_capacity(parts.iter().map(Vec::len).sum::<usize>() + 512);
    let put16 = |s: &mut Vec<u8>, v: u16| s.extend_from_slice(&v.to_be_bytes());
    let put32 = |s: &mut Vec<u8>, v: u32| s.extend_from_slice(&v.to_be_bytes());
    put16(&mut s, 0xFF4F); // SOC
    // SIZ
    put16(&mut s, 0xFF51);
    put16(&mut s, 38 + 3 * 3);
    put16(&mut s, profile.rsiz());
    for v in [w, h, 0, 0, w, h, 0, 0] {
        put32(&mut s, v);
    }
    put16(&mut s, 3);
    for _ in 0..3 {
        s.extend_from_slice(&[(PRECISION - 1) as u8, 1, 1]);
    }
    // COD: precincts defined; CPRL, 1 layer, MCT on; levels, 32×32, style 0, 9/7.
    put16(&mut s, 0xFF52);
    put16(&mut s, 12 + levels as u16 + 1);
    s.push(0x01);
    s.push(4);
    put16(&mut s, 1);
    s.push(1);
    s.extend_from_slice(&[levels as u8, (CB_EXP - 2) as u8, (CB_EXP - 2) as u8, 0, 0]);
    for r in res {
        s.push(((r.ppy << 4) | r.ppx) as u8);
    }
    // QCD: scalar expounded, guard bits.
    let nbands: usize = res.iter().map(|r| r.bands.len()).sum();
    put16(&mut s, 0xFF5C);
    put16(&mut s, 3 + 2 * nbands as u16);
    s.push(((guard_bits(profile) << 5) | 2) as u8);
    for r in res {
        for b in &r.bands {
            put16(
                &mut s,
                Step::for_band(b.level, b.orient, PRECISION).qcd_value(),
            );
        }
    }
    // TLM: 8-bit tile index, 32-bit lengths, one entry per tile-part.
    put16(&mut s, 0xFF55);
    put16(&mut s, 4 + 5 * parts.len() as u16);
    s.extend_from_slice(&[0, 0x50]);
    for p in parts {
        s.push(0);
        put32(&mut s, (14 + p.len()) as u32);
    }
    // POC (4K only): the 2K resolutions, then the 4K level, both CPRL over all components.
    if profile == Profile::Cinema4K {
        put16(&mut s, 0xFF5F);
        put16(&mut s, 2 + 7 * 2);
        s.extend_from_slice(&[0, 0, 0, 1, levels as u8, 3, 4]);
        s.extend_from_slice(&[levels as u8, 0, 0, 1, levels as u8 + 1, 3, 4]);
    }
    // COM
    let comment = b"Created by KDCP";
    put16(&mut s, 0xFF64);
    put16(&mut s, 4 + comment.len() as u16);
    put16(&mut s, 1);
    s.extend_from_slice(comment);
    // Tile-parts.
    for (i, p) in parts.iter().enumerate() {
        put16(&mut s, 0xFF90);
        put16(&mut s, 10);
        put16(&mut s, 0);
        put32(&mut s, (14 + p.len()) as u32);
        s.push(i as u8);
        s.push(parts.len() as u8);
        put16(&mut s, 0xFF93);
        s.extend_from_slice(p);
    }
    put16(&mut s, 0xFFD9);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspect::{dci_violations, parse};
    use crate::{J2kDecoder, OpenJpeg};
    use kdcp_core::FrameRate;

    fn frame(w: u32, h: u32) -> Xyz12Image {
        let mut img = Xyz12Image::new(w, h);
        for (i, px) in img.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            let edge = if (x / 50 + y / 30) % 2 == 0 { 0 } else { 500 };
            *px = [
                (x * 3000 / w + 300 + edge).min(4095) as u16,
                (y * 3000 / h + 300) as u16,
                (1500 + edge / 2) as u16,
            ];
        }
        img
    }

    fn psnr(a: &Xyz12Image, b: &Xyz12Image) -> f64 {
        let mse = a
            .data()
            .iter()
            .zip(b.data())
            .map(|(&x, &y)| (x as f64 - y as f64).powi(2))
            .sum::<f64>()
            / a.data().len() as f64;
        10.0 * (4095.0f64.powi(2) / mse.max(1e-12)).log10()
    }

    #[test]
    fn quantised_planes_encode_to_the_same_stream() {
        let img = frame(300, 200);
        for params in [
            J2kParams::cinema_2k(100, FrameRate::FPS_24),
            J2kParams::cinema_4k(100, FrameRate::FPS_24),
        ] {
            let planes = Planes::new(&img, &params).unwrap().quantise(&params);
            let got = NativeEncoder::new().encode_planes(&planes, &params);
            assert_eq!(got, NativeEncoder::new().encode(&img, &params));
        }
    }

    #[test]
    fn openjpeg_decodes_our_codestream() {
        let img = frame(256, 120);
        let params = J2kParams::cinema_2k(250, FrameRate::FPS_24);
        let cs = NativeEncoder::new().encode(&img, &params).unwrap();
        let info = parse(&cs).unwrap();
        assert_eq!(dci_violations(&info, &params), Vec::<String>::new());
        let back = OpenJpeg
            .decode(&cs, 0)
            .expect("OpenJPEG decodes our stream");
        assert_eq!((back.width(), back.height()), (256, 120));
        let q = psnr(&img, &back);
        assert!(q > 40.0, "PSNR {q:.1} dB");
    }

    /// On a grainy frame at a low bit rate, visual weighting gives up fine grain for a better
    /// picture as seen from the seats (here: at half size), within the same limits.
    #[test]
    fn visual_weighting_favours_what_can_be_seen() {
        let mut img = frame(512, 270);
        let mut seed = 1u32;
        for v in img.data_mut() {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *v = (*v + (seed >> 23) as u16).min(4095);
        }
        let off = J2kParams::cinema_2k(4, FrameRate::FPS_24);
        // A quarter of 1080 lines from 8 heights: the detail of a 2K screen from 2.
        let on = off.with_viewing_distance(Some(8.0));
        let encode = |p: &J2kParams| NativeEncoder::new().encode(&img, p).unwrap();
        let (a, b) = (encode(&off), encode(&on));
        for cs in [&a, &b] {
            assert!(cs.len() <= off.max_codestream_bytes());
            let info = parse(cs).unwrap();
            assert_eq!(dci_violations(&info, &off), Vec::<String>::new());
        }
        // Compare at half size with the same reduction of a high-rate encode, in luma: the
        // weighting deliberately spends less on fine colour differences.
        let half = |cs: &[u8]| {
            let img = OpenJpeg.decode(cs, 1).unwrap();
            let pixels = img.data().as_chunks::<3>().0;
            let mut luma = vec![0.0f32; pixels.len()];
            ict_row(pixels, 0, &mut luma);
            luma
        };
        let best = half(&encode(&J2kParams::cinema_2k(250, FrameRate::FPS_24)));
        let db = |cs: &[u8]| {
            let x = half(cs);
            let se: f64 = x
                .iter()
                .zip(&best)
                .map(|(a, b)| f64::from(a - b).powi(2))
                .sum();
            10.0 * (4095f64.powi(2) * x.len() as f64 / se).log10()
        };
        let (qa, qb) = (db(&a), db(&b));
        assert!(
            qb > qa + 0.3,
            "luma at half size: {qa:.2} dB off, {qb:.2} dB on"
        );
    }
}

#[cfg(test)]
mod reconstruction_tests {
    use super::*;
    use crate::{J2kDecoder, OpenJpeg};
    use kdcp_core::FrameRate;

    /// Regression test for the 9/7 normalisation bug (high-pass must be scaled by K/2): flat
    /// fields and ramps in both directions must round-trip through OpenJPEG almost exactly,
    /// at even and odd sizes.
    #[test]
    fn flat_and_ramps_round_trip_through_openjpeg() {
        let params = J2kParams::cinema_2k(250, FrameRate::FPS_24);
        type Pattern = fn(u32, u32) -> [u16; 3];
        let patterns: [(&str, Pattern); 3] = [
            ("flat", |_, _| [3000, 2000, 1000]),
            ("x-ramp", |x, _| [(x * 15) as u16, 2048, 2048]),
            ("y-ramp", |_, y| [2048, (y * 30) as u16, 2048]),
        ];
        for (name, f) in patterns {
            for (w, h) in [(256u32, 128u32), (256, 120), (250, 128), (97, 61)] {
                let mut img = Xyz12Image::new(w, h);
                for (i, px) in img.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    *px = f(i as u32 % w, i as u32 / w);
                }
                let back = OpenJpeg
                    .decode(&NativeEncoder::new().encode(&img, &params).unwrap(), 0)
                    .unwrap();
                let err = img
                    .data()
                    .iter()
                    .zip(back.data())
                    .map(|(&a, &b)| (a as i32 - b as i32).abs())
                    .max();
                assert!(err.unwrap() <= 2, "{name} {w}×{h}: max error {err:?}");
            }
        }
    }
}

#[cfg(test)]
mod component_limit_tests {
    use super::*;
    use kdcp_core::FrameRate;

    /// Tile-part lengths (Psot) of a codestream, in order.
    fn tile_part_lengths(cs: &[u8]) -> Vec<usize> {
        let mut pos = cs.windows(2).position(|w| w == [0xFF, 0x90]).unwrap();
        let mut out = Vec::new();
        while pos + 12 <= cs.len() && cs[pos..pos + 2] == [0xFF, 0x90] {
            let psot = u32::from_be_bytes(cs[pos + 6..pos + 10].try_into().unwrap()) as usize;
            out.push(psot);
            pos += psot;
        }
        out
    }

    /// A full 2K frame whose energy sits in one component (noise in luma only) must come out
    /// under the DCI component limit at 250 Mbit/s: it once exceeded it by 14% and `dcpverify`
    /// rejected every frame. Slow in debug builds: `cargo test --release -p kdcp-j2k -- --ignored`.
    #[test]
    #[ignore = "full 2K frame; run with --release"]
    fn luma_only_noise_stays_under_the_component_limit() {
        let (w, h) = (2048u32, 858u32);
        let mut img = Xyz12Image::new(w, h);
        for (i, px) in img.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let n = (i as u32).wrapping_mul(2_654_435_761) >> 20; // 0..4095
            *px = [n as u16, n as u16, n as u16];
        }
        let params = J2kParams::cinema_2k(250, FrameRate::FPS_24);
        let stream = NativeEncoder::new().encode(&img, &params).unwrap();
        assert!(stream.len() <= params.max_codestream_bytes());
        let parts = tile_part_lengths(&stream);
        assert_eq!(parts.len(), 3);
        assert!(
            parts[0] <= params.max_component_bytes(),
            "component 0 is {} bytes, limit {}",
            parts[0],
            params.max_component_bytes()
        );
    }
}

#[cfg(test)]
mod skip_tests {
    use super::*;
    use crate::{J2kDecoder, OpenJpeg};
    use kdcp_core::FrameRate;

    /// Early stopping (with a λ hint) must keep the stream valid and cost little quality.
    #[test]
    fn early_stop_keeps_quality_close() {
        let (w, h) = (512u32, 256u32);
        let mut img = Xyz12Image::new(w, h);
        for (i, px) in img.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            let n = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) % 300;
            *px = [
                (x * 6 + n).min(4095) as u16,
                (y * 12 + n).min(4095) as u16,
                (1500 + n) as u16,
            ];
        }
        // A tight budget so rate control really truncates.
        let params = J2kParams::cinema_2k(10, FrameRate::FPS_24);
        let psnr = |cs: &[u8]| {
            let b = OpenJpeg.decode(cs, 0).unwrap();
            let mse = img
                .data()
                .iter()
                .zip(b.data())
                .map(|(&a, &b)| (a as f64 - b as f64).powi(2))
                .sum::<f64>()
                / img.data().len() as f64;
            10.0 * (4095.0f64.powi(2) / mse).log10()
        };
        let (full, lambda) =
            encode_frame(&Planes::new(&img, &params).unwrap(), &params, None).unwrap();
        assert!(lambda > 0.0);
        let (cut, _) = encode_frame(
            &Planes::new(&img, &params).unwrap(),
            &params,
            Some(lambda * skip_margin()),
        )
        .unwrap();
        assert!(cut.len() <= params.max_codestream_bytes());
        let (a, b) = (psnr(&full), psnr(&cut));
        assert!(b > a - 0.5, "early stop lost too much: {a:.2} → {b:.2} dB");

        // The estimated λ (Maximum) with no hint (first frame), and with a hint far too high or
        // too low (a scene cut): always within budget and close to full coding.
        let e = Estimate {
            every: 8,
            margin: 0.6,
            sample_cut: 0.25,
            floor_cut: 0.0,
        };
        for hint in [0.0, lambda * 10.0, lambda / 10.0] {
            let (cs, l) =
                encode_frame_estimated(&Planes::new(&img, &params).unwrap(), &params, e, hint)
                    .unwrap();
            assert!(cs.len() <= params.max_codestream_bytes());
            assert!(
                (l / lambda - 1.0).abs() < 0.05,
                "hint {hint}: λ {l} vs {lambda}"
            );
            let b = psnr(&cs);
            assert!(
                b > a - 0.5,
                "hint {hint}: estimate lost too much: {a:.2} → {b:.2} dB"
            );
        }

        // High at 2K: the same, with its λ floor in play.
        let high = J2kParams {
            quality: crate::Quality::High,
            ..params
        };
        let e = Estimate::new(&high).expect("High 2K uses the estimate");
        let (full, lambda) = encode_frame(&Planes::new(&img, &high).unwrap(), &high, None).unwrap();
        let a = psnr(&full);
        for hint in [0.0, lambda * 10.0, lambda / 10.0] {
            let (cs, l) =
                encode_frame_estimated(&Planes::new(&img, &high).unwrap(), &high, e, hint).unwrap();
            assert!(cs.len() <= high.max_codestream_bytes());
            assert!(
                (l / lambda - 1.0).abs() < 0.05,
                "High, hint {hint}: λ {l} vs {lambda}"
            );
            let b = psnr(&cs);
            assert!(b > a - 0.5, "High, hint {hint}: {a:.2} → {b:.2} dB");
        }
    }

    /// Standard quality is a ceiling-based constant quality: a smooth image comes out much
    /// smaller than at Maximum (which fills the budget) with little quality lost, and a frame
    /// that is too busy for the budget is still bounded by it.
    #[test]
    fn standard_quality_uses_fewer_bytes_than_maximum() {
        use crate::Quality;
        let (w, h) = (512u32, 256u32);
        let mut img = Xyz12Image::new(w, h);
        for (i, px) in img.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % w, i as u32 / w);
            let n = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) % 40;
            *px = [
                (x * 6 + n).min(4095) as u16,
                (y * 12 + n).min(4095) as u16,
                1500,
            ];
        }
        let psnr = |cs: &[u8]| {
            let b = OpenJpeg.decode(cs, 0).unwrap();
            let mse = img
                .data()
                .iter()
                .zip(b.data())
                .map(|(&a, &b)| (a as f64 - b as f64).powi(2))
                .sum::<f64>()
                / img.data().len() as f64;
            10.0 * (4095.0f64.powi(2) / mse).log10()
        };
        let base = J2kParams::cinema_2k(250, FrameRate::FPS_24);
        let max = NativeEncoder::new()
            .encode(&img, &base.with_quality(Quality::Maximum))
            .unwrap();
        let std = NativeEncoder::new()
            .encode(&img, &base.with_quality(Quality::Standard))
            .unwrap();
        let high = NativeEncoder::new()
            .encode(&img, &base.with_quality(Quality::High))
            .unwrap();
        assert!(
            std.len() < max.len() / 2,
            "standard {} vs maximum {}",
            std.len(),
            max.len()
        );
        assert!(std.len() <= high.len() && high.len() <= max.len());
        assert!(
            psnr(&std) > 35.0,
            "standard lost too much: {:.1} dB",
            psnr(&std)
        );
        assert!(psnr(&high) >= psnr(&std) - 0.01);
        // Maximum still fills toward the budget; every mode stays under it.
        for cs in [&max, &std, &high] {
            assert!(cs.len() <= base.max_codestream_bytes());
        }
    }
}

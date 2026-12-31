//! GPU acceleration for the native encoder (Phase 2.5, see GPUa.md). wgpu compute on Metal.
//!
//! Currently: Tier-1 coding of code-blocks (`t1.wgsl`), one invocation per block. It produces
//! the same codewords as `native::t1::encode_block(…, None)`.

use std::sync::mpsc;

pub mod frontend;
#[cfg(feature = "mq-trace")]
pub mod probe;

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use crate::native::layout::Orient;
use crate::native::t1::fast::{SC, ZC};
use crate::native::t1::{CodedBlock, Pass};

/// One code-block to code: quantised values (units of the step), size and orientation.
pub struct BlockInput<'a> {
    pub values: &'a [f32],
    pub w: usize,
    pub h: usize,
    pub orient: Orient,
    /// Early-stop threshold in this block's unweighted units (`None` = code everything).
    pub stop_below: Option<f64>,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BlockDesc {
    coeff_offset: u32,
    w: u32,
    h: u32,
    orient_table: u32,
    out_offset: u32,
    out_capacity: u32,
    flags_offset: u32,
    pass_offset: u32,
    stop_below: f32,
    decay: f32,
    _pad: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PassRec {
    rate: u32,
    dist: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BlockResult {
    num_bytes: u32,
    num_passes: u32,
    num_bitplanes: u32,
    overflow: u32,
}

/// The GPU Tier-1 coder: device, queue and compiled pipeline. Create once, reuse.
pub struct GpuT1 {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    luts: wgpu::Buffer,
    pub adapter_name: String,
}

impl GpuT1 {
    /// `None` when no suitable GPU adapter exists (callers fall back to the CPU).
    pub fn new() -> Option<Self> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .ok()?;
        let adapter_name = adapter.get_info().name;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kdcp-j2k"),
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .ok()?;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("t1"),
            source: wgpu::ShaderSource::Wgsl(include_str!("t1.wgsl").into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("t1"),
            layout: None,
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let mut lut = Vec::with_capacity(1024);
        for table in &ZC {
            lut.extend(table.iter().map(|&c| c as u32));
        }
        lut.extend(SC.iter().map(|&(cx, xor)| cx as u32 | (xor as u32) << 8));
        let luts = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("t1 luts"),
            contents: bytemuck::cast_slice(&lut),
            usage: wgpu::BufferUsages::STORAGE,
        });
        Some(GpuT1 {
            device,
            queue,
            pipeline,
            luts,
            adapter_name,
        })
    }

    /// Codes all blocks on the GPU. Blocks whose output overflowed the reserved space (should
    /// not happen) are re-coded on the CPU.
    pub fn encode_blocks(&self, inputs: &[BlockInput]) -> Vec<CodedBlock> {
        if inputs.is_empty() {
            return Vec::new();
        }
        let timing = std::env::var_os("KDCP_GPU_TIMING").is_some();
        let t0 = std::time::Instant::now();
        let mut coeffs: Vec<f32> = Vec::new();
        let mut descs = Vec::with_capacity(inputs.len());
        let (mut out_words, mut flag_words, mut pass_slots) = (0u32, 0u32, 0u32);
        for b in inputs {
            let max = b.values.iter().fold(0u32, |m, v| m.max(v.abs() as u32));
            let nplanes = 32 - max.leading_zeros();
            // Generous: MQ output is close to the number of coded binary symbols / a few.
            let capacity = (b.w * b.h * (nplanes as usize + 2)) / 2 + 64;
            descs.push(BlockDesc {
                coeff_offset: coeffs.len() as u32,
                w: b.w as u32,
                h: b.h as u32,
                orient_table: match b.orient {
                    Orient::Ll | Orient::Lh => 0,
                    Orient::Hl => 1,
                    Orient::Hh => 2,
                },
                out_offset: out_words,
                out_capacity: capacity as u32,
                flags_offset: flag_words,
                pass_offset: pass_slots,
                stop_below: b.stop_below.map_or(0.0, |s| s as f32),
                decay: crate::native::t1::fast::decay() as f32,
                _pad: [0; 2],
            });
            coeffs.extend_from_slice(b.values);
            out_words += (capacity as u32 + 1).div_ceil(4);
            flag_words += ((b.w + 2) * (b.h + 2)) as u32;
            pass_slots += 3 * nplanes.max(1);
        }
        let n = inputs.len() as u32;
        // Dispatch order: neighbouring invocations get similar blocks (same plane count and
        // size), so SIMD groups diverge less. `order[i]` = block coded by invocation i.
        let mut order: Vec<u32> = (0..n).collect();
        order.sort_by_key(|&i| {
            let b = &inputs[i as usize];
            let max = b.values.iter().fold(0u32, |m, v| m.max(v.abs() as u32));
            (
                std::cmp::Reverse(32 - max.leading_zeros()),
                std::cmp::Reverse(b.w * b.h),
            )
        });
        let d = &self.device;
        let storage = |label, contents: &[u8]| {
            d.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents,
                usage: wgpu::BufferUsages::STORAGE,
            })
        };
        let rw = |label, bytes: u64| {
            d.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: bytes.max(16),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            })
        };
        let coeff_buf = storage("coeffs", bytemuck::cast_slice(&coeffs));
        let desc_buf = storage("blocks", bytemuck::cast_slice(&descs));
        let flags_buf = rw("flags", flag_words as u64 * 4);
        let out_buf = rw("out", out_words as u64 * 4);
        let pass_buf = rw("passes", pass_slots as u64 * 8);
        let res_buf = rw("results", n as u64 * 16);
        let order_buf = storage("order", bytemuck::cast_slice(&order));
        let count = d.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("count"),
            contents: bytemuck::cast_slice(&[n, 0, 0, 0]),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let layout = self.pipeline.get_bind_group_layout(0);
        let bind = d.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("t1"),
            layout: &layout,
            entries: &[
                bind_entry(0, &coeff_buf),
                bind_entry(1, &desc_buf),
                bind_entry(2, &flags_buf),
                bind_entry(3, &out_buf),
                bind_entry(4, &pass_buf),
                bind_entry(5, &res_buf),
                bind_entry(6, &self.luts),
                bind_entry(7, &count),
                bind_entry(8, &order_buf),
            ],
        });
        let read = |src: &wgpu::Buffer| {
            d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("readback"),
                size: src.size(),
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let (out_rb, pass_rb, res_rb) = (read(&out_buf), read(&pass_buf), read(&res_buf));
        let mut enc = d.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(n.div_ceil(64), 1, 1);
        }
        enc.copy_buffer_to_buffer(&out_buf, 0, &out_rb, 0, out_buf.size());
        enc.copy_buffer_to_buffer(&pass_buf, 0, &pass_rb, 0, pass_buf.size());
        enc.copy_buffer_to_buffer(&res_buf, 0, &res_rb, 0, res_buf.size());
        let t_setup = t0.elapsed();
        self.queue.submit([enc.finish()]);

        let map = |b: &wgpu::Buffer| {
            let (tx, rx) = mpsc::channel();
            b.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                let _ = tx.send(r);
            });
            rx
        };
        let (r1, r2, r3) = (map(&out_rb), map(&pass_rb), map(&res_rb));
        d.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .expect("GPU poll");
        for r in [r1, r2, r3] {
            r.recv().expect("map callback").expect("map ok");
        }
        let t_gpu = t0.elapsed();
        let mapped = |b: &wgpu::Buffer| {
            b.slice(..)
                .get_mapped_range()
                .expect("mapped range")
                .to_vec()
        };
        let out_bytes = mapped(&out_rb);
        let passes: Vec<PassRec> = bytemuck::cast_slice(&mapped(&pass_rb)).to_vec();
        let results: Vec<BlockResult> = bytemuck::cast_slice(&mapped(&res_rb)).to_vec();

        if timing {
            eprintln!(
                "gpu t1: {} blocks, setup {:.1?}, gpu+readback {:.1?}",
                inputs.len(),
                t_setup,
                t_gpu - t_setup
            );
        }
        inputs
            .iter()
            .zip(&descs)
            .zip(&results)
            .map(|((input, desc), r)| {
                if r.overflow != 0 {
                    return crate::native::t1::encode_block(
                        input.values,
                        input.w,
                        input.h,
                        input.orient,
                        input.stop_below,
                    );
                }
                if r.num_passes == 0 {
                    return CodedBlock::default();
                }
                let start = desc.out_offset as usize * 4 + 1; // skip the dummy byte
                let data = out_bytes[start..start + r.num_bytes as usize].to_vec();
                let passes = passes
                    [desc.pass_offset as usize..(desc.pass_offset + r.num_passes) as usize]
                    .iter()
                    .map(|p| Pass {
                        rate: p.rate as usize,
                        distortion: p.dist as f64,
                    })
                    .collect();
                CodedBlock {
                    data,
                    passes,
                    num_bitplanes: r.num_bitplanes,
                    stopped_early: false,
                    resume: None,
                }
            })
            .collect()
    }
}

fn bind_entry(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: buffer.as_entire_binding(),
    }
}

/// The native encoder with Tier-1 split between the GPU and the CPU.
///
/// Each frame's code-blocks are divided: a share goes to the GPU while the calling thread codes
/// the rest on the CPU at the same time; their throughputs add up. Early stopping uses the
/// previous frame's λ like [`crate::native::NativeEncoder`].
pub struct GpuEncoder {
    t1: GpuT1,
    lambda_hint: std::sync::atomic::AtomicU64,
    /// Fraction of each frame's blocks (by coefficient count) sent to the GPU.
    pub gpu_share: f64,
}

impl GpuEncoder {
    /// `None` without a usable GPU.
    pub fn new() -> Option<Self> {
        let share = std::env::var("KDCP_GPU_SHARE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.25);
        GpuT1::new().map(|t1| GpuEncoder {
            t1,
            lambda_hint: Default::default(),
            gpu_share: share,
        })
    }

    pub fn adapter_name(&self) -> &str {
        &self.t1.adapter_name
    }
}

impl crate::J2kEncoder for GpuEncoder {
    fn encode(
        &self,
        image: &crate::Xyz12Image,
        params: &crate::J2kParams,
    ) -> crate::Result<Vec<u8>> {
        use std::sync::atomic::Ordering;
        let planes = crate::native::Planes::new(image, params)?;
        let hint = f64::from_bits(self.lambda_hint.load(Ordering::Relaxed));
        let cut = (hint > 0.0).then(|| hint * crate::native::encoder::skip_margin());
        let run = |cut: Option<f64>| {
            let code = |jobs: &[crate::native::encoder::Job]| {
                // Split by work (coefficient count): the first `gpu_share` goes to the GPU.
                let total: usize = jobs.iter().map(|j| j.w * j.h).sum();
                let target = (total as f64 * self.gpu_share) as usize;
                let (mut acc, mut split) = (0usize, 0usize);
                while split < jobs.len() && acc < target {
                    acc += jobs[split].w * jobs[split].h;
                    split += 1;
                }
                let (gpu_jobs, cpu_jobs) = jobs.split_at(split);
                let stop = |j: &crate::native::encoder::Job| cut.map(|c| c / j.weight);
                std::thread::scope(|scope| {
                    let gpu = scope.spawn(|| {
                        let values: Vec<Vec<f32>> = gpu_jobs.iter().map(|j| j.values()).collect();
                        let inputs: Vec<BlockInput> = gpu_jobs
                            .iter()
                            .zip(&values)
                            .map(|(j, values)| BlockInput {
                                values,
                                w: j.w,
                                h: j.h,
                                orient: j.orient,
                                stop_below: stop(j),
                            })
                            .collect();
                        self.t1.encode_blocks(&inputs)
                    });
                    let cpu: Vec<CodedBlock> = cpu_jobs
                        .iter()
                        .map(|j| {
                            crate::native::t1::encode_block(
                                &j.values(),
                                j.w,
                                j.h,
                                j.orient,
                                stop(j),
                            )
                        })
                        .collect();
                    let mut all = gpu.join().expect("GPU thread");
                    all.extend(cpu);
                    all
                })
            };
            crate::native::encoder::encode_frame_with(&planes, params, &code, None)
        };
        let (stream, lambda) = run(cut)?;
        let (stream, lambda) = match cut {
            Some(c) if lambda < c => run(None)?,
            _ => (stream, lambda),
        };
        self.lambda_hint.store(lambda.to_bits(), Ordering::Relaxed);
        Ok(stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_t1_matches_cpu_byte_for_byte() {
        let Some(gpu) = GpuT1::new() else {
            eprintln!("skipping: no GPU adapter");
            return;
        };
        let mut seed = 777u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut blocks = Vec::new();
        for trial in 0..400 {
            let w = 1 + (rnd() % 32) as usize;
            let h = 1 + (rnd() % 32) as usize;
            let orient = [Orient::Ll, Orient::Hl, Orient::Lh, Orient::Hh][trial % 4];
            let sparsity = rnd() % 4;
            let vals: Vec<f32> = (0..w * h)
                .map(|_| {
                    let r = rnd();
                    if r % 4 < sparsity {
                        0.0
                    } else {
                        ((r >> 8) % 40000) as f32 / 3.7 - 5400.0
                    }
                })
                .collect();
            blocks.push((vals, w, h, orient));
        }
        let inputs: Vec<BlockInput> = blocks
            .iter()
            .map(|(v, w, h, o)| BlockInput {
                values: v,
                w: *w,
                h: *h,
                orient: *o,
                stop_below: None,
            })
            .collect();
        let gpu_out = gpu.encode_blocks(&inputs);
        for (i, ((v, w, h, o), g)) in blocks.iter().zip(&gpu_out).enumerate() {
            let c = crate::native::t1::encode_block(v, *w, *h, *o, None);
            assert_eq!(g.data, c.data, "block {i} {w}×{h} {o:?}");
            assert_eq!(g.num_bitplanes, c.num_bitplanes);
            assert_eq!(g.passes.len(), c.passes.len());
            for (a, b) in g.passes.iter().zip(&c.passes) {
                assert_eq!(a.rate, b.rate, "block {i}");
                assert!(
                    (a.distortion - b.distortion).abs() <= 1e-3 * (1.0 + b.distortion.abs()),
                    "block {i}: {} vs {}",
                    a.distortion,
                    b.distortion
                );
            }
        }
        eprintln!("GPU ({}) matched {} blocks", gpu.adapter_name, blocks.len());
    }
}

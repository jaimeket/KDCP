//! R3.3 probe (GPUa.md): times the MQ coder alone on the GPU over symbol streams recorded from
//! the CPU Tier-1 (`mq-trace` feature). A cooperative GPU Tier-1 still runs MQ serially per
//! block, so this bounds how fast any such kernel can be on this GPU.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Desc {
    sym_off: u32,
    count: u32,
    out_off: u32,
    out_cap: u32,
}

/// Which kernel layout to time.
#[derive(Clone, Copy, Debug)]
pub enum Layout {
    /// One invocation per block.
    LanePerBlock,
    /// One 32-invocation workgroup per block, one invocation coding.
    GroupPerBlock,
}

/// The GPU's codewords for each stream (to check against the CPU) and the best of `reps` timed
/// runs (dispatch to completion, data already on the GPU).
pub fn mq_probe(streams: &[Vec<u16>], layout: Layout, reps: usize) -> (Vec<Vec<u8>>, Duration) {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .expect("GPU adapter");
    let (d, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("mq probe"),
        required_limits: adapter.limits(),
        ..Default::default()
    }))
    .expect("GPU device");
    let module = d.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("probe"),
        source: wgpu::ShaderSource::Wgsl(include_str!("probe.wgsl").into()),
    });
    let entry = match layout {
        Layout::LanePerBlock => "lane_per_block",
        Layout::GroupPerBlock => "group_per_block",
    };
    let pipeline = d.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(entry),
        layout: None,
        module: &module,
        entry_point: Some(entry),
        compilation_options: Default::default(),
        cache: None,
    });

    let mut syms: Vec<u16> = Vec::new();
    let mut descs = Vec::with_capacity(streams.len());
    let mut out_words = 0u32;
    for s in streams {
        // About half a bit per symbol; generous.
        let cap = (s.len() as u32 / 4 + 64).div_ceil(4) + 4;
        descs.push(Desc {
            sym_off: syms.len() as u32,
            count: s.len() as u32,
            out_off: out_words,
            out_cap: cap,
        });
        syms.extend_from_slice(s);
        out_words += cap;
    }
    if syms.len() % 2 == 1 {
        syms.push(0);
    }
    let n = streams.len() as u32;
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
    let sym_buf = storage("syms", bytemuck::cast_slice(&syms));
    let desc_buf = storage("descs", bytemuck::cast_slice(&descs));
    let out_buf = rw("out", out_words as u64 * 4);
    let len_buf = rw("lens", n as u64 * 4);
    let params = d.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("params"),
        contents: bytemuck::cast_slice(&[n, 0, 0, 0]),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let bgl = pipeline.get_bind_group_layout(0);
    let bind = d.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("probe"),
        layout: &bgl,
        entries: &[
            super::bind_entry(0, &sym_buf),
            super::bind_entry(1, &desc_buf),
            super::bind_entry(2, &out_buf),
            super::bind_entry(3, &len_buf),
            super::bind_entry(4, &params),
        ],
    });
    let dispatch = |enc: &mut wgpu::CommandEncoder| {
        let mut pass = enc.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind, &[]);
        match layout {
            Layout::LanePerBlock => pass.dispatch_workgroups(n.div_ceil(64), 1, 1),
            Layout::GroupPerBlock => pass.dispatch_workgroups(n.min(65535), n.div_ceil(65535), 1),
        }
    };
    let wait = || {
        d.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .expect("GPU poll");
    };

    let mut best = Duration::MAX;
    for _ in 0..reps.max(1) {
        let mut enc = d.create_command_encoder(&Default::default());
        dispatch(&mut enc);
        let t = Instant::now();
        queue.submit([enc.finish()]);
        wait();
        best = best.min(t.elapsed());
    }

    // Read back once for the byte check.
    let read = |src: &wgpu::Buffer| {
        d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: src.size(),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    };
    let (out_rb, len_rb) = (read(&out_buf), read(&len_buf));
    let mut enc = d.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&out_buf, 0, &out_rb, 0, out_buf.size());
    enc.copy_buffer_to_buffer(&len_buf, 0, &len_rb, 0, len_buf.size());
    queue.submit([enc.finish()]);
    let map = |b: &wgpu::Buffer| {
        let (tx, rx) = mpsc::channel();
        b.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        rx
    };
    let (r1, r2) = (map(&out_rb), map(&len_rb));
    wait();
    r1.recv().expect("map").expect("map ok");
    r2.recv().expect("map").expect("map ok");
    let out = out_rb.slice(..).get_mapped_range().expect("range").to_vec();
    let lens: Vec<u32> =
        bytemuck::cast_slice(&len_rb.slice(..).get_mapped_range().expect("range")).to_vec();
    let codes = descs
        .iter()
        .zip(&lens)
        .map(|(desc, &len)| {
            let start = desc.out_off as usize * 4;
            out[start..start + len as usize].to_vec()
        })
        .collect();
    (codes, best)
}

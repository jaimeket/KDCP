//! Our own pure-Rust JPEG2000 Part 1 encoder (Phase 2.5). See GPUa.md.

pub mod dwt;
mod dwt53;
pub(crate) mod encoder;
pub mod layout;
pub mod master;
pub mod mq;
pub mod quant;
pub mod t1;
pub mod t2;
mod visual;
pub use encoder::{NativeEncoder, Planes};

/// Benchmark support: the code-blocks of one frame, exactly as Tier-1 receives them.
#[doc(hidden)]
pub mod bench_support {
    use super::layout::Orient;

    pub struct BlockSample {
        pub values: Vec<f32>,
        pub w: usize,
        pub h: usize,
        pub orient: Orient,
        pub weight: f64,
    }

    /// Runs the frame's front end (ICT, DWT, quantisation) and returns its code-blocks.
    pub fn frame_blocks(image: &crate::Xyz12Image, params: &crate::J2kParams) -> Vec<BlockSample> {
        let collected = std::sync::Mutex::new(Vec::new());
        let _ = super::encoder::encode_frame_with(
            &super::Planes::new(image, params).expect("a size the profile allows"),
            params,
            &|jobs| {
                let mut out = collected.lock().expect("lock");
                for j in jobs {
                    out.push(BlockSample {
                        values: j.values(),
                        w: j.w,
                        h: j.h,
                        orient: j.orient,
                        weight: j.weight,
                    });
                }
                jobs.iter()
                    .map(|_| super::t1::CodedBlock::default())
                    .collect()
            },
            None,
        );
        collected.into_inner().expect("lock")
    }
}

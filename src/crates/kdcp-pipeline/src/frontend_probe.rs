//! Phase 14, M1: the most a GPU front end could save (test builds only, feature
//! `frontend-probe`). The picture it makes is wrong on purpose: each part of the timeline repeats
//! one of its frames.
//!
//! `KDCP_J2K_FRONTEND=probe-gpu` encodes stored, quantised coefficients, so resize, colour, DWT
//! and quantisation cost the workers nothing. `probe-cpu` runs the CPU front end on every frame
//! as usual, drops the result and encodes the same stored coefficients. Both decode every frame,
//! so the difference between the two is the front end alone.

use std::sync::{Arc, Condvar, Mutex};

use kdcp_image::Xyz12Image;
use kdcp_j2k::J2kParams;
use kdcp_j2k::native::{NativeEncoder, Planes};

enum Slot {
    Empty,
    Busy,
    Ready(Arc<Planes>),
}

pub(crate) struct Probe {
    free: bool,
    frames: u64,
    slots: Mutex<Vec<Slot>>,
    ready: Condvar,
    encoder: NativeEncoder,
}

impl Probe {
    pub fn from_env(frames: u64, params: &J2kParams) -> Option<Self> {
        let free = match std::env::var("KDCP_J2K_FRONTEND").ok()?.as_str() {
            "probe-gpu" => true,
            "probe-cpu" => false,
            _ => return None,
        };
        // A 2K frame's planes take 21 MB, a 4K frame's 84 MB.
        let n = match params.profile {
            kdcp_j2k::Profile::Cinema2K => 8,
            kdcp_j2k::Profile::Cinema4K => 4,
        };
        tracing::warn!("front-end probe: the DCP's picture will be wrong");
        Some(Probe {
            free,
            frames,
            slots: Mutex::new((0..n).map(|_| Slot::Empty).collect()),
            ready: Condvar::new(),
            encoder: NativeEncoder::new(),
        })
    }

    fn slot(&self, index: u64, slots: usize) -> usize {
        ((index * slots as u64 / self.frames.max(1)) as usize).min(slots - 1)
    }

    /// `probe-gpu`: frame `index` from stored coefficients, without its front end. `None` if the
    /// caller has to run the front end and call [`Probe::encode`].
    pub fn stored(&self, index: u64, params: &J2kParams) -> anyhow::Result<Option<Vec<u8>>> {
        if !self.free {
            return Ok(None);
        }
        let mut slots = self.slots.lock().expect("probe lock");
        let n = self.slot(index, slots.len());
        let planes = loop {
            match &slots[n] {
                Slot::Empty => {
                    slots[n] = Slot::Busy;
                    return Ok(None);
                }
                Slot::Busy => slots = self.ready.wait(slots).expect("probe lock"),
                Slot::Ready(p) => break p.clone(),
            }
        };
        drop(slots);
        Ok(Some(self.encoder.encode_planes(&planes, params)?))
    }

    /// Runs the rest of the front end on frame `index`, then encodes its part's stored
    /// coefficients (these, if they are the first).
    pub fn encode(
        &self,
        index: u64,
        image: &Xyz12Image,
        params: &J2kParams,
    ) -> anyhow::Result<Vec<u8>> {
        let mut own = std::hint::black_box(Planes::new(image, params)?);
        if self.free {
            own = own.quantise(params);
        }
        let own = Arc::new(own);
        let mut slots = self.slots.lock().expect("probe lock");
        let n = self.slot(index, slots.len());
        let planes = match &slots[n] {
            Slot::Ready(p) => p.clone(),
            _ => {
                slots[n] = Slot::Ready(own.clone());
                self.ready.notify_all();
                own
            }
        };
        drop(slots);
        Ok(self.encoder.encode_planes(&planes, params)?)
    }
}

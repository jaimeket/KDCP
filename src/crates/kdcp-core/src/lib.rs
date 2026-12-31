//! Shared foundation types: rationals, frame rates, DCP time, timecodes, IDs, errors.
//!
//! Every other KDCP crate depends on this one, so it stays small and dependency-light.

mod error;
mod frame_rate;
mod ids;
mod logging;
pub mod memory;
mod rational;
mod time;
mod timestamp;

pub use error::{Error, Result};
pub use frame_rate::FrameRate;
pub use ids::{IdGen, RandomIds, SequentialIds};
pub use logging::init_tracing;
pub use rational::Rational;
pub use time::{DcpTime, Timecode};
pub use timestamp::Timestamp;
pub use uuid::Uuid;

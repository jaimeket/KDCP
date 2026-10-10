//! Core types shared by every Ketkino crate (the libavutil of the stack).

pub mod audio;
pub mod codec;
pub mod colour;
pub mod error;
pub mod io;
pub mod packet;
pub mod pixel;
pub mod time;
pub mod video;

pub use audio::{AudioFrame, ChannelLayout, SampleFormat};
pub use codec::CodecId;
pub use colour::{ColourInfo, ColourMatrix, ColourPrimaries, ColourRange, MasteringDisplay, TransferFunction};
pub use error::{Error, Result, caught_panics, guard};
pub use io::{ByteSource, FileSource, MemorySource};
pub use packet::{Packet, StreamKind};
pub use pixel::PixelFormat;
pub use time::{Rational, Timestamp};
pub use video::{FrameData, HwSurface, Plane, Planes, VideoFrame};

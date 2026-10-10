use crate::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
    Timecode,
    Data,
}

/// One compressed access unit.
#[derive(Clone, Debug)]
pub struct Packet {
    pub stream: usize,
    pub data: Vec<u8>,
    /// Presentation time. Unknown for some raw streams.
    pub pts: Option<Timestamp>,
    pub dts: Option<Timestamp>,
    pub duration: Option<Timestamp>,
    pub keyframe: bool,
    /// Damaged or incomplete, but worth passing to the decoder.
    pub corrupt: bool,
}

impl Packet {
    pub fn new(stream: usize, data: Vec<u8>) -> Self {
        Packet { stream, data, pts: None, dts: None, duration: None, keyframe: false, corrupt: false }
    }
}

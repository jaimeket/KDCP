//! The KDCP project model (plan §5.5, §7.1): a [`Film`] holds its content list, per-content
//! video/audio/timing settings and the whole-DCP settings. A project is a folder with
//! `project.kdcp` (JSON) and, when encrypted, `keys.kdcp`.
//!
//! - Every struct uses `#[serde(default)]`, so older and newer files load (unknown fields are
//!   ignored, missing ones take defaults). `schema_version` plus [`migrate`] handle real
//!   format changes.
//! - This crate has no FFmpeg dependency: what an examine job learns about a file is stored as
//!   plain data ([`Examined`]), filled in by the pipeline or the CLI.
//! - [`playlist`] lays the content on the DCP timeline (frame-rate changes, gaps, reels).
//! - [`set`] edits any field by a dotted path (`kdcp set`).

mod imf;
pub mod keys;
pub mod playlist;
pub mod set;
mod weighting;

pub use imf::{IMF_MAX_MBPS, ImfColourSpace, ImfSampling, ImfSettings, ImfSize, OutputFormat};
pub use weighting::VisualWeighting;

use std::path::{Path, PathBuf};

use kdcp_audio::{ChannelMap, DcpChannel};
use kdcp_core::{FrameRate, Rational, Uuid};
use kdcp_dcp::Standard;
use kdcp_dcp::cpl::ContentKind;
use kdcp_image::Crop;
use kdcp_image::colour::ColourConversion;
use kdcp_image::fit::FitMode;
use serde::{Deserialize, Serialize};

/// The `project.kdcp` format version this build writes.
pub const SCHEMA_VERSION: u32 = 1;
/// Project file name inside the project folder.
pub const PROJECT_FILE: &str = "project.kdcp";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("{0}: not a valid project file: {1}")]
    Parse(PathBuf, serde_json::Error),
    #[error(
        "{0} was written by a newer KDCP (schema {1}, this build reads up to {SCHEMA_VERSION})"
    )]
    TooNew(PathBuf, u32),
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything about one DCP being made.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Film {
    pub schema_version: u32,
    /// The film's name; also the ISDCF title when `dcp.use_isdcf_name` is on.
    pub name: String,
    /// DCP, or an IMF package made with the `imf` settings.
    pub output_format: OutputFormat,
    pub dcp: DcpSettings,
    pub imf: ImfSettings,
    pub audio: AudioOutput,
    pub isdcf: IsdcfMetadata,
    pub metadata: DcpMetadata,
    pub markers: Markers,
    pub content: Vec<Content>,
    /// Output folder; `None` means `<project>/<DCP name>/`.
    pub output: Option<PathBuf>,
    /// Make a version file (VF) of this original instead of encoding picture: the CPL refers
    /// to the OV's picture (and sound) assets, and only the new content is written.
    pub reference: Option<Reference>,
    /// A video of a sign language interpreter, carried in sound channel 15.
    pub sign_language: Option<SignLanguage>,
    /// Immersive audio made elsewhere, packaged next to the sound.
    pub immersive_audio: Option<ImmersiveAudio>,
}

/// Finished immersive audio (IAB, SMPTE ST 2098-2) to carry in the DCP as it is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ImmersiveAudio {
    /// Unencrypted ST 429-18 track files that play one after the other from the DCP's start:
    /// one for the whole film, or one per reel of the mix.
    pub files: Vec<PathBuf>,
}

impl ImmersiveAudio {
    /// Sound channels a DCP with immersive audio has: channel 14 holds the sync signal.
    pub const CHANNELS: u16 = 16;
}

/// Sign language video (ISDCF Document 13).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignLanguage {
    /// A VP9 file: 480×640, 24 fps, 1 Mbit/s at most, starting with the DCP.
    pub path: PathBuf,
    /// RFC 5646 tag of the sign language, e.g. `ase` (American), `bfi` (British) or
    /// `fsl` (French).
    #[serde(default = "default_sign_language")]
    pub language: String,
}

fn default_sign_language() -> String {
    "ase".into()
}

impl SignLanguage {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        SignLanguage {
            path: path.into(),
            language: default_sign_language(),
        }
    }
}

/// The original-version DCP a VF refers to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reference {
    /// The OV's DCP folder.
    pub path: PathBuf,
    /// Which of its CPLs; `None` takes the first.
    pub cpl: Option<Uuid>,
}

impl Default for Film {
    fn default() -> Self {
        Film {
            schema_version: SCHEMA_VERSION,
            name: "Untitled".into(),
            output_format: OutputFormat::default(),
            dcp: DcpSettings::default(),
            imf: ImfSettings::default(),
            audio: AudioOutput::default(),
            isdcf: IsdcfMetadata::default(),
            metadata: DcpMetadata::default(),
            markers: Markers::default(),
            content: Vec::new(),
            output: None,
            reference: None,
            sign_language: None,
            immersive_audio: None,
        }
    }
}

/// How much of the JPEG2000 bandwidth to use (the bandwidth is always the ceiling).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JpegQuality {
    /// Constant quality: easy frames use fewer bytes (smaller files, faster). The default.
    #[default]
    Standard,
    /// Constant quality at a finer target.
    High,
    /// Fill the whole bandwidth, every frame (the largest and slowest output).
    Maximum,
}

impl JpegQuality {
    pub const ALL: [JpegQuality; 3] = [
        JpegQuality::Standard,
        JpegQuality::High,
        JpegQuality::Maximum,
    ];

    pub fn label(self) -> &'static str {
        match self {
            JpegQuality::Standard => "Standard",
            JpegQuality::High => "High",
            JpegQuality::Maximum => "Maximum (fill the bandwidth)",
        }
    }
}

/// DCP container (aspect ratio of the picture area).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Container {
    /// 1.85:1 (1998×1080 / 3996×2160).
    #[default]
    Flat,
    /// 2.39:1 (2048×858 / 4096×1716).
    Scope,
    /// 1.90:1 full container (2048×1080 / 4096×2160).
    Full,
}

impl Container {
    pub fn size(self, resolution: Resolution) -> (u32, u32) {
        let (w, h) = match self {
            Container::Flat => (1998, 1080),
            Container::Scope => (2048, 858),
            Container::Full => (2048, 1080),
        };
        match resolution {
            Resolution::TwoK => (w, h),
            Resolution::FourK => (w * 2, h * 2),
        }
    }

    /// The ISDCF aspect field: `F`, `S` or `C`.
    pub fn isdcf(self) -> &'static str {
        match self {
            Container::Flat => "F",
            Container::Scope => "S",
            Container::Full => "C",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resolution {
    #[default]
    #[serde(rename = "2k", alias = "2K")]
    TwoK,
    #[serde(rename = "4k", alias = "4K")]
    FourK,
}

/// How the DCP is split into reels (DCP-o-matic's options).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum ReelMode {
    #[default]
    Single,
    /// One reel per content item (gaps between content join the following reel).
    ByContent,
    /// Reels of at most this many bytes of picture essence (estimated from the bandwidth).
    ByLength { gigabytes: f64 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DcpSettings {
    pub use_isdcf_name: bool,
    pub content_kind: ContentKind,
    pub standard: Standard,
    pub container: Container,
    pub resolution: Resolution,
    /// DCP frame rate; `None` picks the best rate for the content ([`Film::frame_rate`]).
    pub frame_rate: Option<FrameRate>,
    /// JPEG2000 bandwidth in Mbit/s. Default and cap: the DCI limit, 250. The encoder keeps every
    /// component under the DCI component limit (1,041,666 bytes at 24 fps) whatever this is.
    pub bandwidth_mbps: u32,
    /// Allow a bandwidth above the DCI limit, up to [`HIGHER_MAX_MBPS`]. Off by default; the
    /// result is not DCI-compliant (verifier and QC flag it).
    pub higher_bitrates: bool,
    /// How much of the bandwidth the encoder uses; see [`JpegQuality`].
    pub quality: JpegQuality,
    /// Steer the encoder by what an audience can see. KDCP encoder only.
    pub visual_weighting: VisualWeighting,
    pub encrypted: bool,
    pub reels: ReelMode,
    /// Sign the CPL and PKL (XMLDSig) with the KDCP signer certificate chain.
    pub signed: bool,
    /// JPEG2000 encoder name (`native` or `openjpeg`; see `kdcp_j2k::EncoderKind`).
    pub encoder: String,
    /// Stereoscopic (3D) DCP: picture assets hold a left and a right eye. Content says which
    /// eye it is for ([`VideoSettings::eye`]); 2D content is shown to both eyes.
    pub three_d: bool,
    /// What to do with picture that is already JPEG2000 (a `.j2c` sequence or a DCP picture MXF).
    pub reencode: Reencode,
    /// Switches for picky servers and validators.
    pub compat: Compat,
}

/// Whether already-compliant JPEG2000 picture is copied into the new MXF or encoded again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reencode {
    /// Copy a frame when it is DCI-conformant for this DCP (size, bit depth, wavelet, bit rate)
    /// and nothing changes it (fit, crop, fade, burn-in); decode and encode it otherwise.
    #[default]
    IfNecessary,
    /// Always decode and encode.
    Always,
    /// Never encode: every frame must be copyable, else the make stops with the reason.
    Never,
}

impl Reencode {
    pub const ALL: [Reencode; 3] = [Reencode::IfNecessary, Reencode::Always, Reencode::Never];

    pub fn label(self) -> &'static str {
        match self {
            Reencode::IfNecessary => "Re-encode if necessary",
            Reencode::Always => "Always re-encode",
            Reencode::Never => "Never re-encode (copy JPEG2000 only)",
        }
    }
}

/// Server and validator compatibility switches.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Compat {
    /// Write `AnnotationText` in an Interop CPL, PKL and ASSETMAP (some servers reject it).
    pub interop_annotation_text: bool,
    /// SMPTE sound is a "wild" track with Bv2.1 MCA labels (the default). Off writes a fixed
    /// 5.1 channel-layout label (ST 429-2) instead, with no MCA labels and no Bv2.1
    /// composition metadata, for servers and checkers that expect it. 6 channels only.
    pub wild_audio: bool,
}

impl Default for Compat {
    fn default() -> Self {
        Compat {
            interop_annotation_text: true,
            wild_audio: true,
        }
    }
}

/// DCI ceiling on picture bandwidth, Mbit/s.
pub const DCI_MAX_MBPS: u32 = 250;
/// Ceiling with "higher bit rates" enabled, Mbit/s.
pub const HIGHER_MAX_MBPS: u32 = 500;

impl DcpSettings {
    /// The highest bandwidth these settings allow.
    pub fn max_bandwidth_mbps(&self) -> u32 {
        if self.higher_bitrates {
            HIGHER_MAX_MBPS
        } else {
            DCI_MAX_MBPS
        }
    }
}

impl Default for DcpSettings {
    fn default() -> Self {
        DcpSettings {
            use_isdcf_name: true,
            content_kind: ContentKind::Feature,
            standard: Standard::Smpte,
            container: Container::Flat,
            resolution: Resolution::TwoK,
            frame_rate: None,
            bandwidth_mbps: 250,
            higher_bitrates: false,
            quality: JpegQuality::default(),
            visual_weighting: VisualWeighting::Off,
            encrypted: false,
            reels: ReelMode::Single,
            signed: true,
            encoder: "native".into(),
            three_d: false,
            reencode: Reencode::default(),
            compat: Compat::default(),
        }
    }
}

/// DCP sound output.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioOutput {
    /// Channels in the sound MXF: 2, 6, 8, 10, 12, 14 or 16.
    pub channels: u16,
    /// 48000 or 96000.
    pub sample_rate: u32,
    /// RFC 5646 language of the main sound (also the MCA label language).
    pub language: String,
}

impl Default for AudioOutput {
    fn default() -> Self {
        AudioOutput {
            channels: 6,
            sample_rate: 48_000,
            language: "en".into(),
        }
    }
}

/// ISDCF naming fields (the "Details…" dialog).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IsdcfMetadata {
    pub content_version: u32,
    /// Two-letter ISDCF audio language code, e.g. `EN`.
    pub audio_language: String,
    /// Subtitle language, or `XX` for none.
    pub subtitle_language: String,
    pub territory: String,
    pub rating: Option<String>,
    pub studio: String,
    pub facility: String,
    pub temp_version: bool,
    pub pre_release: bool,
    pub red_band: bool,
    pub chain: Option<String>,
    pub two_d_version_of_three_d: bool,
    /// `OV` or `VF`.
    pub package: String,
}

impl Default for IsdcfMetadata {
    fn default() -> Self {
        IsdcfMetadata {
            content_version: 1,
            audio_language: "EN".into(),
            subtitle_language: "XX".into(),
            territory: "US".into(),
            rating: None,
            studio: "KET".into(),
            facility: "KET".into(),
            temp_version: false,
            pre_release: false,
            red_band: false,
            chain: None,
            two_d_version_of_three_d: false,
            package: "OV".into(),
        }
    }
}

/// A content rating: agency URI and label.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rating {
    pub agency: String,
    pub label: String,
}

/// CPL metadata (the DCP tab's "Metadata…" dialog).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DcpMetadata {
    pub issuer: String,
    pub creator: String,
    pub distributor: Option<String>,
    pub facility: Option<String>,
    pub chain: Option<String>,
    pub release_territory: String,
    pub version_number: u32,
    pub ratings: Vec<Rating>,
}

impl Default for DcpMetadata {
    fn default() -> Self {
        DcpMetadata {
            issuer: "KDCP".into(),
            creator: "KDCP".into(),
            distributor: None,
            facility: None,
            chain: None,
            release_territory: "US".into(),
            version_number: 1,
            ratings: Vec::new(),
        }
    }
}

/// CPL markers, as frame offsets from the start of the DCP. FFOC and LFOC are always written
/// (offset 1 and the last frame) unless set here. Features also need FFEC and FFMC (Bv2.1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Markers {
    pub ffoc: Option<u64>,
    pub lfoc: Option<u64>,
    pub fftc: Option<u64>,
    pub lftc: Option<u64>,
    pub ffoi: Option<u64>,
    pub lfoi: Option<u64>,
    /// First frame of end credits.
    pub ffec: Option<u64>,
    pub lfec: Option<u64>,
    /// First frame of moving credits.
    pub ffmc: Option<u64>,
    pub lfmc: Option<u64>,
}

impl Markers {
    /// (label, offset) for every marker that is set, in CPL label order.
    pub fn set_markers(&self) -> Vec<(&'static str, u64)> {
        [
            ("FFOC", self.ffoc),
            ("LFOC", self.lfoc),
            ("FFTC", self.fftc),
            ("LFTC", self.lftc),
            ("FFOI", self.ffoi),
            ("LFOI", self.lfoi),
            ("FFEC", self.ffec),
            ("LFEC", self.lfec),
            ("FFMC", self.ffmc),
            ("LFMC", self.lfmc),
        ]
        .into_iter()
        .filter_map(|(l, o)| o.map(|o| (l, o)))
        .collect()
    }
}

/// One piece of content on the timeline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Content {
    pub id: Uuid,
    /// The media file, image-sequence folder or still image.
    pub path: PathBuf,
    /// What the examine job found; `None` until examined.
    pub examined: Option<Examined>,
    pub video: VideoSettings,
    pub audio: AudioSettings,
    pub text: TextSettings,
    pub timing: Timing,
}

impl Default for Content {
    fn default() -> Self {
        Content {
            id: Uuid::nil(),
            path: PathBuf::new(),
            examined: None,
            video: VideoSettings::default(),
            audio: AudioSettings::default(),
            text: TextSettings::default(),
            timing: Timing::default(),
        }
    }
}

impl Content {
    /// New content for `path`, with a fresh id. Examine it before making a DCP.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Content {
            id: Uuid::new_v4(),
            path: path.into(),
            ..Content::default()
        }
    }

    /// Applies what an examine found and the defaults that follow from it (audio mapping).
    pub fn set_examined(&mut self, examined: Examined, dcp_channels: u16) {
        if let Some(a) = examined.audio.get(self.audio.stream)
            && (self.audio.mapping.inputs() != a.channels as usize
                || self.audio.mapping.outputs() != dcp_channels as usize)
        {
            self.audio.mapping = if a.dual_mono {
                // Two programs, not two speakers: the first goes to C, like mono.
                let mut map = ChannelMap::silent(a.channels as usize, dcp_channels as usize);
                if DcpChannel::Centre.index() < dcp_channels as usize {
                    map.set(0, DcpChannel::Centre.index(), 1.0);
                } else {
                    for o in 0..dcp_channels as usize {
                        map.set(0, o, 1.0);
                    }
                }
                map
            } else {
                ChannelMap::for_layout(a.channels as usize, a.channel_mask, dcp_channels as usize)
            };
        }
        self.examined = Some(examined);
    }

    pub fn has_video(&self) -> bool {
        self.video.use_video && self.examined.as_ref().is_some_and(|e| e.video.is_some())
    }

    /// Subtitle content that is in use.
    pub fn has_text(&self) -> bool {
        self.text.use_text
            && self
                .examined
                .as_ref()
                .is_some_and(|e| e.kind == ContentType::Subtitles)
    }

    pub fn has_audio(&self) -> bool {
        self.audio.use_audio
            && self
                .examined
                .as_ref()
                .is_some_and(|e| e.audio.get(self.audio.stream).is_some())
    }

    /// The content's own frame rate (the override if set).
    pub fn frame_rate(&self) -> Option<Rational> {
        self.video
            .frame_rate_override
            .or_else(|| self.examined.as_ref()?.video.as_ref().map(|v| v.frame_rate))
    }
}

/// What examining a file learns (a serde copy of `kdcp_media::MediaInfo`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Examined {
    pub kind: ContentType,
    pub format: String,
    pub duration_seconds: Option<f64>,
    pub video: Option<ExaminedVideo>,
    pub audio: Vec<ExaminedAudio>,
    /// The picture is JPEG2000 X'Y'Z' (a `.j2c` folder or a DCP picture track file): frames can
    /// be copied into the DCP without encoding ([`Reencode`]).
    pub j2k: bool,
}

impl Default for Examined {
    fn default() -> Self {
        Examined {
            kind: ContentType::Movie,
            format: String::new(),
            duration_seconds: None,
            video: None,
            audio: Vec::new(),
            j2k: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentType {
    /// A video (and/or audio) file decoded with FFmpeg.
    #[default]
    Movie,
    /// A folder of numbered images.
    ImageSequence,
    /// A single image shown for `timing.still_length` frames.
    Still,
    /// A subtitle file (SRT, ASS/SSA, SMPTE or Interop XML).
    Subtitles,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExaminedVideo {
    pub width: u32,
    pub height: u32,
    pub frame_rate: Rational,
    pub sample_aspect: Rational,
    /// Frame count (from the container, or duration × rate).
    pub frames: u64,
    pub colour_space: String,
    pub full_range: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExaminedAudio {
    /// Codec and profile ("AAC LC", "HE-AAC v2", "AC-3", "PCM 24-bit"); empty in projects
    /// examined before it was recorded.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub codec: String,
    pub channels: u16,
    pub sample_rate: u32,
    pub layout: String,
    /// Integrated loudness (LUFS) if measured.
    pub lufs: Option<f64>,
    pub peak_dbfs: Option<f64>,
    /// Why this stream can't be used (a codec or profile we can't decode yet), found by
    /// decoding its first frame when the content is examined. `None` when it decodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Speaker positions (a WAVE_FORMAT_EXTENSIBLE mask) when the file gives them; the default
    /// channel mapping follows them instead of guessing from the count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_mask: Option<u32>,
    /// A BWF file's start as a time of day (seconds since midnight). Shown, not applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_reference_seconds: Option<f64>,
    /// An AC-3/E-AC-3 stream's dialogue level (dBFS). Shown, not applied: use the gain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialnorm_db: Option<i8>,
    /// Two channels carrying matrix-encoded surround (Lt/Rt); mapped as L/R.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub matrix_surround: bool,
    /// Two independent mono programs (AC-3 1+1); only the first is mapped, to C.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dual_mono: bool,
    /// E-AC-3 with object audio (JOC): the objects aren't rendered, only the channel bed is used.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub objects_dropped: bool,
}

/// How much a note about a sound stream matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteLevel {
    /// Worth showing with the stream (the Audio tab, `kdcp add`).
    Detail,
    /// Also a hint: the sound is used as it is, but the user may want to know.
    Info,
    /// Also a warning hint: part of the sound isn't used, or not as the file intends.
    Warning,
}

impl ExaminedAudio {
    /// Notes for the user about how this stream is used: things a file says that we show but
    /// don't apply, or apply in a way that may surprise.
    pub fn notes(&self) -> Vec<(NoteLevel, String)> {
        let mut out = Vec::new();
        if self.dual_mono {
            out.push((
                NoteLevel::Warning,
                "two mono programs (1+1), not stereo: the first is mapped to C; map the second \
                 yourself if it is wanted"
                    .to_string(),
            ));
        }
        if self.objects_dropped {
            out.push((
                NoteLevel::Warning,
                "object audio (JOC) isn't rendered: only the channel bed is used".to_string(),
            ));
        }
        if self.matrix_surround {
            out.push((
                NoteLevel::Info,
                "matrix-encoded surround (Lt/Rt), mapped as L/R".to_string(),
            ));
        }
        if let Some(d) = self.dialnorm_db {
            out.push((
                NoteLevel::Detail,
                format!("dialnorm {d} dB (not applied; use the gain)"),
            ));
        }
        out
    }
}

/// The content's Video tab.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoSettings {
    pub use_video: bool,
    pub crop: Crop,
    /// Fit/Fill/Custom %/Stretch (plan §7.3).
    pub fit: FitMode,
    /// Position offsets, −100 to +100 percent.
    pub offset_x: f64,
    pub offset_y: f64,
    /// Overrides the file's sample aspect ratio (e.g. 2.0 for anamorphic).
    pub sample_aspect_override: Option<f64>,
    pub colour: ColourConversion,
    /// Fade in/out lengths in content frames.
    pub fade_in: u64,
    pub fade_out: u64,
    /// Fixes a mis-detected source frame rate.
    pub frame_rate_override: Option<Rational>,
    /// Which eye this is for in a 3D DCP.
    pub eye: Eye,
}

/// The eye(s) a video content item is for in a 3D DCP.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Eye {
    /// 2D content: both eyes see it.
    #[default]
    Both,
    Left,
    Right,
    /// One frame holding both eyes, left half | right half (each squeezed to half width).
    SideBySide,
    /// One frame holding both eyes, left on top (each squeezed to half height).
    TopBottom,
}

impl Default for VideoSettings {
    fn default() -> Self {
        VideoSettings {
            use_video: true,
            crop: Crop::default(),
            fit: FitMode::Fit,
            offset_x: 0.0,
            offset_y: 0.0,
            sample_aspect_override: None,
            colour: ColourConversion::REC709,
            fade_in: 0,
            fade_out: 0,
            frame_rate_override: None,
            eye: Eye::Both,
        }
    }
}

/// The content's Audio tab.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    pub use_audio: bool,
    /// Which audio stream of the file (0 = first).
    pub stream: usize,
    pub gain_db: f32,
    /// Positive delays the audio, negative advances it.
    pub delay_ms: i32,
    /// Input channels × DCP channels gain matrix.
    pub mapping: ChannelMap,
}

impl Default for AudioSettings {
    fn default() -> Self {
        AudioSettings {
            use_audio: true,
            stream: 0,
            gain_db: 0.0,
            delay_ms: 0,
            mapping: ChannelMap::silent(0, 0),
        }
    }
}

/// The content's Timed Text tab (subtitle content).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextSettings {
    pub use_text: bool,
    /// Render into the picture instead of writing a subtitle track.
    pub burn_in: bool,
    /// RFC 5646 language, e.g. `fr`. Defaults to what the file says, else the film's audio
    /// language.
    pub language: Option<String>,
    /// Added to every line's position, as fractions of the picture width/height (positive
    /// moves right/up).
    pub x_offset: f64,
    pub y_offset: f64,
    /// Font size in DCP points (792 = picture height).
    pub size: u32,
    /// Fade each subtitle in and out over this many seconds (0 = cut).
    pub fade_in: f64,
    pub fade_out: f64,
}

impl Default for TextSettings {
    fn default() -> Self {
        TextSettings {
            use_text: true,
            burn_in: false,
            language: None,
            x_offset: 0.0,
            y_offset: 0.0,
            size: 42,
            fade_in: 0.0,
            fade_out: 0.0,
        }
    }
}

/// The content's Timing tab. Positions are DCP frames; trims are content frames (DCP frames
/// for audio-only and subtitle content).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Timing {
    /// Start on the DCP timeline (DCP frames). `None` places it after the previous content.
    pub position: Option<u64>,
    pub trim_start: u64,
    pub trim_end: u64,
    /// Length of a still image, in DCP frames (default 10 s).
    pub still_length: Option<u64>,
}

impl Film {
    pub fn new(name: impl Into<String>) -> Self {
        Film {
            name: name.into(),
            ..Film::default()
        }
    }

    /// The DCP frame rate: the setting, or the best rate for the first video content.
    pub fn frame_rate(&self) -> FrameRate {
        self.dcp.frame_rate.unwrap_or_else(|| {
            self.content
                .iter()
                .filter(|c| c.has_video())
                .find_map(|c| c.frame_rate())
                .map_or(FrameRate::FPS_24, FrameRate::best_for)
        })
    }

    /// Size of the output picture in pixels.
    pub fn container_size(&self) -> (u32, u32) {
        if self.is_imf() {
            return self.imf.size.size();
        }
        self.dcp.container.size(self.dcp.resolution)
    }

    /// The ISDCF name built from the film's settings (or the plain name when ISDCF naming is
    /// off); for an IMF, its folder's name. `date` is `YYYYMMDD`.
    pub fn dcp_name(&self, date: &str) -> String {
        if self.is_imf() {
            return self.imf_name(date);
        }
        if !self.dcp.use_isdcf_name {
            return self.name.clone();
        }
        self.isdcf_name(date).build()
    }

    /// Whether any used content sends sound to the rear surrounds (Lrs/Rrs, ST 428-12 channels
    /// 11 and 12): that makes the DCP 7.1 in its name and its MCA labels.
    pub fn uses_rear_surrounds(&self) -> bool {
        self.uses_channel(DcpChannel::LeftBackSurround)
            || self.uses_channel(DcpChannel::RightBackSurround)
    }

    /// Whether any used content sends sound to `channel`.
    pub fn uses_channel(&self, channel: DcpChannel) -> bool {
        let ch = channel.index();
        self.content.iter().filter(|c| c.audio.use_audio).any(|c| {
            let m = &c.audio.mapping;
            ch < m.outputs() && (0..m.inputs()).any(|i| m.get(i, ch) != 0.0)
        })
    }

    pub fn isdcf_name(&self, date: &str) -> kdcp_dcp::naming::IsdcfName {
        let i = &self.isdcf;
        let mut modifiers = Vec::new();
        if i.temp_version {
            modifiers.push("Temp".into());
        }
        if i.pre_release {
            modifiers.push("Pre".into());
        }
        if i.red_band {
            modifiers.push("RedBand".into());
        }
        if let Some(c) = &i.chain {
            modifiers.push(c.clone());
        }
        if i.two_d_version_of_three_d {
            modifiers.push("2D".into());
        }
        if self.dcp.three_d {
            modifiers.push("3D".into());
        }
        let fps = self.frame_rate().fps();
        if fps != 24 {
            modifiers.push(fps.to_string());
        }
        let audio = match self.audio.channels {
            1 => "10",
            2 => "20",
            _ if self.uses_rear_surrounds() => "71",
            _ => "51",
        };
        kdcp_dcp::naming::IsdcfName {
            title: self.name.clone(),
            content_type: isdcf_content_type(self.dcp.content_kind).into(),
            version: i.content_version,
            modifiers,
            aspect: self.dcp.container.isdcf().into(),
            image_aspect: None,
            audio_language: i.audio_language.clone(),
            subtitle_language: self.isdcf_subtitle_language(),
            territory: i.territory.clone(),
            rating: i.rating.clone(),
            audio: audio.into(),
            // ISDCF's registry has IAB in place of the older trade names.
            audio_extras: self.immersive_audio.iter().map(|_| "IAB".into()).collect(),
            resolution: match self.dcp.resolution {
                Resolution::TwoK => "2K".into(),
                Resolution::FourK => "4K".into(),
            },
            studio: i.studio.clone(),
            date: date.into(),
            facility: i.facility.clone(),
            standard: format!(
                "{}{}",
                match self.dcp.standard {
                    Standard::Smpte => "SMPTE",
                    Standard::Interop => "IOP",
                },
                if self.dcp.three_d { "-3D" } else { "" }
            ),
            package: i.package.clone(),
        }
    }

    /// The ISDCF subtitle field: the setting if given, else derived from the first subtitle
    /// content in use (upper case for a subtitle track, lower case when burned in), else `XX`.
    pub fn isdcf_subtitle_language(&self) -> String {
        if self.isdcf.subtitle_language != "XX" {
            return self.isdcf.subtitle_language.clone();
        }
        self.content.iter().find(|c| c.has_text()).map_or_else(
            || "XX".into(),
            |c| {
                let lang = c
                    .text
                    .language
                    .clone()
                    .unwrap_or_else(|| self.audio.language.clone());
                let code: String = lang
                    .split('-')
                    .next()
                    .unwrap_or("xx")
                    .chars()
                    .take(2)
                    .collect();
                if c.text.burn_in {
                    code.to_lowercase()
                } else {
                    code.to_uppercase()
                }
            },
        )
    }

    /// Loads `project.kdcp` from a project folder (or a direct path to the file).
    pub fn load(path: &Path) -> Result<Film> {
        let file = project_file(path);
        let text = std::fs::read_to_string(&file).map_err(|e| Error::Io(file.clone(), e))?;
        let mut value: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| Error::Parse(file.clone(), e))?;
        let version = value
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1) as u32;
        if version > SCHEMA_VERSION {
            return Err(Error::TooNew(file, version));
        }
        migrate(&mut value, version);
        let mut film: Film =
            serde_json::from_value(value).map_err(|e| Error::Parse(file.clone(), e))?;
        film.schema_version = SCHEMA_VERSION;
        Ok(film)
    }

    /// Writes `project.kdcp` into the project folder (atomically: temp file + rename).
    pub fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir).map_err(|e| Error::Io(dir.into(), e))?;
        let file = dir.join(PROJECT_FILE);
        let tmp = dir.join(format!("{PROJECT_FILE}.tmp"));
        let json = serde_json::to_string_pretty(self).expect("Film serialises");
        std::fs::write(&tmp, json + "\n").map_err(|e| Error::Io(tmp.clone(), e))?;
        std::fs::rename(&tmp, &file).map_err(|e| Error::Io(file, e))
    }

    /// The film's settings without its content: a template.
    pub fn to_template(&self) -> Film {
        Film {
            content: Vec::new(),
            output: None,
            sign_language: None,
            immersive_audio: None,
            ..self.clone()
        }
    }

    /// A new film from a template, named `name`.
    pub fn from_template(template: &Film, name: impl Into<String>) -> Film {
        Film {
            name: name.into(),
            ..template.to_template()
        }
    }
}

/// A folder-safe version of a name: letters, digits, `-`, `_` and spaces; everything else
/// becomes `_`. Never empty.
pub fn safe_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let s = s.trim().trim_start_matches('.').to_string();
    if s.is_empty() { "film".into() } else { s }
}

/// `project.kdcp` inside `path` if it is a folder, else `path` itself.
pub fn project_file(path: &Path) -> PathBuf {
    if path.is_dir() || path.extension().is_none() {
        path.join(PROJECT_FILE)
    } else {
        path.to_path_buf()
    }
}

/// Upgrades a project file's JSON from `from_version` to [`SCHEMA_VERSION`]. Schema 1 is the
/// first, so there is nothing to do yet; add a step per version bump here.
pub fn migrate(_value: &mut serde_json::Value, from_version: u32) {
    debug_assert!(from_version <= SCHEMA_VERSION);
}

/// ISDCF content-type code for a CPL content kind.
pub fn isdcf_content_type(kind: ContentKind) -> &'static str {
    match kind {
        ContentKind::Feature => "FTR",
        ContentKind::Trailer => "TLR",
        ContentKind::Teaser => "TSR",
        ContentKind::Test => "TST",
        ContentKind::Advertisement => "ADV",
        ContentKind::Short => "SHR",
        ContentKind::Transitional => "XSN",
        ContentKind::Rating => "RTG",
        ContentKind::Policy => "POL",
        ContentKind::Psa => "PSA",
        ContentKind::Episode => "EPS",
        ContentKind::Promo => "PRO",
        ContentKind::Clip => "CLP",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_tolerates_missing_and_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let mut film = Film::new("My Film");
        film.dcp.container = Container::Scope;
        film.markers.ffec = Some(100);
        film.content.push(Content::new("/media/a.mov"));
        film.save(dir.path()).unwrap();
        assert_eq!(Film::load(dir.path()).unwrap(), film);

        std::fs::write(
            dir.path().join(PROJECT_FILE),
            r#"{"schema_version":1,"name":"Old","future_field":42,"dcp":{"container":"scope"}}"#,
        )
        .unwrap();
        let old = Film::load(dir.path()).unwrap();
        assert_eq!(old.name, "Old");
        assert_eq!(old.dcp.container, Container::Scope);
        assert_eq!(old.dcp.bandwidth_mbps, 250);
    }

    #[test]
    fn refuses_newer_schema() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(PROJECT_FILE), r#"{"schema_version":99}"#).unwrap();
        assert!(matches!(Film::load(dir.path()), Err(Error::TooNew(_, 99))));
    }

    #[test]
    fn isdcf_name_follows_settings() {
        let mut film = Film::new("Tears of Steel");
        film.dcp.container = Container::Scope;
        film.isdcf.rating = Some("NR".into());
        assert_eq!(
            film.dcp_name("20261009"),
            "TEARS-OF-STEEL_FTR-1_S_EN-XX_US-NR_51_2K_KET_20261009_KET_SMPTE_OV"
        );
        // 7.1 only when something plays from the rear surrounds, not by channel count.
        film.audio.channels = 16;
        let mut c = Content::new("a.wav");
        c.audio.mapping = ChannelMap::default_for(6, 16);
        film.content.push(c);
        assert!(film.dcp_name("20261009").contains("_51_"));
        film.content[0].audio.mapping = ChannelMap::default_for(8, 16);
        assert!(film.dcp_name("20261009").contains("_71_"));
        film.content[0].audio.use_audio = false;
        assert!(film.dcp_name("20261009").contains("_51_"));
        film.dcp.use_isdcf_name = false;
        assert_eq!(film.dcp_name("20261009"), "Tears of Steel");
    }

    #[test]
    fn template_drops_content() {
        let mut film = Film::new("A");
        film.dcp.resolution = Resolution::FourK;
        film.content.push(Content::new("x.mov"));
        let t = Film::from_template(&film, "B");
        assert_eq!((t.name.as_str(), t.content.len()), ("B", 0));
        assert_eq!(t.dcp.resolution, Resolution::FourK);
    }
}

/// Templates: a film's settings without its content, stored as `<config>/templates/<name>.kdcp`.
pub mod templates {
    use std::path::{Path, PathBuf};

    use crate::{Film, Result, safe_name};

    pub const EXTENSION: &str = "kdcp";

    pub fn dir(config: &Path) -> PathBuf {
        config.join("templates")
    }

    /// Saves `film`'s settings (no content) as template `name`; returns the file.
    pub fn save(config: &Path, name: &str, film: &Film) -> Result<PathBuf> {
        let d = dir(config);
        std::fs::create_dir_all(&d).map_err(|e| crate::Error::Io(d.clone(), e))?;
        let path = d.join(format!("{}.{EXTENSION}", safe_name(name)));
        let json = serde_json::to_string_pretty(&film.to_template()).expect("Film serialises");
        std::fs::write(&path, json + "\n").map_err(|e| crate::Error::Io(path.clone(), e))?;
        Ok(path)
    }

    /// `(name, file)` of every template, sorted by name.
    pub fn list(config: &Path) -> Vec<(String, PathBuf)> {
        let mut out: Vec<(String, PathBuf)> = std::fs::read_dir(dir(config))
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == EXTENSION))
            .filter_map(|p| Some((p.file_stem()?.to_string_lossy().into_owned(), p)))
            .collect();
        out.sort();
        out
    }
}

#[cfg(test)]
mod template_tests {
    use super::*;

    #[test]
    fn save_list_and_use_a_template() {
        let dir = tempfile::tempdir().unwrap();
        let mut film = Film::new("Ad");
        film.dcp.container = Container::Scope;
        film.content.push(Content::new("x.mov"));
        let file = templates::save(dir.path(), "Cinema ads / 2K", &film).unwrap();
        assert!(file.ends_with("Cinema ads _ 2K.kdcp"));
        let listed = templates::list(dir.path());
        assert_eq!(listed.len(), 1);
        let loaded = Film::load(&listed[0].1).unwrap();
        assert!(loaded.content.is_empty());
        let fresh = Film::from_template(&loaded, "New");
        assert_eq!(
            (fresh.name.as_str(), fresh.dcp.container),
            ("New", Container::Scope)
        );
        assert_eq!(safe_name("../x"), "___x");
        assert_eq!(safe_name("   "), "film");
    }
}

#[cfg(test)]
mod dual_mono_tests {
    use super::*;

    fn dual_mono() -> Examined {
        Examined {
            audio: vec![ExaminedAudio {
                codec: "AC-3".into(),
                channels: 2,
                sample_rate: 48_000,
                layout: "stereo".into(),
                lufs: None,
                peak_dbfs: None,
                problem: None,
                channel_mask: None,
                time_reference_seconds: None,
                dialnorm_db: Some(-27),
                matrix_surround: false,
                dual_mono: true,
                objects_dropped: false,
            }],
            ..Examined::default()
        }
    }

    /// AC-3 1+1 is two programs, not stereo: the first goes to C, the second nowhere.
    #[test]
    fn dual_mono_maps_the_first_program_to_centre() {
        let mut c = Content::new("x.ac3");
        c.set_examined(dual_mono(), 6);
        let m = &c.audio.mapping;
        for o in 0..6 {
            assert_eq!(m.get(0, o), if o == 2 { 1.0 } else { 0.0 });
            assert_eq!(m.get(1, o), 0.0);
        }
        let notes = c.examined.as_ref().unwrap().audio[0].notes();
        assert_eq!(notes[0].0, NoteLevel::Warning);
        assert!(notes[0].1.contains("two mono programs"), "{notes:?}");
        assert_eq!(notes[1].0, NoteLevel::Detail);
        assert!(notes[1].1.contains("-27 dB"), "{notes:?}");
        // A stereo DCP has no C: the first program goes to both sides.
        let mut c = Content::new("x.ac3");
        c.set_examined(dual_mono(), 2);
        assert_eq!(
            (c.audio.mapping.get(0, 0), c.audio.mapping.get(0, 1)),
            (1.0, 1.0)
        );
    }

    /// Projects saved before these fields existed still load, and plain streams don't grow them.
    #[test]
    fn ac3_fields_are_optional_in_json() {
        let mut a = dual_mono().audio.remove(0);
        a.dialnorm_db = None;
        a.dual_mono = false;
        let json = serde_json::to_string(&a).unwrap();
        assert!(
            !json.contains("dialnorm") && !json.contains("dual_mono"),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<ExaminedAudio>(&json).unwrap(), a);
    }
}

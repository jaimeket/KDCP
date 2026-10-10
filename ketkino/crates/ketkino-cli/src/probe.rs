//! `ketkino probe`: stream and container info, with ffprobe's field names where they exist so
//! the two can be compared field by field.

use ketkino_core::{ByteSource, ColourMatrix, ColourPrimaries, ColourRange, FileSource, Rational, Result, StreamKind, TransferFunction};
use ketkino_format::{MediaInfo, StreamInfo};
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::Arc;

pub fn probe_file(path: &Path) -> Result<MediaInfo> {
    let src: Arc<dyn ByteSource> = Arc::new(FileSource::open(path)?);
    Ok(ketkino_format::open(src)?.info().clone())
}

fn ratio(r: Rational) -> String {
    format!("{}/{}", r.num, r.den)
}

fn secs(t: ketkino_core::Timestamp) -> String {
    format!("{:.6}", t.seconds())
}

pub fn to_json(info: &MediaInfo) -> Value {
    let mut format = Map::new();
    format.insert("format_name".into(), info.container.name().into());
    if let Some(d) = info.duration {
        format.insert("duration".into(), secs(d).into());
    }
    let tags: Map<String, Value> = info.metadata.iter().map(|(k, v)| (k.clone(), v.clone().into())).collect();
    if !tags.is_empty() {
        format.insert("tags".into(), tags.into());
    }
    json!({ "format": format, "streams": info.streams.iter().map(stream_json).collect::<Vec<_>>() })
}

fn stream_json(s: &StreamInfo) -> Value {
    let mut m = Map::new();
    let mut put = |k: &str, v: Value| {
        m.insert(k.into(), v);
    };
    put("index", s.index.into());
    put(
        "codec_type",
        match s.kind {
            StreamKind::Video => "video",
            StreamKind::Audio => "audio",
            StreamKind::Subtitle => "subtitle",
            StreamKind::Timecode | StreamKind::Data => "data",
        }
        .into(),
    );
    put("codec_name", s.codec.name().into());
    if let Some(t) = &s.codec_tag {
        put("codec_tag_string", t.clone().into());
    }
    put("time_base", ratio(s.time_base).into());
    if let Some(d) = s.duration {
        put("duration", secs(d).into());
    }
    if let Some(n) = s.packets {
        put("nb_frames", n.to_string().into());
    }
    if let Some(l) = &s.language {
        put("language", l.clone().into());
    }
    if let Some(v) = &s.video {
        put("width", v.width.into());
        put("height", v.height.into());
        put("sample_aspect_ratio", ratio(v.sar).into());
        put("avg_frame_rate", ratio(v.avg_frame_rate).into());
        put(
            "field_order",
            match v.interlaced_tff {
                None => "progressive",
                Some(true) => "tt",
                Some(false) => "bb",
            }
            .into(),
        );
        if v.rotation != 0 {
            put("rotation", (v.rotation as u32 * 90).into());
        }
        let c = &v.colour;
        if let Some(n) = primaries_name(c.primaries) {
            put("color_primaries", n.into());
        }
        if let Some(n) = transfer_name(c.transfer) {
            put("color_transfer", n.into());
        }
        if let Some(n) = matrix_name(c.matrix) {
            put("color_space", n.into());
        }
        match c.range {
            ColourRange::Limited => put("color_range", "tv".into()),
            ColourRange::Full => put("color_range", "pc".into()),
            ColourRange::Unspecified => {}
        }
    }
    if let Some(a) = &s.audio {
        put("sample_rate", a.sample_rate.to_string().into());
        put("channels", a.channels.into());
        if let Some(b) = a.bits_per_sample {
            put("bits_per_sample", b.into());
        }
    }
    if let Some(tc) = &s.start_timecode {
        put("timecode", tc.clone().into());
    }
    Value::Object(m)
}

fn primaries_name(p: ColourPrimaries) -> Option<&'static str> {
    Some(match p {
        ColourPrimaries::Bt709 => "bt709",
        ColourPrimaries::Bt470bg => "bt470bg",
        ColourPrimaries::Smpte170m => "smpte170m",
        ColourPrimaries::Bt2020 => "bt2020",
        ColourPrimaries::DciP3 => "smpte431",
        ColourPrimaries::DisplayP3 => "smpte432",
        ColourPrimaries::Unspecified => return None,
    })
}

fn transfer_name(t: TransferFunction) -> Option<&'static str> {
    Some(match t {
        TransferFunction::Bt709 => "bt709",
        TransferFunction::Srgb => "iec61966-2-1",
        TransferFunction::Gamma22 => "gamma22",
        TransferFunction::Gamma28 => "gamma28",
        TransferFunction::Linear => "linear",
        TransferFunction::Pq => "smpte2084",
        TransferFunction::Hlg => "arib-std-b67",
        TransferFunction::Unspecified => return None,
    })
}

fn matrix_name(m: ColourMatrix) -> Option<&'static str> {
    Some(match m {
        ColourMatrix::Identity => "gbr",
        ColourMatrix::Bt709 => "bt709",
        ColourMatrix::Bt601 => "smpte170m",
        ColourMatrix::Bt2020Ncl => "bt2020nc",
        ColourMatrix::Unspecified => return None,
    })
}

/// A short human-readable summary.
pub fn to_text(path: &Path, info: &MediaInfo) -> String {
    use std::fmt::Write;
    let mut out = format!("{}: {}", path.display(), info.container.name());
    if let Some(d) = info.duration {
        let _ = write!(out, ", {:.3} s", d.seconds());
    }
    out.push('\n');
    for s in &info.streams {
        let _ = write!(out, "  #{} {:?} {}", s.index, s.kind, s.codec.name());
        if let Some(v) = &s.video {
            let _ = write!(out, " {}x{} {:.3} fps", v.width, v.height, v.avg_frame_rate.as_f64());
        }
        if let Some(a) = &s.audio {
            let _ = write!(out, " {} Hz {} ch", a.sample_rate, a.channels);
        }
        if let Some(tc) = &s.start_timecode {
            let _ = write!(out, " start {tc}");
        }
        out.push('\n');
    }
    out
}

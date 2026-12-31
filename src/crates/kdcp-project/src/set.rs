//! `kdcp set <project> key=value`: edits any field of a [`Film`] by a dotted path through its
//! JSON form, so every setting is reachable without a hand-written list.
//!
//! - Paths follow the `project.kdcp` field names: `dcp.container=scope`,
//!   `dcp.bandwidth_mbps=200`, `markers.ffec=1440`, `content.0.audio.gain_db=-3`.
//! - Values are JSON when they parse as JSON (`200`, `true`, `null`, `{"mode":"fit"}`), else
//!   strings (`scope`).
//! - Shorthands: `…video.fit=fit|fill|stretch|105%|105%:98%`, `…video.crop=L,R,T,B`, and
//!   `dcp.frame_rate=25` / `…frame_rate_override=24000/1001`.

use serde_json::Value;

use crate::{Error, Film, Result};

/// Applies one `path=value` assignment.
pub fn apply(film: &mut Film, assignment: &str) -> Result<()> {
    let (path, raw) = assignment
        .split_once('=')
        .ok_or_else(|| Error::Invalid(format!("expected key=value, got {assignment:?}")))?;
    let (path, raw) = (path.trim(), raw.trim());
    let value = shorthand(path, raw)?.unwrap_or_else(|| {
        serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_string()))
    });
    let mut json = serde_json::to_value(&*film).expect("Film serialises");
    let slot = walk(&mut json, path)?;
    *slot = value;
    *film =
        serde_json::from_value(json).map_err(|e| Error::Invalid(format!("{path}={raw}: {e}")))?;
    Ok(())
}

/// The current value at `path`, as JSON (for `kdcp set` feedback and `kdcp info`).
pub fn get(film: &Film, path: &str) -> Result<Value> {
    let mut json = serde_json::to_value(film).expect("Film serialises");
    walk(&mut json, path).map(|v| v.clone())
}

fn walk<'a>(mut v: &'a mut Value, path: &str) -> Result<&'a mut Value> {
    for seg in path.split('.') {
        v = match v {
            Value::Object(map) if map.contains_key(seg) => map.get_mut(seg).expect("checked"),
            // Optional sub-objects that are currently null can't be walked into.
            Value::Array(items) => {
                let i: usize = seg
                    .parse()
                    .map_err(|_| Error::Invalid(format!("{path}: {seg:?} is not an index")))?;
                let n = items.len();
                items
                    .get_mut(i)
                    .ok_or_else(|| Error::Invalid(format!("{path}: index {i} of {n}")))?
            }
            _ => return Err(Error::Invalid(format!("{path}: no field {seg:?}"))),
        };
    }
    Ok(v)
}

fn shorthand(path: &str, raw: &str) -> Result<Option<Value>> {
    let bad = |what: &str| Error::Invalid(format!("{path}={raw}: {what}"));
    // `reference=<OV folder>` makes this a VF of that DCP; `reference=none` goes back to an OV.
    if path == "reference" && !raw.starts_with('{') {
        return Ok(Some(if raw.eq_ignore_ascii_case("none") {
            Value::Null
        } else {
            serde_json::json!({ "path": raw, "cpl": null })
        }));
    }
    // `sign_language=<VP9 file>` adds the video; `sign_language.language=fsl` names the language;
    // `sign_language=none` takes it off.
    if path == "sign_language" && !raw.starts_with('{') {
        return Ok(Some(if raw.eq_ignore_ascii_case("none") {
            Value::Null
        } else {
            serde_json::to_value(crate::SignLanguage::new(raw)).expect("SignLanguage serialises")
        }));
    }
    // `immersive_audio=<MXF>` adds the track, `immersive_audio=["reel1.mxf","reel2.mxf"]` several
    // in order, and `immersive_audio=none` takes it off.
    if path == "immersive_audio" && !raw.starts_with('{') {
        let files = match serde_json::from_str(raw) {
            Ok(Value::Array(files)) => Value::Array(files),
            _ if raw.eq_ignore_ascii_case("none") => return Ok(Some(Value::Null)),
            _ => serde_json::json!([raw]),
        };
        return Ok(Some(serde_json::json!({ "files": files })));
    }
    if path.ends_with("video.fit") && !raw.starts_with('{') {
        let v = match raw.to_ascii_lowercase().as_str() {
            "fit" => serde_json::json!({"mode": "fit"}),
            "fill" => serde_json::json!({"mode": "fill"}),
            "stretch" => serde_json::json!({"mode": "stretch"}),
            p => {
                let pct = |s: &str| -> Result<f64> {
                    s.trim_end_matches('%').parse().map_err(|_| {
                        bad("use fit, fill, stretch or a percentage like 105% or 105%:98%")
                    })
                };
                let (x, y) = match p.split_once(':') {
                    Some((x, y)) => (pct(x)?, pct(y)?),
                    None => (pct(p)?, pct(p)?),
                };
                serde_json::json!({"mode": "custom", "percent_x": x, "percent_y": y})
            }
        };
        return Ok(Some(v));
    }
    if path.ends_with("video.crop") && raw.contains(',') {
        let n: Vec<u32> = raw
            .split(',')
            .map(|s| {
                s.trim()
                    .parse()
                    .map_err(|_| bad("crop is L,R,T,B in pixels"))
            })
            .collect::<Result<_>>()?;
        if n.len() != 4 {
            return Err(bad("crop is L,R,T,B in pixels"));
        }
        return Ok(Some(
            serde_json::json!({"left": n[0], "right": n[1], "top": n[2], "bottom": n[3]}),
        ));
    }
    if path.ends_with("frame_rate_override") && raw != "null" {
        let (n, d) = raw.split_once('/').unwrap_or((raw, "1"));
        let n: i64 = n.parse().map_err(|_| bad("rate like 25 or 24000/1001"))?;
        let d: i64 = d.parse().map_err(|_| bad("rate like 25 or 24000/1001"))?;
        let r = kdcp_core::Rational::new(n, d).map_err(|e| bad(&e.to_string()))?;
        return Ok(Some(serde_json::to_value(r).expect("Rational serialises")));
    }
    if path == "dcp.frame_rate" && raw != "null" {
        let fps: u32 = raw.parse().map_err(|_| bad("frame rate like 24"))?;
        let r = kdcp_core::FrameRate::new(fps).map_err(|e| bad(&e.to_string()))?;
        return Ok(Some(serde_json::to_value(r).expect("FrameRate serialises")));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Container, Content};
    use kdcp_image::fit::FitMode;

    #[test]
    fn sets_fields_by_path_with_shorthands() {
        let mut f = Film::new("x");
        f.content.push(Content::new("a.mov"));
        for a in [
            "dcp.container=scope",
            "dcp.bandwidth_mbps=200",
            "dcp.higher_bitrates=true",
            "dcp.quality=high",
            "dcp.frame_rate=25",
            "markers.ffec=1440",
            "name=My Film",
            "content.0.video.fit=105%",
            "content.0.video.crop=10,10,0,4",
            "content.0.audio.gain_db=-3.5",
            "content.0.video.frame_rate_override=24000/1001",
        ] {
            apply(&mut f, a).unwrap_or_else(|e| panic!("{a}: {e}"));
        }
        assert_eq!(f.dcp.container, Container::Scope);
        assert_eq!((f.dcp.bandwidth_mbps, f.markers.ffec), (200, Some(1440)));
        assert!(f.dcp.higher_bitrates);
        assert_eq!(f.dcp.quality, crate::JpegQuality::High);
        assert_eq!(
            Film::new("y").dcp.quality,
            crate::JpegQuality::Standard,
            "default"
        );
        assert_eq!(f.dcp.max_bandwidth_mbps(), 500);
        assert!(!Film::new("y").dcp.higher_bitrates, "off by default");
        assert_eq!(Film::new("y").dcp.max_bandwidth_mbps(), 250);
        assert_eq!(f.frame_rate().fps(), 25);
        assert_eq!(f.name, "My Film");
        let c = &f.content[0];
        assert_eq!(c.video.fit, FitMode::custom(105.0));
        assert_eq!((c.video.crop.left, c.video.crop.bottom), (10, 4));
        assert_eq!(c.audio.gain_db, -3.5);
        assert!(c.video.frame_rate_override.is_some());
        assert_eq!(get(&f, "dcp.container").unwrap(), "scope");
        apply(&mut f, "sign_language=sign.webm").unwrap();
        apply(&mut f, "sign_language.language=fsl").unwrap();
        let s = f.sign_language.clone().unwrap();
        assert_eq!((s.path.to_str(), &*s.language), (Some("sign.webm"), "fsl"));
        apply(&mut f, "sign_language=none").unwrap();
        assert_eq!(f.sign_language, None);
        let files = |f: &Film| f.immersive_audio.clone().map(|i| i.files);
        apply(&mut f, "immersive_audio=mix.mxf").unwrap();
        assert_eq!(files(&f), Some(vec!["mix.mxf".into()]));
        assert!(f.isdcf_name("20261231").build().contains("-IAB_"));
        apply(&mut f, r#"immersive_audio=["r1.mxf","r2.mxf"]"#).unwrap();
        assert_eq!(files(&f), Some(vec!["r1.mxf".into(), "r2.mxf".into()]));
        apply(&mut f, "immersive_audio=none").unwrap();
        assert_eq!(files(&f), None);
    }

    #[test]
    fn rejects_unknown_paths_and_bad_values() {
        let mut f = Film::new("x");
        assert!(apply(&mut f, "dcp.nope=1").is_err());
        assert!(apply(&mut f, "dcp.container=round").is_err());
        assert!(apply(&mut f, "content.3.name=x").is_err());
        assert!(apply(&mut f, "no-equals").is_err());
        assert_eq!(f, Film::new("x"), "failed sets leave the film unchanged");
    }
}

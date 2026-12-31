//! The visual weighting setting: `off`, `cinema` or a viewing distance in picture heights.

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

/// Whether the encoder discounts errors that can't be seen from a viewing distance.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum VisualWeighting {
    /// Every error counts the same (highest PSNR).
    #[default]
    Off,
    /// For a cinema audience: [`VisualWeighting::CINEMA_DISTANCE`].
    Cinema,
    /// For this many picture heights.
    Distance(f64),
}

impl VisualWeighting {
    /// The nearer half of a cinema's seats; further back even less can be seen.
    pub const CINEMA_DISTANCE: f64 = 2.0;
    pub const MIN_DISTANCE: f64 = 0.5;
    pub const MAX_DISTANCE: f64 = 10.0;

    /// Picture heights from the screen, or `None` when off.
    pub fn distance(self) -> Option<f64> {
        match self {
            VisualWeighting::Off => None,
            VisualWeighting::Cinema => Some(Self::CINEMA_DISTANCE),
            VisualWeighting::Distance(d) => Some(d),
        }
    }
}

impl std::str::FromStr for VisualWeighting {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(VisualWeighting::Off),
            "cinema" => Ok(VisualWeighting::Cinema),
            t => match t.parse::<f64>() {
                Ok(d) if (Self::MIN_DISTANCE..=Self::MAX_DISTANCE).contains(&d) => {
                    Ok(VisualWeighting::Distance(d))
                }
                _ => Err(format!(
                    "visual weighting {s:?}: use off, cinema or a distance of {} to {} picture \
                     heights",
                    Self::MIN_DISTANCE,
                    Self::MAX_DISTANCE
                )),
            },
        }
    }
}

impl Serialize for VisualWeighting {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            VisualWeighting::Off => s.serialize_str("off"),
            VisualWeighting::Cinema => s.serialize_str("cinema"),
            VisualWeighting::Distance(d) => s.serialize_f64(*d),
        }
    }
}

impl<'de> Deserialize<'de> for VisualWeighting {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Number(f64),
            Text(String),
        }
        match Raw::deserialize(d)? {
            Raw::Number(n) => n.to_string().parse(),
            Raw::Text(t) => t.parse(),
        }
        .map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_it_writes_and_refuses_the_rest() {
        for (v, json) in [
            (VisualWeighting::Off, "\"off\""),
            (VisualWeighting::Cinema, "\"cinema\""),
            (VisualWeighting::Distance(1.5), "1.5"),
        ] {
            assert_eq!(serde_json::to_string(&v).unwrap(), json);
            assert_eq!(serde_json::from_str::<VisualWeighting>(json).unwrap(), v);
        }
        for bad in ["0", "0.2", "50", "\"near\"", "true"] {
            assert!(
                serde_json::from_str::<VisualWeighting>(bad).is_err(),
                "{bad}"
            );
        }
        let mut film = crate::Film::new("x");
        crate::set::apply(&mut film, "dcp.visual_weighting=cinema").unwrap();
        assert_eq!(film.dcp.visual_weighting, VisualWeighting::Cinema);
        crate::set::apply(&mut film, "dcp.visual_weighting=3").unwrap();
        assert_eq!(film.dcp.visual_weighting.distance(), Some(3.0));
    }
}

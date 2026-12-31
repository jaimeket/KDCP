//! ISDCF Digital Cinema Naming Convention (v9.x) for DCP and CPL names.
//!
//! `Title_ContentType-Ver_Aspect_Lang-Sub_Territory-Rating_Audio_Res_Studio_Date_Facility_Std_Pkg`
//! e.g. `MYFILM_FTR-1_F_EN-XX_US-13_51_2K_KET_20261008_KET_SMPTE_OV`.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsdcfName {
    pub title: String,
    /// FTR, TLR, TSR, SHR, TST, ADV, XSN, RTG, POL, PSA, EPS, PRO, CLP, STR, TRN…
    pub content_type: String,
    pub version: u32,
    /// Extra content-type modifiers, e.g. `Temp`, `Pre`, `RedBand`, `3D`, `48`.
    pub modifiers: Vec<String>,
    /// `F`, `S` or `C` (Flat, Scope, Full).
    pub aspect: String,
    /// Image aspect inside the container when it differs, e.g. `178` → `F-178`.
    pub image_aspect: Option<String>,
    pub audio_language: String,
    /// `XX` for no subtitles; lowercase means burned-in.
    pub subtitle_language: String,
    pub territory: String,
    pub rating: Option<String>,
    /// `20`, `51`, `71`… plus `HI`, `VI`, `ATMOS` suffixes.
    pub audio: String,
    pub audio_extras: Vec<String>,
    /// `2K` or `4K`.
    pub resolution: String,
    pub studio: String,
    /// `YYYYMMDD`
    pub date: String,
    pub facility: String,
    /// `SMPTE` or `IOP` (plus `-3D` for stereoscopic).
    pub standard: String,
    /// `OV` (original version) or `VF` (version file).
    pub package: String,
}

/// ISDCF limits the title field to 14 characters.
pub const MAX_TITLE: usize = 14;

impl IsdcfName {
    /// The name, with each field cleaned (no spaces or underscores inside fields).
    pub fn build(&self) -> String {
        let clean = |s: &str| -> String {
            s.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect()
        };
        let title: String = clean(&self.title.to_uppercase().replace(' ', "-"))
            .chars()
            .take(MAX_TITLE)
            .collect();
        let mut content = format!("{}-{}", clean(&self.content_type), self.version);
        for m in &self.modifiers {
            content.push('-');
            content.push_str(&clean(m));
        }
        let aspect = match &self.image_aspect {
            Some(a) => format!("{}-{}", clean(&self.aspect), clean(a)),
            None => clean(&self.aspect),
        };
        let language = format!(
            "{}-{}",
            clean(&self.audio_language),
            clean(&self.subtitle_language)
        );
        let territory = match &self.rating {
            Some(r) => format!("{}-{}", clean(&self.territory), clean(r)),
            None => clean(&self.territory),
        };
        let mut audio = clean(&self.audio);
        for e in &self.audio_extras {
            audio.push('-');
            audio.push_str(&clean(e));
        }
        [
            title,
            content,
            aspect,
            language,
            territory,
            audio,
            clean(&self.resolution),
            clean(&self.studio),
            clean(&self.date),
            clean(&self.facility),
            clean(&self.standard),
            clean(&self.package),
        ]
        .into_iter()
        .filter(|f| !f.is_empty())
        .collect::<Vec<_>>()
        .join("_")
    }

    /// Warnings for the hints panel (empty when the name follows the convention).
    pub fn warnings(&self) -> Vec<String> {
        let mut w = Vec::new();
        if self.title.chars().count() > MAX_TITLE {
            w.push(format!(
                "title is longer than {MAX_TITLE} characters and will be cut"
            ));
        }
        if self.date.len() != 8 || !self.date.chars().all(|c| c.is_ascii_digit()) {
            w.push("date should be YYYYMMDD".into());
        }
        if !matches!(self.package.as_str(), "OV" | "VF") {
            w.push("package should be OV or VF".into());
        }
        w
    }
}

/// Fields of an existing name to change; `None` leaves a field as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FieldChanges {
    pub subtitle_language: Option<String>,
    pub resolution: Option<String>,
    /// `OV` or `VF`.
    pub package: Option<String>,
}

/// `name` with some ISDCF fields changed. A name that doesn't follow the convention comes back
/// as it is.
pub fn update_fields(name: &str, changes: &FieldChanges) -> String {
    let mut fields: Vec<String> = name.split('_').map(str::to_string).collect();
    let find = |fields: &[String], wanted: &[&str]| {
        fields
            .iter()
            .rposition(|f| wanted.iter().any(|w| f.eq_ignore_ascii_case(w)))
    };
    // The fields up to the language are fixed: Title_Content_Aspect_Language.
    let is_isdcf = fields.len() >= 8
        && find(&fields, &["2K", "4K"]).is_some()
        && fields[3].contains('-')
        && fields
            .iter()
            .any(|f| f.starts_with("SMPTE") || f.starts_with("IOP"));
    if !is_isdcf {
        return name.to_string();
    }
    if let (Some(r), Some(i)) = (&changes.resolution, find(&fields, &["2K", "4K"])) {
        fields[i] = r.clone();
    }
    if let Some(l) = &changes.subtitle_language {
        let audio = fields[3].split('-').next().unwrap_or("XX").to_string();
        fields[3] = format!("{audio}-{l}");
    }
    if let (Some(p), Some(i)) = (&changes.package, find(&fields, &["OV", "VF"])) {
        fields[i] = p.clone();
    }
    fields.join("_")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> IsdcfName {
        IsdcfName {
            title: "My Film".into(),
            content_type: "FTR".into(),
            version: 1,
            modifiers: vec![],
            aspect: "F".into(),
            image_aspect: None,
            audio_language: "EN".into(),
            subtitle_language: "XX".into(),
            territory: "US".into(),
            rating: Some("13".into()),
            audio: "51".into(),
            audio_extras: vec![],
            resolution: "2K".into(),
            studio: "KET".into(),
            date: "20261008".into(),
            facility: "KET".into(),
            standard: "SMPTE".into(),
            package: "OV".into(),
        }
    }

    #[test]
    fn standard_example() {
        assert_eq!(
            example().build(),
            "MY-FILM_FTR-1_F_EN-XX_US-13_51_2K_KET_20261008_KET_SMPTE_OV"
        );
        assert!(example().warnings().is_empty());
    }

    #[test]
    fn long_title_is_cut_and_modifiers_join() {
        let name = IsdcfName {
            title: "A Very Long Film Title Indeed".into(),
            modifiers: vec!["Temp".into(), "3D".into()],
            image_aspect: Some("178".into()),
            audio_extras: vec!["HI".into(), "VI".into()],
            rating: None,
            territory: "INT".into(),
            ..example()
        };
        assert_eq!(
            name.build(),
            "A-VERY-LONG-FI_FTR-1-Temp-3D_F-178_EN-XX_INT_51-HI-VI_2K_KET_20261008_KET_SMPTE_OV"
        );
        assert_eq!(name.warnings().len(), 1);
    }

    #[test]
    fn fields_of_an_existing_name_change() {
        let name = "FILM_FTR-1-3D_F-178_EN-FR-CCAP_US-13_51_4K_KET_20261008_KET_SMPTE-3D_VF";
        let c = FieldChanges {
            subtitle_language: Some("ES".into()),
            resolution: Some("2K".into()),
            package: Some("OV".into()),
        };
        assert_eq!(
            update_fields(name, &c),
            "FILM_FTR-1-3D_F-178_EN-ES_US-13_51_2K_KET_20261008_KET_SMPTE-3D_OV"
        );
        assert_eq!(update_fields(name, &FieldChanges::default()), name);
        assert_eq!(update_fields("Some 4K_film", &c), "Some 4K_film");
    }
}

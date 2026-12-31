//! Composition Playlist (SMPTE ST 429-7) with ST 429-16 composition metadata for Bv2.1.

use kdcp_core::{Timestamp, Uuid};
use kdcp_crypto::{Algorithm, Signer, sign_enveloped};
use serde::{Deserialize, Serialize};

use crate::xml::{XmlWriter, urn};
use crate::{Result, Standard};

pub const CPL_NS_SMPTE: &str = "http://www.smpte-ra.org/schemas/429-7/2006/CPL";
pub const CPL_NS_INTEROP: &str = "http://www.digicine.com/PROTO-ASDCP-CPL-20040511#";
pub const MSP_NS_SMPTE: &str =
    "http://www.smpte-ra.org/schemas/429-10/2008/Main-Stereo-Picture-CPL";
pub const MSP_NS_INTEROP: &str =
    "http://www.digicine.com/schemas/437-Y/2007/Main-Stereo-Picture-CPL";
pub const META_NS: &str = "http://www.smpte-ra.org/schemas/429-16/2014/CPL-Metadata";
/// Namespace and `DataType` of immersive audio in a CPL (ST 429-18 §14).
pub const IMMERSIVE_NS: &str = "http://www.dolby.com/schemas/2012/AD";
pub const IMMERSIVE_DATA_TYPE: &str = "urn:smpte:ul:060e2b34.04010105.0e090604.00000000";
const DSIG_NS: &str = "http://www.w3.org/2000/09/xmldsig#";

/// CPL `ContentKind` values (ST 429-7 + ISDCF additions).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContentKind {
    Feature,
    Trailer,
    Teaser,
    Test,
    Advertisement,
    Short,
    Transitional,
    Rating,
    Policy,
    Psa,
    Episode,
    Promo,
    Clip,
}

impl ContentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ContentKind::Feature => "feature",
            ContentKind::Trailer => "trailer",
            ContentKind::Teaser => "teaser",
            ContentKind::Test => "test",
            ContentKind::Advertisement => "advertisement",
            ContentKind::Short => "short",
            ContentKind::Transitional => "transitional",
            ContentKind::Rating => "rating",
            ContentKind::Policy => "policy",
            ContentKind::Psa => "psa",
            ContentKind::Episode => "episode",
            ContentKind::Promo => "promo",
            ContentKind::Clip => "clip",
        }
    }
}

/// Fields shared by every asset in a reel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReelAsset {
    pub id: Uuid,
    pub annotation: Option<String>,
    pub edit_rate: (u32, u32),
    pub intrinsic_duration: u64,
    pub entry_point: u64,
    pub duration: u64,
    pub key_id: Option<Uuid>,
    /// Base64 SHA-1 of the track file (same as in the PKL).
    pub hash: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PictureAsset {
    pub asset: ReelAsset,
    pub frame_rate: (u32, u32),
    pub screen_aspect: (u32, u32),
    /// ST 429-10 stereoscopic picture (`MainStereoscopicPicture`); `frame_rate` is still the
    /// per-eye rate here and written doubled.
    #[serde(default)]
    pub stereo: bool,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Reel {
    pub id: Uuid,
    pub picture: Option<PictureAsset>,
    pub sound: Option<ReelAsset>,
    pub subtitle: Option<ReelAsset>,
    /// RFC 5646 language of `subtitle` (written as its `Language`; Bv2.1 requires it).
    pub subtitle_language: Option<String>,
    /// `MainMarkers` (FFOC/LFOC etc.). Bv2.1 expects FFOC in the first reel and LFOC in the last.
    pub markers: Option<ReelMarkers>,
    /// Immersive audio (`AuxData` of ST 429-18), played along with `sound`.
    #[serde(default)]
    pub immersive: Option<ReelAsset>,
}

/// CPL reel markers (ST 429-7 `MainMarkers`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReelMarkers {
    pub id: Uuid,
    pub markers: Vec<Marker>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    /// FFOC, LFOC, FFTC, LFTC, FFOI, LFOI, FFEC, LFEC, FFMC, LFMC, FFOB, LFOB.
    pub label: String,
    /// Frame offset within the reel.
    pub offset: u64,
}

impl Reel {
    /// The reel's track files.
    pub fn assets(&self) -> impl Iterator<Item = &ReelAsset> {
        self.picture
            .iter()
            .map(|p| &p.asset)
            .chain(&self.sound)
            .chain(&self.subtitle)
            .chain(&self.immersive)
    }

    /// Duration of the reel (all assets must agree; the verifier checks this).
    pub fn duration(&self) -> u64 {
        self.picture
            .as_ref()
            .map(|p| p.asset.duration)
            .or(self.sound.as_ref().map(|s| s.duration))
            .unwrap_or(0)
    }
}

/// Scope of the extension metadata that announces sign language video (ISDCF Document 13).
pub(crate) const SIGN_LANGUAGE_SCOPE: &str = "http://isdcf.com/2017/10/SignLanguageVideo";

/// ST 429-16 / RDD 52 (Bv2.1) composition metadata, written in the first reel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompositionMetadata {
    pub id: Uuid,
    pub full_title: String,
    pub title_language: String,
    pub release_territory: String,
    pub version_number: u32,
    pub chain: Option<String>,
    pub distributor: Option<String>,
    pub facility: Option<String>,
    /// e.g. `51/L,R,C,LFE,Ls,Rs`
    pub main_sound_configuration: String,
    pub main_sound_sample_rate: u32,
    pub stored_area: (u32, u32),
    pub active_area: (u32, u32),
    pub subtitle_languages: Vec<String>,
    /// RFC 5646 tag of the sign language video in sound channel 15 (ISDCF Document 13).
    #[serde(default)]
    pub sign_language: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rating {
    pub agency: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cpl {
    pub id: Uuid,
    pub annotation: Option<String>,
    pub issue_date: Timestamp,
    pub issuer: String,
    pub creator: String,
    pub content_title: String,
    pub content_kind: ContentKind,
    pub content_version_id: String,
    pub content_version_label: String,
    pub ratings: Vec<Rating>,
    pub reels: Vec<Reel>,
    pub metadata: Option<CompositionMetadata>,
}

impl Cpl {
    pub fn duration(&self) -> u64 {
        self.reels.iter().map(Reel::duration).sum()
    }

    /// Serialises the CPL; signs it when `signer` is given.
    pub fn to_xml(&self, standard: Standard, signer: Option<&Signer>) -> Result<String> {
        let interop = standard == Standard::Interop;
        let mut w = XmlWriter::new();
        let ns = if interop {
            CPL_NS_INTEROP
        } else {
            CPL_NS_SMPTE
        };
        w.open(
            "CompositionPlaylist",
            &[("xmlns", ns), ("xmlns:dsig", DSIG_NS)],
        );
        w.leaf("Id", &urn(self.id))
            .opt_leaf("AnnotationText", self.annotation.as_deref())
            .leaf("IssueDate", &self.issue_date.to_string())
            .leaf("Issuer", &self.issuer)
            .leaf("Creator", &self.creator)
            .leaf("ContentTitleText", &self.content_title)
            .leaf("ContentKind", self.content_kind.as_str());
        w.open("ContentVersion", &[])
            .leaf("Id", &self.content_version_id)
            .leaf("LabelText", &self.content_version_label)
            .close("ContentVersion");
        if self.ratings.is_empty() {
            w.empty("RatingList");
        } else {
            w.open("RatingList", &[]);
            for r in &self.ratings {
                w.open("Rating", &[])
                    .leaf("Agency", &r.agency)
                    .leaf("Label", &r.label)
                    .close("Rating");
            }
            w.close("RatingList");
        }
        w.open("ReelList", &[]);
        for (i, reel) in self.reels.iter().enumerate() {
            w.open("Reel", &[])
                .leaf("Id", &urn(reel.id))
                .open("AssetList", &[]);
            // Schema order: MainMarkers, MainPicture, MainSound, MainSubtitle. Bv2.1 forbids
            // EntryPoint and Duration on markers.
            if let Some(m) = &reel.markers {
                let rate_text = rate(reel.picture.as_ref().map_or((24, 1), |p| p.asset.edit_rate));
                let duration = reel.duration().to_string();
                w.open("MainMarkers", &[])
                    .leaf("Id", &urn(m.id))
                    .leaf("EditRate", &rate_text)
                    .leaf("IntrinsicDuration", &duration)
                    .open("MarkerList", &[]);
                for mk in &m.markers {
                    w.open("Marker", &[])
                        .leaf("Label", &mk.label)
                        .leaf("Offset", &mk.offset.to_string())
                        .close("Marker");
                }
                w.close("MarkerList").close("MainMarkers");
            }
            let stereo = reel.picture.as_ref().is_some_and(|p| p.stereo);
            // The 3D schema lists the sound before the stereoscopic picture.
            if stereo {
                write_sound(&mut w, reel);
            }
            if let Some(p) = &reel.picture {
                match (p.stereo, interop) {
                    (false, _) => w.open("MainPicture", &[]),
                    (true, false) => w.open(
                        "msp-cpl:MainStereoscopicPicture",
                        &[("xmlns:msp-cpl", MSP_NS_SMPTE)],
                    ),
                    (true, true) => w.open("MainStereoscopicPicture", &[("xmlns", MSP_NS_INTEROP)]),
                };
                asset_fields(&mut w, &p.asset);
                let frame_rate = if p.stereo {
                    (p.frame_rate.0 * 2, p.frame_rate.1)
                } else {
                    p.frame_rate
                };
                w.leaf("FrameRate", &rate(frame_rate))
                    .leaf(
                        "ScreenAspectRatio",
                        &if interop {
                            // Interop writes a decimal ratio ("1.85"), SMPTE a rational.
                            format!("{:.2}", p.screen_aspect.0 as f64 / p.screen_aspect.1 as f64)
                        } else {
                            rate(p.screen_aspect)
                        },
                    )
                    .close(if p.stereo && !interop {
                        "msp-cpl:MainStereoscopicPicture"
                    } else if p.stereo {
                        "MainStereoscopicPicture"
                    } else {
                        "MainPicture"
                    });
            }
            if !stereo {
                write_sound(&mut w, reel);
            }
            if let Some(s) = &reel.subtitle {
                w.open("MainSubtitle", &[]);
                asset_fields(&mut w, s);
                if let Some(l) = &reel.subtitle_language {
                    w.leaf("Language", l);
                }
                w.close("MainSubtitle");
            }
            if let Some(a) = &reel.immersive {
                w.open("ia:AuxData", &[("xmlns:ia", IMMERSIVE_NS)]);
                asset_fields(&mut w, a);
                w.leaf("ia:DataType", IMMERSIVE_DATA_TYPE)
                    .close("ia:AuxData");
            }

            if let (0, Some(m), false) = (i, &self.metadata, interop) {
                self.write_metadata(&mut w, m, reel);
            }
            w.close("AssetList").close("Reel");
        }
        w.close("ReelList");
        if let Some(s) = signer {
            write_signer(&mut w, s);
        }
        w.close("CompositionPlaylist");
        let xml = w.finish();
        match signer {
            Some(s) => Ok(sign_enveloped(&xml, s, signature_algorithm(standard))?),
            None => Ok(xml),
        }
    }

    fn write_metadata(&self, w: &mut XmlWriter, m: &CompositionMetadata, reel: &Reel) {
        let edit_rate = reel
            .picture
            .as_ref()
            .map(|p| p.asset.edit_rate)
            .unwrap_or((24, 1));
        w.open("meta:CompositionMetadataAsset", &[("xmlns:meta", META_NS)])
            .leaf("Id", &urn(m.id))
            .leaf("EditRate", &rate(edit_rate))
            .leaf("IntrinsicDuration", &reel.duration().to_string())
            .leaf_attrs(
                "meta:FullContentTitleText",
                &[("language", &m.title_language)],
                &m.full_title,
            )
            .leaf("meta:ReleaseTerritory", &m.release_territory)
            .leaf_attrs(
                "meta:VersionNumber",
                &[("status", "final")],
                &m.version_number.to_string(),
            )
            .opt_leaf("meta:Chain", m.chain.as_deref())
            .opt_leaf("meta:Distributor", m.distributor.as_deref())
            .opt_leaf("meta:Facility", m.facility.as_deref())
            .leaf("meta:MainSoundConfiguration", &m.main_sound_configuration)
            .leaf(
                "meta:MainSoundSampleRate",
                &format!("{} 1", m.main_sound_sample_rate),
            );
        w.open("meta:MainPictureStoredArea", &[])
            .leaf("meta:Width", &m.stored_area.0.to_string())
            .leaf("meta:Height", &m.stored_area.1.to_string())
            .close("meta:MainPictureStoredArea");
        w.open("meta:MainPictureActiveArea", &[])
            .leaf("meta:Width", &m.active_area.0.to_string())
            .leaf("meta:Height", &m.active_area.1.to_string())
            .close("meta:MainPictureActiveArea");
        if !m.subtitle_languages.is_empty() {
            w.leaf(
                "meta:MainSubtitleLanguageList",
                &m.subtitle_languages.join(" "),
            );
        }
        w.open("meta:ExtensionMetadataList", &[])
            .open(
                "meta:ExtensionMetadata",
                &[("scope", "http://isdcf.com/ns/cplmd/app")],
            )
            .leaf("meta:Name", "Application")
            .open("meta:PropertyList", &[])
            .open("meta:Property", &[])
            .leaf("meta:Name", "DCP Constraints Profile")
            .leaf("meta:Value", "SMPTE-RDD-52:2020-Bv2.1")
            .close("meta:Property")
            .close("meta:PropertyList")
            .close("meta:ExtensionMetadata");
        if let Some(language) = &m.sign_language {
            w.open("meta:ExtensionMetadata", &[("scope", SIGN_LANGUAGE_SCOPE)])
                .leaf("meta:Name", "Sign Language Video")
                .open("meta:PropertyList", &[])
                .open("meta:Property", &[])
                .leaf("meta:Name", "Language Tag")
                .leaf("meta:Value", language)
                .close("meta:Property")
                .close("meta:PropertyList")
                .close("meta:ExtensionMetadata");
        }
        w.close("meta:ExtensionMetadataList")
            .close("meta:CompositionMetadataAsset");
    }
}

fn write_sound(w: &mut XmlWriter, reel: &Reel) {
    if let Some(s) = &reel.sound {
        w.open("MainSound", &[]);
        asset_fields(w, s);
        w.close("MainSound");
    }
}

fn asset_fields(w: &mut XmlWriter, a: &ReelAsset) {
    w.leaf("Id", &urn(a.id))
        .opt_leaf("AnnotationText", a.annotation.as_deref())
        .leaf("EditRate", &rate(a.edit_rate))
        .leaf("IntrinsicDuration", &a.intrinsic_duration.to_string())
        .leaf("EntryPoint", &a.entry_point.to_string())
        .leaf("Duration", &a.duration.to_string());
    if let Some(k) = a.key_id {
        w.leaf("KeyId", &urn(k));
    }
    w.opt_leaf("Hash", a.hash.as_deref());
}

/// The `<Signer>` element naming the signing certificate (ST 429-7, ST 429-8).
pub(crate) fn write_signer(w: &mut XmlWriter, signer: &Signer) {
    let leaf = signer.chain.leaf();
    w.open("Signer", &[])
        .open("dsig:X509Data", &[])
        .open("dsig:X509IssuerSerial", &[])
        .leaf("dsig:X509IssuerName", &leaf.issuer())
        .leaf("dsig:X509SerialNumber", &leaf.serial_decimal())
        .close("dsig:X509IssuerSerial")
        .leaf("dsig:X509SubjectName", &leaf.subject())
        .close("dsig:X509Data")
        .close("Signer");
}

/// SMPTE signs with RSA-SHA256, Interop with RSA-SHA1.
pub(crate) fn signature_algorithm(standard: Standard) -> Algorithm {
    match standard {
        Standard::Smpte => Algorithm::Sha256,
        Standard::Interop => Algorithm::Sha1,
    }
}

pub(crate) fn rate((n, d): (u32, u32)) -> String {
    format!("{n} {d}")
}

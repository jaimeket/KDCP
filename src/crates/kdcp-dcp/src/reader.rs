//! Reads a DCP folder: ASSETMAP → PKLs → CPLs → reels. Matches elements by local name, so
//! both SMPTE and Interop packages can be opened (the Player needs to read DCPs we receive).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use kdcp_core::{Timestamp, Uuid};
use roxmltree::{Document, Node};

use crate::cpl::{
    CompositionMetadata, ContentKind, Cpl, IMMERSIVE_DATA_TYPE, Marker, PictureAsset, Rating, Reel,
    ReelAsset, ReelMarkers,
};
use crate::pkl::{PackageAsset, Pkl};
use crate::{Error, Result, Standard};

#[derive(Clone, Debug)]
pub struct CplFile {
    pub path: PathBuf,
    pub xml: String,
    pub cpl: Cpl,
    pub signed: bool,
}

#[derive(Clone, Debug)]
pub struct PklFile {
    pub path: PathBuf,
    pub xml: String,
    pub pkl: Pkl,
    pub signed: bool,
}

#[derive(Clone, Debug)]
pub struct Dcp {
    pub dir: PathBuf,
    pub standard: Standard,
    /// Every asset in the ASSETMAP: id → absolute path.
    pub assets: HashMap<Uuid, PathBuf>,
    pub pkls: Vec<PklFile>,
    pub cpls: Vec<CplFile>,
}

impl Dcp {
    pub fn open(dir: &Path) -> Result<Self> {
        let (map_path, standard) = ["ASSETMAP.xml", "ASSETMAP"]
            .iter()
            .map(|n| dir.join(n))
            .find(|p| p.is_file())
            .map(|p| {
                let std = if p.extension().is_some() {
                    Standard::Smpte
                } else {
                    Standard::Interop
                };
                (p, std)
            })
            .ok_or_else(|| Error::Invalid(format!("{} has no ASSETMAP", dir.display())))?;
        let map_xml = read(&map_path)?;
        let doc = parse(&map_path, &map_xml)?;

        let mut assets = HashMap::new();
        let mut pkl_ids = Vec::new();
        for asset in children(doc.root_element(), "AssetList").flat_map(|l| children(l, "Asset")) {
            let id = uuid(text(asset, "Id"))?;
            let path = asset
                .descendants()
                .find(|n| n.tag_name().name() == "Path")
                .and_then(|n| n.text())
                .ok_or_else(|| Error::Invalid(format!("asset {id} has no path in the ASSETMAP")))?;
            assets.insert(id, dir.join(path.trim().trim_start_matches("file://")));
            if text(asset, "PackingList").is_some_and(|t| t.trim() == "true") {
                pkl_ids.push(id);
            }
        }

        let mut pkls = Vec::new();
        let mut cpls = Vec::new();
        for id in pkl_ids {
            let path = assets[&id].clone();
            let xml = read(&path)?;
            let pkl = parse_pkl(&path, &xml)?;
            for a in &pkl.assets {
                let is_xml = a.mime.contains("xml");
                if let (true, Some(p)) = (is_xml, assets.get(&a.id))
                    && let Ok(cxml) = read(p)
                    && cxml.contains("CompositionPlaylist")
                {
                    let cpl = parse_cpl(p, &cxml)?;
                    let signed = cxml.contains("SignatureValue");
                    cpls.push(CplFile {
                        path: p.clone(),
                        xml: cxml,
                        cpl,
                        signed,
                    });
                }
            }
            let signed = xml.contains("SignatureValue");
            pkls.push(PklFile {
                path,
                xml,
                pkl,
                signed,
            });
        }
        Ok(Dcp {
            dir: dir.to_path_buf(),
            standard,
            assets,
            pkls,
            cpls,
        })
    }
}

pub fn parse_pkl(path: &Path, xml: &str) -> Result<Pkl> {
    let doc = parse(path, xml)?;
    let root = doc.root_element();
    let assets = children(root, "AssetList")
        .flat_map(|l| children(l, "Asset"))
        .map(|a| {
            Ok(PackageAsset {
                id: uuid(text(a, "Id"))?,
                annotation: text(a, "AnnotationText").map(str::to_string),
                hash: text(a, "Hash").unwrap_or_default().trim().to_string(),
                size: text(a, "Size")
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(0),
                mime: text(a, "Type").unwrap_or_default().trim().to_string(),
                path: text(a, "OriginalFileName").unwrap_or_default().to_string(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Pkl {
        id: uuid(text(root, "Id"))?,
        annotation: text(root, "AnnotationText").map(str::to_string),
        issue_date: date(text(root, "IssueDate")),
        issuer: text(root, "Issuer").unwrap_or_default().to_string(),
        creator: text(root, "Creator").unwrap_or_default().to_string(),
        assets,
    })
}

pub fn parse_cpl(path: &Path, xml: &str) -> Result<Cpl> {
    let doc = parse(path, xml)?;
    let root = doc.root_element();
    let reels = children(root, "ReelList")
        .flat_map(|l| children(l, "Reel"))
        .map(|r| {
            let list = child(r, "AssetList");
            let asset = |name: &str| {
                list.and_then(|l| child(l, name))
                    .map(reel_asset)
                    .transpose()
            };
            let picture = list
                .and_then(|l| {
                    child(l, "MainPicture").or_else(|| child(l, "MainStereoscopicPicture"))
                })
                .map(|p| -> Result<PictureAsset> {
                    let stereo = p.tag_name().name() == "MainStereoscopicPicture";
                    let mut frame_rate = pair(text(p, "FrameRate")).unwrap_or((24, 1));
                    if stereo {
                        // Stated per eye frame (twice the edit rate).
                        frame_rate.0 /= 2;
                    }
                    Ok(PictureAsset {
                        asset: reel_asset(p)?,
                        frame_rate,
                        screen_aspect: aspect(text(p, "ScreenAspectRatio")),
                        stereo,
                    })
                })
                .transpose()?;
            let markers = list
                .and_then(|l| child(l, "MainMarkers"))
                .map(|m| -> Result<ReelMarkers> {
                    let markers = children(m, "MarkerList")
                        .flat_map(|ml| children(ml, "Marker"))
                        .map(|mk| Marker {
                            label: text(mk, "Label").unwrap_or_default().trim().to_string(),
                            offset: text(mk, "Offset")
                                .and_then(|o| o.trim().parse().ok())
                                .unwrap_or(0),
                        })
                        .collect();
                    Ok(ReelMarkers {
                        id: uuid(text(m, "Id"))?,
                        markers,
                    })
                })
                .transpose()?;
            Ok(Reel {
                id: uuid(text(r, "Id"))?,
                picture,
                sound: asset("MainSound")?,
                subtitle: asset("MainSubtitle")?,
                subtitle_language: list
                    .and_then(|l| child(l, "MainSubtitle"))
                    .and_then(|s| text(s, "Language"))
                    .map(|l| l.trim().to_string()),
                markers,
                immersive: list
                    .and_then(|l| children(l, "AuxData").find(|a| is_immersive(*a)))
                    .map(reel_asset)
                    .transpose()?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let version = child(root, "ContentVersion");
    Ok(Cpl {
        id: uuid(text(root, "Id"))?,
        annotation: text(root, "AnnotationText").map(str::to_string),
        issue_date: date(text(root, "IssueDate")),
        issuer: text(root, "Issuer").unwrap_or_default().to_string(),
        creator: text(root, "Creator").unwrap_or_default().to_string(),
        content_title: text(root, "ContentTitleText")
            .unwrap_or_default()
            .to_string(),
        content_kind: content_kind(text(root, "ContentKind").unwrap_or_default()),
        content_version_id: version
            .and_then(|v| text(v, "Id"))
            .unwrap_or_default()
            .to_string(),
        content_version_label: version
            .and_then(|v| text(v, "LabelText"))
            .unwrap_or_default()
            .to_string(),
        ratings: children(root, "RatingList")
            .flat_map(|l| children(l, "Rating"))
            .map(|r| Rating {
                agency: text(r, "Agency").unwrap_or_default().to_string(),
                label: text(r, "Label").unwrap_or_default().to_string(),
            })
            .collect(),
        metadata: children(root, "ReelList")
            .flat_map(|l| children(l, "Reel"))
            .filter_map(|r| child(r, "AssetList"))
            .find_map(|l| child(l, "CompositionMetadataAsset"))
            .and_then(composition_metadata),
        reels,
    })
}

fn is_immersive(aux: Node) -> bool {
    text(aux, "DataType").is_some_and(|t| t.trim().eq_ignore_ascii_case(IMMERSIVE_DATA_TYPE))
}

/// Tracks of the CPL that [`Cpl`] has no place for, so a new CPL made from it would lose them.
pub fn tracks_not_kept(path: &Path, xml: &str) -> Result<Vec<&'static str>> {
    let doc = parse(path, xml)?;
    let mut out = Vec::new();
    for n in doc.descendants().filter(Node::is_element) {
        let what = match n.tag_name().name() {
            "MainClosedCaption" | "MainCaption" => "closed captions",
            "AuxData" if !is_immersive(n) => "auxiliary data that isn't immersive audio (IAB)",
            _ => continue,
        };
        if !out.contains(&what) {
            out.push(what);
        }
    }
    Ok(out)
}

/// ST 429-16 composition metadata (SMPTE only), as far as KDCP writes it.
fn composition_metadata(n: Node) -> Option<CompositionMetadata> {
    let area = |name: &str| {
        let a = child(n, name)?;
        Some((
            text(a, "Width")?.trim().parse().ok()?,
            text(a, "Height")?.trim().parse().ok()?,
        ))
    };
    let title = child(n, "FullContentTitleText")?;
    Some(CompositionMetadata {
        id: uuid(text(n, "Id")).ok()?,
        full_title: title.text().unwrap_or_default().to_string(),
        title_language: title.attribute("language").unwrap_or("en").to_string(),
        release_territory: text(n, "ReleaseTerritory")?.trim().to_string(),
        version_number: text(n, "VersionNumber")
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(1),
        chain: text(n, "Chain").map(|t| t.trim().to_string()),
        distributor: text(n, "Distributor").map(|t| t.trim().to_string()),
        facility: text(n, "Facility").map(|t| t.trim().to_string()),
        main_sound_configuration: text(n, "MainSoundConfiguration")?.trim().to_string(),
        main_sound_sample_rate: pair(text(n, "MainSoundSampleRate")).map_or(48_000, |p| p.0),
        stored_area: area("MainPictureStoredArea")?,
        active_area: area("MainPictureActiveArea")?,
        subtitle_languages: text(n, "MainSubtitleLanguageList")
            .map(|t| t.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default(),
        sign_language: children(n, "ExtensionMetadataList")
            .flat_map(|l| children(l, "ExtensionMetadata"))
            .filter(|e| e.attribute("scope") == Some(crate::cpl::SIGN_LANGUAGE_SCOPE))
            .filter_map(|e| child(e, "PropertyList"))
            .flat_map(|l| children(l, "Property"))
            .find(|p| text(*p, "Name").map(str::trim) == Some("Language Tag"))
            .and_then(|p| text(p, "Value"))
            .map(|t| t.trim().to_string()),
    })
}

/// SMPTE writes the aspect ratio as a rational (`1998 1080`), Interop as a decimal (`1.85`).
fn aspect(t: Option<&str>) -> (u32, u32) {
    match t.map(str::trim) {
        Some(s) if s.contains('.') => s
            .parse::<f64>()
            .map_or((0, 1), |v| ((v * 1000.0).round() as u32, 1000)),
        other => pair(other).unwrap_or((0, 1)),
    }
}

fn reel_asset(n: Node) -> Result<ReelAsset> {
    let num = |name: &str| text(n, name).and_then(|t| t.trim().parse::<u64>().ok());
    let intrinsic = num("IntrinsicDuration").unwrap_or(0);
    let entry = num("EntryPoint").unwrap_or(0);
    Ok(ReelAsset {
        id: uuid(text(n, "Id"))?,
        annotation: text(n, "AnnotationText").map(str::to_string),
        edit_rate: pair(text(n, "EditRate")).unwrap_or((24, 1)),
        intrinsic_duration: intrinsic,
        entry_point: entry,
        duration: num("Duration").unwrap_or(intrinsic.saturating_sub(entry)),
        key_id: text(n, "KeyId").map(|t| uuid(Some(t))).transpose()?,
        hash: text(n, "Hash").map(|t| t.trim().to_string()),
    })
}

fn content_kind(s: &str) -> ContentKind {
    match s.trim() {
        "trailer" => ContentKind::Trailer,
        "teaser" => ContentKind::Teaser,
        "test" => ContentKind::Test,
        "advertisement" => ContentKind::Advertisement,
        "short" => ContentKind::Short,
        "transitional" => ContentKind::Transitional,
        "rating" => ContentKind::Rating,
        "policy" => ContentKind::Policy,
        "psa" => ContentKind::Psa,
        "episode" => ContentKind::Episode,
        "promo" => ContentKind::Promo,
        "clip" => ContentKind::Clip,
        _ => ContentKind::Feature,
    }
}

fn read(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|e| Error::Io(path.to_path_buf(), e))
}

fn parse<'a>(path: &Path, xml: &'a str) -> Result<Document<'a>> {
    Document::parse(xml).map_err(|e| Error::Xml(path.to_path_buf(), e.to_string()))
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
}

fn children<'a, 'i>(n: Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> + 'a {
    n.children()
        .filter(move |c| c.is_element() && c.tag_name().name() == name)
}

fn text<'a>(n: Node<'a, '_>, name: &str) -> Option<&'a str> {
    child(n, name).and_then(|c| c.text())
}

fn uuid(t: Option<&str>) -> Result<Uuid> {
    let t = t.ok_or_else(|| Error::Invalid("missing Id".into()))?.trim();
    Uuid::parse_str(t.trim_start_matches("urn:uuid:"))
        .map_err(|e| Error::Invalid(format!("bad id {t:?}: {e}")))
}

fn pair(t: Option<&str>) -> Option<(u32, u32)> {
    let mut it = t?.split_whitespace().map(|v| v.parse::<u32>().ok());
    Some((it.next()??, it.next()??))
}

fn date(t: Option<&str>) -> Timestamp {
    t.and_then(Timestamp::parse_iso8601)
        .unwrap_or(Timestamp::from_unix(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpl::{ContentKind, PictureAsset, ReelAsset};

    fn sample_cpl() -> Cpl {
        let asset = |n: u128, key| ReelAsset {
            id: Uuid::from_u128(n),
            annotation: Some(format!("asset {n}")),
            edit_rate: (24, 1),
            intrinsic_duration: 240,
            entry_point: 24,
            duration: 200,
            key_id: key,
            hash: Some("qZk+NkcGgWq6PiVxeFDCbJzQ2J0=".into()),
        };
        Cpl {
            id: Uuid::from_u128(1),
            annotation: Some("A & B".into()),
            issue_date: Timestamp::from_utc(2026, 10, 8, 12, 0, 0),
            issuer: "KDCP".into(),
            creator: "KDCP".into(),
            content_title: "TITLE_FTR-1_F".into(),
            content_kind: ContentKind::Trailer,
            content_version_id: "urn:uuid:00000000-0000-4000-8000-000000000009".into(),
            content_version_label: "v1".into(),
            ratings: vec![Rating {
                agency: "http://www.mpaa.org/2003-ratings".into(),
                label: "PG".into(),
            }],
            reels: vec![Reel {
                id: Uuid::from_u128(2),
                picture: Some(PictureAsset {
                    asset: asset(3, Some(Uuid::from_u128(5))),
                    frame_rate: (24, 1),
                    screen_aspect: (1998, 1080),
                    stereo: false,
                }),
                sound: Some(asset(4, None)),
                immersive: Some(asset(8, Some(Uuid::from_u128(9)))),
                subtitle: None,
                subtitle_language: None,
                markers: Some(ReelMarkers {
                    id: Uuid::from_u128(6),
                    markers: vec![
                        Marker {
                            label: "FFOC".into(),
                            offset: 1,
                        },
                        Marker {
                            label: "LFOC".into(),
                            offset: 199,
                        },
                    ],
                }),
            }],
            metadata: None,
        }
    }

    #[test]
    fn cpl_round_trips_through_xml() {
        let cpl = sample_cpl();
        let xml = cpl.to_xml(Standard::Smpte, None).unwrap();
        let path = Path::new("cpl.xml");
        assert_eq!(parse_cpl(path, &xml).unwrap(), cpl);
        assert!(tracks_not_kept(path, &xml).unwrap().is_empty());
        // Another kind of aux data is not taken for immersive audio.
        let other = xml.replace("0e090604", "0e090607");
        assert_eq!(parse_cpl(path, &other).unwrap().reels[0].immersive, None);
        assert_eq!(tracks_not_kept(path, &other).unwrap().len(), 1);
    }

    #[test]
    fn pkl_round_trips_through_xml() {
        let pkl = Pkl {
            id: Uuid::from_u128(7),
            annotation: Some("pkg".into()),
            issue_date: Timestamp::from_utc(2026, 10, 8, 12, 0, 0),
            issuer: "KDCP".into(),
            creator: "KDCP".into(),
            assets: vec![PackageAsset {
                id: Uuid::from_u128(3),
                annotation: Some("j2c.mxf".into()),
                hash: "qZk+NkcGgWq6PiVxeFDCbJzQ2J0=".into(),
                size: 12345,
                mime: "application/mxf".into(),
                path: "j2c.mxf".into(),
            }],
        };
        let xml = pkl.to_xml(Standard::Smpte, None).unwrap();
        assert_eq!(parse_pkl(Path::new("pkl.xml"), &xml).unwrap(), pkl);
    }
}

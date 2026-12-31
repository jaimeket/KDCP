//! Writes an IMF package around finished track files: CPL, output profile list, packing list
//! (ST 2067-2:2016), asset map and volume index (ST 429-9).

use std::path::{Path, PathBuf};

use kdcp_core::{Timestamp, Uuid};
use kdcp_dcp::pkl::{AssetMap, volindex_xml};
use kdcp_dcp::xml::{XmlWriter, urn};
use kdcp_dcp::{Standard, TrackFileEntry, hash_bytes, hash_file};

use crate::cpl::{Cpl, SHA1};
use crate::{Error, Result};

pub(crate) const PKL_NS: &str = "http://www.smpte-ra.org/schemas/2067-2/2016/PKL";
const OPL_NS: &str = "http://www.smpte-ra.org/schemas/2067-100/2014";

pub struct PackageOptions<'a> {
    pub issuer: &'a str,
    pub creator: &'a str,
    pub annotation: &'a str,
    pub issue_date: Timestamp,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WrittenPackage {
    pub cpl: PathBuf,
    pub opl: PathBuf,
    pub pkl: PathBuf,
}

struct Asset {
    id: Uuid,
    path: String,
    hash: String,
    size: u64,
    mime: &'static str,
}

/// Writes the package's XML into `dir`, where `track_files` already are. Resources of the CPL
/// that use one of them get its hash; others (a supplemental package's) keep what they have.
/// `progress` hears how many bytes have been hashed.
pub fn write_package(
    dir: &Path,
    cpl: &mut Cpl,
    track_files: &[TrackFileEntry],
    options: &PackageOptions,
    mut progress: impl FnMut(u64),
) -> Result<WrittenPackage> {
    let mut assets = Vec::new();
    let mut hashed = 0;
    for f in track_files {
        let path = dir.join(&f.file_name);
        let io = |e| Error::Io(path.clone(), e);
        let size = std::fs::metadata(&path).map_err(io)?.len();
        let hash = hash_file(&path, |n| progress(hashed + n)).map_err(io)?;
        hashed += size;
        for r in cpl
            .segments
            .iter_mut()
            .flat_map(|s| &mut s.sequences)
            .flat_map(|q| &mut q.resources)
            .filter(|r| r.track_file_id == f.id)
        {
            r.hash = Some(hash.clone());
        }
        assets.push(Asset {
            id: f.id,
            path: f.file_name.clone(),
            hash,
            size,
            mime: "application/mxf",
        });
    }

    let mut xml = |id: Uuid, name: String, text: &str| -> Result<PathBuf> {
        let path = dir.join(&name);
        std::fs::write(&path, text).map_err(|e| Error::Io(path.clone(), e))?;
        assets.push(Asset {
            id,
            path: name,
            hash: hash_bytes(text.as_bytes()),
            size: text.len() as u64,
            mime: "text/xml",
        });
        Ok(path)
    };
    let cpl_path = xml(cpl.id, format!("CPL_{}.xml", cpl.id), &cpl.to_xml())?;
    let opl_id = Uuid::new_v4();
    let opl_path = xml(
        opl_id,
        format!("OPL_{opl_id}.xml"),
        &opl_xml(opl_id, cpl.id, options),
    )?;

    let pkl_id = Uuid::new_v4();
    let pkl = pkl_xml(pkl_id, &assets, options);
    let pkl_name = format!("PKL_{pkl_id}.xml");
    let write = |name: &str, text: &str| {
        let path = dir.join(name);
        std::fs::write(&path, text).map_err(|e| Error::Io(path.clone(), e))?;
        Ok::<_, Error>(path)
    };
    let pkl_path = write(&pkl_name, &pkl)?;
    let map = AssetMap {
        id: Uuid::new_v4(),
        annotation: Some(options.annotation),
        issue_date: options.issue_date,
        issuer: options.issuer,
        creator: options.creator,
        assets: std::iter::once((pkl_id, pkl_name.clone(), pkl.len() as u64, true))
            .chain(assets.iter().map(|a| (a.id, a.path.clone(), a.size, false)))
            .collect(),
    };
    write("ASSETMAP.xml", &map.to_xml(Standard::Smpte))?;
    write("VOLINDEX.xml", &volindex_xml(Standard::Smpte))?;
    Ok(WrittenPackage {
        cpl: cpl_path,
        opl: opl_path,
        pkl: pkl_path,
    })
}

fn pkl_xml(id: Uuid, assets: &[Asset], o: &PackageOptions) -> String {
    let mut w = XmlWriter::new();
    w.open("PackingList", &[("xmlns", PKL_NS)])
        .leaf("Id", &urn(id))
        .leaf("AnnotationText", o.annotation)
        .leaf("IssueDate", &o.issue_date.to_string())
        .leaf("Issuer", o.issuer)
        .leaf("Creator", o.creator)
        .open("AssetList", &[]);
    for a in assets {
        w.open("Asset", &[])
            .leaf("Id", &urn(a.id))
            .leaf("AnnotationText", &a.path)
            .leaf("Hash", &a.hash)
            .leaf("Size", &a.size.to_string())
            .leaf("Type", a.mime)
            .leaf("OriginalFileName", &a.path)
            .leaf_attrs("HashAlgorithm", &[("Algorithm", SHA1)], "")
            .close("Asset");
    }
    w.close("AssetList").close("PackingList");
    w.finish()
}

/// The simplest output profile: play the composition as it is.
fn opl_xml(id: Uuid, cpl: Uuid, o: &PackageOptions) -> String {
    let mut w = XmlWriter::new();
    w.open(
        "OutputProfileList",
        &[
            ("xmlns", OPL_NS),
            ("xmlns:xsi", "http://www.w3.org/2001/XMLSchema-instance"),
        ],
    )
    .leaf("Id", &urn(id))
    .leaf("Annotation", o.annotation)
    .leaf("IssueDate", &o.issue_date.to_string())
    .leaf("Issuer", o.issuer)
    .leaf("Creator", o.creator)
    .leaf("CompositionPlaylistId", &urn(cpl))
    .empty("AliasList")
    .open("MacroList", &[])
    .open("Macro", &[("xsi:type", "PresetMacroType")])
    .leaf("Name", "playback")
    .leaf(
        "Preset",
        "http://www.smpte-ra.org/schemas/2067-100/2014#preset-macros-playback",
    )
    .close("Macro")
    .close("MacroList")
    .close("OutputProfileList");
    w.finish()
}

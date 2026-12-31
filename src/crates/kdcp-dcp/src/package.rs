//! Assembles a DCP folder around finished track files: hashes them, writes the (signed) CPL
//! and PKL, the ASSETMAP and the VOLINDEX.

use std::path::{Path, PathBuf};

use kdcp_core::{IdGen, Timestamp, Uuid};
use kdcp_crypto::Signer;

use crate::cpl::Cpl;
use crate::hash::{hash_bytes, hash_file};
use crate::pkl::{AssetMap, PackageAsset, Pkl, volindex_xml};
use crate::{Error, Result, Standard};

/// A track file already written inside the DCP folder.
#[derive(Clone, Debug)]
pub struct TrackFileEntry {
    pub id: Uuid,
    /// File name relative to the DCP folder.
    pub file_name: String,
}

pub struct PackageOptions<'a> {
    pub standard: Standard,
    pub signer: Option<&'a Signer>,
    pub issuer: String,
    pub creator: String,
    pub annotation: String,
    pub issue_date: Timestamp,
    pub ids: &'a dyn IdGen,
    /// Write `AnnotationText` in the CPL, PKL and ASSETMAP. Off drops it everywhere (a
    /// compatibility switch for Interop servers that reject it).
    pub annotation_text: bool,
}

/// What was written, for logs and the Player.
#[derive(Clone, Debug)]
pub struct PackageResult {
    pub cpl_path: PathBuf,
    pub pkl_path: PathBuf,
    pub assetmap_path: PathBuf,
}

/// Writes CPL, PKL, ASSETMAP and VOLINDEX into `dir`. Fills in each reel asset's `hash`.
/// `progress(bytes_hashed)` reports hashing progress (it dominates for big DCPs).
pub fn write_package(
    dir: &Path,
    cpl: &mut Cpl,
    track_files: &[TrackFileEntry],
    options: &PackageOptions,
    mut progress: impl FnMut(u64),
) -> Result<PackageResult> {
    // 1. Hash every track file and put the hashes in the CPL.
    let mut assets = Vec::new();
    let mut hashed = 0u64;
    for tf in track_files {
        let path = dir.join(&tf.file_name);
        let size = std::fs::metadata(&path)
            .map_err(|e| Error::Io(path.clone(), e))?
            .len();
        let hash =
            hash_file(&path, |n| progress(hashed + n)).map_err(|e| Error::Io(path.clone(), e))?;
        hashed += size;
        for reel in &mut cpl.reels {
            let slots = [
                reel.picture.as_mut().map(|p| &mut p.asset),
                reel.sound.as_mut(),
                reel.subtitle.as_mut(),
                reel.immersive.as_mut(),
            ];
            for asset in slots.into_iter().flatten() {
                if asset.id == tf.id {
                    asset.hash = Some(hash.clone());
                }
            }
        }
        let interop = options.standard == Standard::Interop;
        let ext = Path::new(&tf.file_name)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        let mime = if !interop {
            "application/mxf".to_string()
        } else if ext.as_deref() == Some("xml") {
            "text/xml;asdcpKind=Subtitle".to_string()
        } else if matches!(ext.as_deref(), Some("ttf" | "otf")) {
            "application/ttf".to_string()
        } else if ext.as_deref() == Some("png") {
            "image/png".to_string()
        } else {
            // asdcplib-style kind, as Interop readers expect.
            let kind = cpl.reels.iter().find_map(|r| {
                if r.picture.as_ref().is_some_and(|p| p.asset.id == tf.id) {
                    Some("Picture")
                } else if r.sound.as_ref().is_some_and(|s| s.id == tf.id) {
                    Some("Sound")
                } else {
                    None
                }
            });
            match kind {
                Some(kind) => format!("application/x-smpte-mxf;asdcpKind={kind}"),
                None => "application/x-smpte-mxf".to_string(),
            }
        };
        assets.push(PackageAsset {
            id: tf.id,
            annotation: options.annotation_text.then(|| tf.file_name.clone()),
            hash,
            size,
            mime,
            path: tf.file_name.clone(),
        });
    }

    // 2. CPL.
    if !options.annotation_text {
        cpl.annotation = None;
    }
    let cpl_name = format!("cpl_{}.xml", cpl.id);
    let cpl_xml = cpl.to_xml(options.standard, options.signer)?;
    write(dir, &cpl_name, &cpl_xml)?;
    assets.push(PackageAsset {
        id: cpl.id,
        annotation: options.annotation_text.then(|| cpl.content_title.clone()),
        hash: hash_bytes(cpl_xml.as_bytes()),
        size: cpl_xml.len() as u64,
        mime: if options.standard == Standard::Interop {
            "text/xml;asdcpKind=CPL".into()
        } else {
            "text/xml".into()
        },
        path: cpl_name.clone(),
    });

    // 3. PKL.
    let pkl = Pkl {
        id: options.ids.new_uuid(),
        annotation: options.annotation_text.then(|| options.annotation.clone()),
        issue_date: options.issue_date,
        issuer: options.issuer.clone(),
        creator: options.creator.clone(),
        assets,
    };
    let pkl_name = format!("pkl_{}.xml", pkl.id);
    let pkl_xml = pkl.to_xml(options.standard, options.signer)?;
    write(dir, &pkl_name, &pkl_xml)?;

    // 4. ASSETMAP and VOLINDEX.
    let mut map_assets = vec![(pkl.id, pkl_name.clone(), pkl_xml.len() as u64, true)];
    map_assets.extend(
        pkl.assets
            .iter()
            .map(|a| (a.id, a.path.clone(), a.size, false)),
    );
    let map = AssetMap {
        id: options.ids.new_uuid(),
        annotation: options
            .annotation_text
            .then_some(options.annotation.as_str()),
        issue_date: options.issue_date,
        issuer: &options.issuer,
        creator: &options.creator,
        assets: map_assets,
    };
    // Interop names the files without an extension.
    let (map_name, vol_name) = match options.standard {
        Standard::Smpte => ("ASSETMAP.xml", "VOLINDEX.xml"),
        Standard::Interop => ("ASSETMAP", "VOLINDEX"),
    };
    write(dir, map_name, &map.to_xml(options.standard))?;
    write(dir, vol_name, &volindex_xml(options.standard))?;

    Ok(PackageResult {
        cpl_path: dir.join(cpl_name),
        pkl_path: dir.join(pkl_name),
        assetmap_path: dir.join(map_name),
    })
}

fn write(dir: &Path, name: &str, content: &str) -> Result<()> {
    let path = dir.join(name);
    std::fs::write(&path, content).map_err(|e| Error::Io(path, e))
}

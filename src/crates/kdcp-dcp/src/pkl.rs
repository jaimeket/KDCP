//! Packing List (SMPTE ST 429-8) and Asset Map + Volume Index (SMPTE ST 429-9).

use kdcp_core::{Timestamp, Uuid};
use kdcp_crypto::{Algorithm, Signer, sign_enveloped};
use serde::{Deserialize, Serialize};

use crate::cpl::write_signer;
use crate::xml::{XmlWriter, urn};
use crate::{Result, Standard};

pub const PKL_NS_SMPTE: &str = "http://www.smpte-ra.org/schemas/429-8/2007/PKL";
pub const AM_NS_SMPTE: &str = "http://www.smpte-ra.org/schemas/429-9/2007/AM";
const DSIG_NS: &str = "http://www.w3.org/2000/09/xmldsig#";

/// One file in the package.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PackageAsset {
    pub id: Uuid,
    pub annotation: Option<String>,
    /// Base64 SHA-1 of the file.
    pub hash: String,
    pub size: u64,
    /// `application/mxf` or `text/xml`.
    pub mime: String,
    /// Path relative to the DCP folder.
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pkl {
    pub id: Uuid,
    pub annotation: Option<String>,
    pub issue_date: Timestamp,
    pub issuer: String,
    pub creator: String,
    pub assets: Vec<PackageAsset>,
}

impl Pkl {
    pub fn to_xml(&self, standard: Standard, signer: Option<&Signer>) -> Result<String> {
        assert_eq!(
            standard,
            Standard::Smpte,
            "Interop PKLs are not implemented yet"
        );
        let mut w = XmlWriter::new();
        w.open(
            "PackingList",
            &[("xmlns", PKL_NS_SMPTE), ("xmlns:dsig", DSIG_NS)],
        )
        .leaf("Id", &urn(self.id))
        .opt_leaf("AnnotationText", self.annotation.as_deref())
        .leaf("IssueDate", &self.issue_date.to_string())
        .leaf("Issuer", &self.issuer)
        .leaf("Creator", &self.creator)
        .open("AssetList", &[]);
        for a in &self.assets {
            w.open("Asset", &[])
                .leaf("Id", &urn(a.id))
                .opt_leaf("AnnotationText", a.annotation.as_deref())
                .leaf("Hash", &a.hash)
                .leaf("Size", &a.size.to_string())
                .leaf("Type", &a.mime)
                .leaf("OriginalFileName", &a.path)
                .close("Asset");
        }
        w.close("AssetList");
        if let Some(s) = signer {
            write_signer(&mut w, s);
        }
        w.close("PackingList");
        let xml = w.finish();
        match signer {
            Some(s) => Ok(sign_enveloped(&xml, s, Algorithm::Sha256)?),
            None => Ok(xml),
        }
    }
}

/// ASSETMAP: where each asset (including PKLs) lives on the volume.
pub struct AssetMap<'a> {
    pub id: Uuid,
    pub annotation: Option<&'a str>,
    pub issue_date: Timestamp,
    pub issuer: &'a str,
    pub creator: &'a str,
    /// `(asset id, relative path, size, is_packing_list)`
    pub assets: Vec<(Uuid, String, u64, bool)>,
}

impl AssetMap<'_> {
    pub fn to_xml(&self) -> String {
        let mut w = XmlWriter::new();
        w.open("AssetMap", &[("xmlns", AM_NS_SMPTE)])
            .leaf("Id", &urn(self.id))
            .opt_leaf("AnnotationText", self.annotation)
            .leaf("Creator", self.creator)
            .leaf("VolumeCount", "1")
            .leaf("IssueDate", &self.issue_date.to_string())
            .leaf("Issuer", self.issuer)
            .open("AssetList", &[]);
        for (id, path, size, pkl) in &self.assets {
            w.open("Asset", &[]).leaf("Id", &urn(*id));
            if *pkl {
                w.leaf("PackingList", "true");
            }
            w.open("ChunkList", &[])
                .open("Chunk", &[])
                .leaf("Path", path)
                .leaf("VolumeIndex", "1")
                .leaf("Offset", "0")
                .leaf("Length", &size.to_string())
                .close("Chunk")
                .close("ChunkList")
                .close("Asset");
        }
        w.close("AssetList").close("AssetMap");
        w.finish()
    }
}

pub fn volindex_xml() -> String {
    let mut w = XmlWriter::new();
    w.open("VolumeIndex", &[("xmlns", AM_NS_SMPTE)])
        .leaf("Index", "1")
        .close("VolumeIndex");
    w.finish()
}

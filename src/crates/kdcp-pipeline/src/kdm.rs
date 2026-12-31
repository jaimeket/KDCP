//! Making KDMs for projects and DKDMs: find the composition and its keys, then build one KDM
//! per recipient (shared by the CLI and KDM mode).

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use kdcp_core::{Timestamp, Uuid};
use kdcp_crypto::{Certificate, PrivateKey, Signer};
use kdcp_dcp::reader::Dcp;
use kdcp_kdm::output::KdmFile;
use kdcp_kdm::{Formulation, Kdm, KdmKey, KdmRequest};
use kdcp_project::keys::KeyStore;

/// A composition in a project's output folders.
#[derive(Clone, Debug)]
pub struct ProjectCpl {
    pub dcp_dir: PathBuf,
    pub id: Uuid,
    pub title: String,
    pub encrypted: bool,
    /// Its sound channel 15 holds sign language video.
    pub sign_language: bool,
    /// Key ids the CPL refers to.
    pub key_ids: Vec<Uuid>,
}

/// Every composition found in the DCP folders directly inside `project` (the DCPs `make`
/// wrote), newest folder first.
pub fn project_cpls(project: &Path) -> anyhow::Result<Vec<ProjectCpl>> {
    let mut dirs: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(project)
        .with_context(|| format!("{}", project.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.join("ASSETMAP.xml").is_file() || p.join("ASSETMAP").is_file())
        .map(|p| {
            (
                p.metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH),
                p,
            )
        })
        .collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.0));
    let mut out = Vec::new();
    for (_, dir) in dirs {
        let Ok(dcp) = Dcp::open(&dir) else { continue };
        for c in &dcp.cpls {
            let mut ids: Vec<Uuid> = c
                .cpl
                .reels
                .iter()
                .flat_map(|r| {
                    [
                        r.picture.as_ref().and_then(|p| p.asset.key_id),
                        r.sound.as_ref().and_then(|s| s.key_id),
                        r.subtitle.as_ref().and_then(|s| s.key_id),
                    ]
                })
                .flatten()
                .collect();
            ids.sort();
            ids.dedup();
            out.push(ProjectCpl {
                dcp_dir: dir.clone(),
                id: c.cpl.id,
                title: c.cpl.content_title.clone(),
                encrypted: !ids.is_empty(),
                sign_language: has_sign_language(&c.cpl),
                key_ids: ids,
            });
        }
    }
    Ok(out)
}

pub(crate) fn has_sign_language(cpl: &kdcp_dcp::cpl::Cpl) -> bool {
    cpl.metadata
        .as_ref()
        .is_some_and(|m| m.sign_language.is_some())
}

/// What the KDMs will unlock.
#[derive(Clone, Debug)]
pub struct Source {
    pub cpl_id: Uuid,
    pub title: String,
    pub keys: Vec<KdmKey>,
    /// Its sound channel 15 holds sign language video, which forensic marks would corrupt: every
    /// KDM keeps them out of the data channels.
    pub sign_language: bool,
    /// Where the keys came from, for display.
    pub origin: String,
}

/// The keys of one composition from the project's `keys.kdcp`.
pub fn project_source(project: &Path, cpl: &ProjectCpl) -> anyhow::Result<Source> {
    if !cpl.encrypted {
        bail!("\"{}\" is not encrypted: it needs no KDM", cpl.title);
    }
    let store = KeyStore::load(project)?;
    let mut keys = Vec::new();
    let mut foreign = 0;
    for id in &cpl.key_ids {
        let Some(e) = store.keys.iter().find(|k| k.id == *id) else {
            foreign += 1;
            continue;
        };
        let mut key = [0u8; 16];
        for (i, b) in key.iter_mut().enumerate() {
            *b = e
                .key
                .get(2 * i..2 * i + 2)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .with_context(|| format!("key {id} in keys.kdcp is not 16 hex bytes"))?;
        }
        keys.push(KdmKey {
            key_type: e.kind.clone(),
            key_id: e.id,
            key,
        });
    }
    if keys.is_empty() {
        bail!(
            "none of the keys of \"{}\" are in {}/keys.kdcp (was this DCP made elsewhere?)",
            cpl.title,
            project.display()
        );
    }
    // A version file (VF) refers to the original's encrypted assets: their keys belong to the
    // OV, whose own KDM unlocks them.
    let note = if foreign > 0 {
        format!(" ({foreign} key(s) of the referenced OV are not included: use the OV's KDM too)")
    } else {
        String::new()
    };
    Ok(Source {
        cpl_id: cpl.id,
        title: cpl.title.clone(),
        keys,
        sign_language: cpl.sign_language,
        origin: format!("project {}{note}", project.display()),
    })
}

/// The keys inside a DKDM, decrypted with our own decryption key.
pub fn dkdm_source(path: &Path, own: &Signer, now: Timestamp) -> anyhow::Result<Source> {
    let xml = std::fs::read_to_string(path).with_context(|| format!("{}", path.display()))?;
    let kdm = Kdm::parse(&xml)?;
    kdm.validate(own.chain.leaf(), None, now)?;
    Ok(Source {
        cpl_id: kdm.cpl_id,
        title: kdm.content_title.clone(),
        keys: kdm.decrypt(&own.key)?,
        sign_language: kdm.protects_data_channels,
        origin: format!("DKDM {}", path.display()),
    })
}

/// The keys a KDM (or DKDM) for composition `cpl` gives `own`: it must be addressed to our
/// certificate, be for this composition and be valid now.
pub fn open_kdm(
    path: &Path,
    own: &Signer,
    cpl: Uuid,
    now: Timestamp,
) -> anyhow::Result<Vec<KdmKey>> {
    let xml = std::fs::read_to_string(path).with_context(|| format!("{}", path.display()))?;
    let open = || -> kdcp_kdm::Result<Vec<KdmKey>> {
        let kdm = Kdm::parse(&xml)?;
        kdm.validate(own.chain.leaf(), Some(cpl), now)?;
        kdm.decrypt(&own.key)
    };
    open().with_context(|| format!("{}", path.display()))
}

/// One KDM recipient.
#[derive(Clone, Debug)]
pub struct Recipient {
    pub cinema: String,
    pub screen: String,
    pub certificate: Certificate,
    pub trusted_devices: Vec<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub from: Timestamp,
    pub to: Timestamp,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    pub formulation: Formulation,
    pub disable_forensic_picture: bool,
    pub disable_forensic_audio: bool,
    /// Keep audio marks out of channels 13 to 16 (motion data, sync, sign language video).
    /// Always on for a composition known to have sign language video.
    pub protect_data_channels: bool,
}

/// `YYYYMMDD` of a timestamp (UTC).
pub fn ymd(t: Timestamp) -> String {
    let (y, m, d, ..) = t.to_utc();
    format!("{y:04}{m:02}{d:02}")
}

/// Builds one signed KDM per recipient.
pub fn make_kdms(
    source: &Source,
    recipients: &[Recipient],
    window: Window,
    options: Options,
    signer: &Signer,
    now: Timestamp,
) -> anyhow::Result<Vec<KdmFile>> {
    if window.to.unix() <= window.from.unix() {
        bail!("the KDM validity window ends before it starts");
    }
    recipients
        .iter()
        .map(|r| {
            let xml = kdcp_kdm::build(
                &KdmRequest {
                    cpl_id: source.cpl_id,
                    content_title: &source.title,
                    annotation: None,
                    keys: &source.keys,
                    recipient: &r.certificate,
                    not_valid_before: window.from,
                    not_valid_after: window.to,
                    issue_date: now,
                    content_authenticator: None,
                    disable_forensic_picture: options.disable_forensic_picture,
                    disable_forensic_audio: options.disable_forensic_audio,
                    protect_data_channels: options.protect_data_channels || source.sign_language,
                    formulation: options.formulation,
                    trusted_devices: &r.trusted_devices,
                },
                signer,
            )
            .with_context(|| format!("KDM for {} / {}", r.cinema, r.screen))?;
            Ok(KdmFile {
                cinema: r.cinema.clone(),
                screen: r.screen.clone(),
                film: source.title.clone(),
                from: ymd(window.from),
                to: ymd(window.to),
                xml,
            })
        })
        .collect()
}

/// A KDM for our own Player, valid from yesterday for a year.
pub fn self_kdm(
    source: &Source,
    player: &Signer,
    signer: &Signer,
    now: Timestamp,
) -> anyhow::Result<KdmFile> {
    let r = Recipient {
        cinema: "self".into(),
        screen: "player".into(),
        certificate: player.chain.leaf().clone(),
        trusted_devices: Vec::new(),
    };
    let w = Window {
        from: now.add_seconds(-86_400),
        to: now.add_seconds(365 * 86_400),
    };
    Ok(make_kdms(source, &[r], w, Options::default(), signer, now)?.remove(0))
}

/// A DKDM for the project's composition, addressed to `own`.
pub fn make_dkdm(
    source: &Source,
    own: &Certificate,
    signer: &Signer,
    now: Timestamp,
) -> anyhow::Result<String> {
    Ok(kdcp_kdm::build_dkdm(
        source.cpl_id,
        &source.title,
        &source.keys,
        source.sign_language,
        own,
        signer,
        now,
    )?)
}

/// The private key must belong to `cert`: a guard for DKDM use.
pub fn key_matches(cert: &Certificate, key: &PrivateKey) -> bool {
    cert.public_key().is_ok_and(|p| p == key.public_key())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kdcp_crypto::{ChainSpec, generate_chain};

    #[test]
    fn self_kdm_unlocks_for_our_own_player() {
        let from = Timestamp::now().add_seconds(-3600);
        let signer = generate_chain(&ChainSpec::kdcp_signer(from)).unwrap();
        let player = generate_chain(&ChainSpec::kdcp_decryption(from)).unwrap();
        let source = Source {
            cpl_id: Uuid::new_v4(),
            title: "Self Test".into(),
            keys: vec![KdmKey {
                key_type: "MDIK".into(),
                key_id: Uuid::new_v4(),
                key: [3; 16],
            }],
            sign_language: true,
            origin: String::new(),
        };
        let now = Timestamp::now();
        let f = self_kdm(&source, &player, &signer, now).unwrap();
        let kdm = Kdm::parse(&f.xml).unwrap();
        kdm.validate(player.chain.leaf(), Some(source.cpl_id), now)
            .unwrap();
        assert_eq!(kdm.decrypt(&player.key).unwrap(), source.keys);
        assert!(kdm.protects_data_channels, "sign language video");
        assert!(key_matches(player.chain.leaf(), &player.key));
        assert!(!key_matches(signer.chain.leaf(), &player.key));
    }

    #[test]
    fn rejects_backwards_windows() {
        let from = Timestamp::now().add_seconds(-3600);
        let signer = generate_chain(&ChainSpec::kdcp_signer(from)).unwrap();
        let player = generate_chain(&ChainSpec::kdcp_decryption(from)).unwrap();
        let source = Source {
            cpl_id: Uuid::new_v4(),
            title: "T".into(),
            keys: vec![],
            sign_language: false,
            origin: String::new(),
        };
        let r = Recipient {
            cinema: "c".into(),
            screen: "s".into(),
            certificate: player.chain.leaf().clone(),
            trusted_devices: vec![],
        };
        let now = Timestamp::now();
        let w = Window {
            from: now,
            to: now.add_seconds(-10),
        };
        assert!(make_kdms(&source, &[r], w, Options::default(), &signer, now).is_err());
    }
}

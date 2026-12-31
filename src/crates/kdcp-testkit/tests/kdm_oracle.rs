//! kdcp-kdm output checked by OpenSSL (OAEP key payloads) and xmlsec1 (the by-ID signature).

use kdcp_core::{Timestamp, Uuid};
use kdcp_crypto::{ChainSpec, generate_chain};
use kdcp_kdm::{KdmKey, KdmRequest, build};
use kdcp_testkit::{Tool, require, run_tool};

fn kdm() -> (String, kdcp_crypto::Signer, kdcp_crypto::Signer, Uuid) {
    let from = Timestamp::now().add_seconds(-3600);
    let signer = generate_chain(&ChainSpec::kdcp_signer(from)).unwrap();
    let player = generate_chain(&ChainSpec::kdcp_decryption(from)).unwrap();
    let cpl = Uuid::new_v4();
    let keys = [KdmKey {
        key_type: "MDIK".into(),
        key_id: Uuid::new_v4(),
        key: *b"0123456789abcdef",
    }];
    let xml = build(
        &KdmRequest {
            cpl_id: cpl,
            content_title: "Oracle",
            annotation: None,
            keys: &keys,
            recipient: player.chain.leaf(),
            not_valid_before: from,
            not_valid_after: from.add_seconds(86_400 * 30),
            issue_date: from,
            content_authenticator: None,
            disable_forensic_picture: false,
            disable_forensic_audio: false,
            protect_data_channels: true,
            formulation: kdcp_kdm::Formulation::default(),
            trusted_devices: &[],
        },
        &signer,
    )
    .unwrap();
    (xml, signer, player, cpl)
}

#[test]
fn openssl_decrypts_the_key_payload() {
    let openssl = std::path::Path::new("/opt/homebrew/opt/openssl@3/bin/openssl");
    if !openssl.is_file() {
        eprintln!("skipping: Homebrew openssl@3 not found");
        return;
    }
    let (xml, signer, player, cpl) = kdm();
    let dir = tempfile::tempdir().unwrap();
    let doc = roxmltree::Document::parse(&xml).unwrap();
    let b64: String = doc
        .descendants()
        .find(|n| n.tag_name().name() == "CipherValue")
        .and_then(|n| n.text())
        .unwrap()
        .split_whitespace()
        .collect();
    let ct = dir.path().join("ct.b64");
    std::fs::write(&ct, b64).unwrap();
    let key = dir.path().join("key.pem");
    std::fs::write(&key, player.key.to_pem()).unwrap();
    let raw = dir.path().join("ct.bin");
    assert!(
        std::process::Command::new(openssl)
            .args(["base64", "-d", "-A", "-in"])
            .arg(&ct)
            .arg("-out")
            .arg(&raw)
            .status()
            .unwrap()
            .success()
    );
    let out = std::process::Command::new(openssl)
        .args(["pkeyutl", "-decrypt", "-inkey"])
        .arg(&key)
        .args([
            "-pkeyopt",
            "rsa_padding_mode:oaep",
            "-pkeyopt",
            "rsa_oaep_md:sha1",
            "-pkeyopt",
            "rsa_mgf1_md:sha1",
            "-in",
        ])
        .arg(&raw)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let p = out.stdout;
    assert_eq!(p.len(), 138);
    assert_eq!(
        &p[..16],
        &[
            0xf1, 0xdc, 0x12, 0x44, 0x60, 0x16, 0x9a, 0x0e, 0x85, 0xbc, 0x30, 0x06, 0x42, 0xf8,
            0x66, 0xab
        ]
    );
    use base64::Engine;
    let thumb = base64::engine::general_purpose::STANDARD
        .decode(signer.chain.leaf().thumbprint())
        .unwrap();
    assert_eq!(&p[16..36], &thumb[..]);
    assert_eq!(&p[36..52], cpl.as_bytes());
    assert_eq!(&p[52..56], b"MDIK");
    assert_eq!(&p[122..138], b"0123456789abcdef");
    assert!(std::str::from_utf8(&p[72..97]).unwrap().ends_with("+00:00"));
}

#[test]
fn xmlsec1_verifies_the_by_id_signature() {
    if require(Tool::Xmlsec1).is_none() {
        return;
    }
    let (xml, signer, ..) = kdm();
    let dir = tempfile::tempdir().unwrap();
    let leaf = dir.path().join("leaf.pem");
    std::fs::write(&leaf, signer.chain.leaf().to_pem()).unwrap();
    let verify = |doc: &str| {
        let path = dir.path().join("kdm.xml");
        std::fs::write(&path, doc).unwrap();
        run_tool(
            Tool::Xmlsec1,
            &[
                "--verify",
                "--id-attr:Id",
                "AuthenticatedPublic",
                "--id-attr:Id",
                "AuthenticatedPrivate",
                "--pubkey-cert-pem",
                leaf.to_str().unwrap(),
                "--lax-key-search",
                path.to_str().unwrap(),
            ],
        )
    };
    verify(&xml).unwrap();
    assert!(verify(&xml.replace("Oracle", "Oracl3")).is_err());
}

/// DCP-o-matic (libdcp) is the reference implementation for what a cinema-side KDM consumer
/// does: its own decryption certificate gets a KDM from us, and it must be able to read our
/// encrypted DCP with it. (Stands in for "plays in DCP-o-matic Player", which uses the same
/// libdcp decryption.)
#[test]
#[ignore = "needs DCP-o-matic 2 installed; an Intel app under Rosetta that can wedge on crashes. Run with --ignored"]
fn dcpomatic_decrypts_our_encrypted_dcp_with_our_kdm() {
    use kdcp_pipeline::kdm as kdms;
    use kdcp_project::{Content, Film};
    let app = std::path::Path::new("/Applications/DCP-o-matic 2.app/Contents/MacOS");
    let (create, cli) = (app.join("dcpomatic2_create"), app.join("dcpomatic2_cli"));
    if !create.is_file() || require(Tool::Ffmpeg).is_none() {
        eprintln!("skipping: DCP-o-matic or FFmpeg not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let clip = kdcp_testkit::generate_clip(
        dir.path(),
        "clip.mov",
        &kdcp_testkit::ClipSpec {
            seconds: 2.0,
            ..Default::default()
        },
    )
    .unwrap();
    let mut film = Film::new("DomKdm");
    film.dcp.content_kind = kdcp_dcp::cpl::ContentKind::Test;
    film.dcp.encrypted = true;
    let mut c = Content::new(clip);
    kdcp_pipeline::examine::examine_content(&mut c, film.audio.channels).unwrap();
    film.content.push(c);
    let project = dir.path().join("project");
    film.save(&project).unwrap();
    let maker =
        generate_chain(&ChainSpec::kdcp_signer(Timestamp::now().add_seconds(-3600))).unwrap();
    let made = kdcp_pipeline::make_dcp(
        &film,
        &kdcp_pipeline::MakeOptions {
            project_dir: Some(project.clone()),
            signer: Some(&maker),
            ..Default::default()
        },
    )
    .unwrap();

    // 1. Let DCP-o-matic write its default config (with its own decryption chain) and take
    //    that chain's leaf certificate.
    let cfg = dir.path().join("cfg");
    let run_create = |film_dir: &str, kdm: Option<&std::path::Path>| {
        let mut cmd = std::process::Command::new(&create);
        cmd.arg("--config")
            .arg(&cfg)
            .arg("-o")
            .arg(dir.path().join(film_dir));
        if let Some(k) = kdm {
            cmd.arg("--kdm").arg(k);
        }
        let out = cmd.arg(&made.dir).output().unwrap();
        String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned()
    };
    run_create("probe", None);
    let config_xml = std::fs::read_to_string(cfg.join("2.16/config.xml"))
        .or_else(|_| {
            // The config subfolder is named after the DCP-o-matic version.
            let sub = std::fs::read_dir(&cfg)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p.join("config.xml").is_file())
                .expect("config.xml");
            std::fs::read_to_string(sub.join("config.xml"))
        })
        .unwrap();
    let decryption = &config_xml
        [config_xml.find("<Decryption>").unwrap()..config_xml.find("</Decryption>").unwrap()];
    let leaf_pem = decryption
        .split("-----END CERTIFICATE-----")
        .filter(|b| b.contains("-----BEGIN CERTIFICATE-----"))
        .last()
        .map(|b| {
            format!(
                "{}-----END CERTIFICATE-----\n",
                &b[b.find("-----BEGIN CERTIFICATE-----").unwrap()..]
            )
        })
        .unwrap();
    let their_cert = kdcp_crypto::Certificate::from_pem(&leaf_pem).unwrap();

    // 2. A KDM from us for their certificate.
    let source = kdms::project_source(&project, &kdms::project_cpls(&project).unwrap()[0]).unwrap();
    let now = Timestamp::now();
    let window = kdms::Window {
        from: now.add_seconds(-3600),
        to: now.add_seconds(86_400),
    };
    let recipient = |cert: kdcp_crypto::Certificate| kdms::Recipient {
        cinema: "c".into(),
        screen: "s".into(),
        certificate: cert,
        trusted_devices: vec![],
    };
    let good = kdms::make_kdms(
        &source,
        &[recipient(their_cert)],
        window,
        kdms::Options::default(),
        &maker,
        now,
    )
    .unwrap();
    let good_path = dir.path().join("good.xml");
    std::fs::write(&good_path, &good[0].xml).unwrap();
    // …and one for somebody else, which they must refuse.
    let other = generate_chain(&ChainSpec::kdcp_decryption(now.add_seconds(-3600))).unwrap();
    let bad = kdms::make_kdms(
        &source,
        &[recipient(other.chain.leaf().clone())],
        window,
        kdms::Options::default(),
        &maker,
        now,
    )
    .unwrap();
    let bad_path = dir.path().join("bad.xml");
    std::fs::write(&bad_path, &bad[0].xml).unwrap();
    let refused = run_create("bad-film", Some(&bad_path));
    assert!(
        refused.contains("not made for DCP-o-matic's decryption certificate"),
        "{refused}"
    );

    // 3. With the right KDM, DCP-o-matic reads the encrypted DCP: re-making it gives a
    //    picture track of real content (a failed decryption would give noise or nothing).
    let accepted = run_create("good-film", Some(&good_path));
    assert!(
        !accepted.contains("Could not decrypt") && !accepted.contains("not made for"),
        "{accepted}"
    );
    let out = std::process::Command::new(&cli)
        .arg("--config")
        .arg(&cfg)
        .arg(dir.path().join("good-film"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let remade = std::fs::read_dir(dir.path().join("good-film"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.join("ASSETMAP.xml").is_file())
        .expect("DCP-o-matic wrote a DCP");
    let picture = std::fs::read_dir(&remade)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.file_name().unwrap().to_string_lossy().starts_with("j2c_"))
        .unwrap();
    assert!(
        std::fs::metadata(&picture).unwrap().len() > 2_000_000,
        "picture track too small"
    );
    // Frame content: decode its first frame with our reader and check it isn't flat.
    let dcp = kdcp_dcp::reader::Dcp::open(&remade).unwrap();
    let mut tf = kdcp_mxf::TrackFile::open(
        dcp.assets
            .values()
            .find(|p| p.file_name().unwrap().to_string_lossy().starts_with("j2c_"))
            .unwrap(),
    )
    .unwrap();
    let frame = tf.read_frame(10, None).unwrap();
    let img = kdcp_j2k::J2kDecoder::decode(&kdcp_j2k::OpenJpeg, &frame, 3).unwrap();
    let ys: Vec<u16> = img.data().as_chunks::<3>().0.iter().map(|p| p[1]).collect();
    let (lo, hi) = (ys.iter().min().unwrap(), ys.iter().max().unwrap());
    assert!(
        hi - lo > 1000,
        "DCP-o-matic's output looks flat ({lo}..{hi}): decryption failed?"
    );
}

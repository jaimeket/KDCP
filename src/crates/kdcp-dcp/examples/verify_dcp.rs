//! Verifies a DCP folder and prints the report: `verify_dcp <dir> [--no-hash]`.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = std::path::PathBuf::from(args.first().expect("usage: verify_dcp <dir> [--no-hash]"));
    let options = kdcp_dcp::verify::Options {
        check_hashes: !args.iter().any(|a| a == "--no-hash"),
        ..Default::default()
    };
    match kdcp_dcp::reader::Dcp::open(&dir) {
        Ok(dcp) => {
            for c in &dcp.cpls {
                println!(
                    "CPL {} \"{}\" {:?}, {} reel(s), {} frames, signed={}",
                    c.cpl.id,
                    c.cpl.content_title,
                    c.cpl.content_kind,
                    c.cpl.reels.len(),
                    c.cpl.duration(),
                    c.signed
                );
            }
        }
        Err(e) => println!("open failed: {e}"),
    }
    let report = kdcp_dcp::verify::verify(&dir, &options);
    for f in &report.findings {
        println!("{:?} [{}] {}", f.severity, f.code, f.message);
    }
}

//! Writing a batch of KDMs: file names from a template, optional folder per cinema, optional
//! zip per cinema.

use std::io::Write;
use std::path::{Path, PathBuf};

/// The default file name template.
pub const DEFAULT_TEMPLATE: &str = "KDM_{film}_{cinema}_{screen}_{from}_{to}.xml";

/// One KDM ready to write.
pub struct KdmFile {
    pub cinema: String,
    pub screen: String,
    pub film: String,
    /// `YYYYMMDD` of the validity window.
    pub from: String,
    pub to: String,
    pub xml: String,
}

/// Replaces `{film}`, `{cinema}`, `{screen}`, `{from}`, `{to}` and makes the result a safe file
/// name.
pub fn file_name(template: &str, k: &KdmFile) -> String {
    let t = template
        .replace("{film}", &k.film)
        .replace("{cinema}", &k.cinema)
        .replace("{screen}", &k.screen)
        .replace("{from}", &k.from)
        .replace("{to}", &k.to);
    safe(&t)
}

/// Keeps letters, digits and `-_.`; everything else becomes `_`. Never empty, never starts
/// with a dot.
pub fn safe(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while out.starts_with('.') {
        out.remove(0);
    }
    if out.is_empty() {
        "kdm.xml".into()
    } else {
        out
    }
}

#[derive(Clone, Debug, Default)]
pub struct OutputOptions {
    pub template: String,
    /// A subfolder per cinema.
    pub folder_per_cinema: bool,
    /// One zip per cinema holding that cinema's KDMs (instead of loose files).
    pub zip_per_cinema: bool,
}

/// Writes `files` under `dir`; returns the paths created. Existing files are replaced.
pub fn write(dir: &Path, files: &[KdmFile], opts: &OutputOptions) -> std::io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    let template = if opts.template.is_empty() {
        DEFAULT_TEMPLATE
    } else {
        &opts.template
    };
    let mut out = Vec::new();
    if opts.zip_per_cinema {
        let mut cinemas: Vec<&str> = files.iter().map(|f| f.cinema.as_str()).collect();
        cinemas.dedup();
        cinemas.sort_unstable();
        cinemas.dedup();
        for c in cinemas {
            let first = files.iter().find(|f| f.cinema == c).expect("present");
            let path = dir.join(format!("{}_{}.zip", safe(&first.film), safe(c)));
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path)?);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for f in files.iter().filter(|f| f.cinema == c) {
                zip.start_file(file_name(template, f), options)
                    .map_err(std::io::Error::other)?;
                zip.write_all(f.xml.as_bytes())?;
            }
            zip.finish().map_err(std::io::Error::other)?;
            out.push(path);
        }
        return Ok(out);
    }
    for f in files {
        let folder = if opts.folder_per_cinema {
            dir.join(safe(&f.cinema))
        } else {
            dir.to_path_buf()
        };
        std::fs::create_dir_all(&folder)?;
        let path = folder.join(file_name(template, f));
        std::fs::write(&path, &f.xml)?;
        out.push(path);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kdm(cinema: &str, screen: &str) -> KdmFile {
        KdmFile {
            cinema: cinema.into(),
            screen: screen.into(),
            film: "My Film".into(),
            from: "20261001".into(),
            to: "20261101".into(),
            xml: "<x/>".into(),
        }
    }

    #[test]
    fn names_are_templated_and_safe() {
        assert_eq!(
            file_name(DEFAULT_TEMPLATE, &kdm("Rex / Main", "Screen 1")),
            "KDM_My_Film_Rex___Main_Screen_1_20261001_20261101.xml"
        );
        assert_eq!(
            safe("../etc"),
            "_._etc".trim_start_matches("_.").to_string()
        );
        assert!(!safe("..").starts_with('.'));
    }

    #[test]
    fn writes_loose_per_cinema_and_zip() {
        let files = [kdm("Rex", "1"), kdm("Rex", "2"), kdm("Odeon", "1")];
        let dir = tempfile::tempdir().unwrap();
        let loose = write(dir.path(), &files, &OutputOptions::default()).unwrap();
        assert_eq!(loose.len(), 3);
        assert!(loose.iter().all(|p| p.parent() == Some(dir.path())));
        let per = write(
            &dir.path().join("p"),
            &files,
            &OutputOptions {
                folder_per_cinema: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            per[0].parent().unwrap().ends_with("Rex")
                && per[2].parent().unwrap().ends_with("Odeon")
        );
        let zips = write(
            &dir.path().join("z"),
            &files,
            &OutputOptions {
                zip_per_cinema: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(zips.len(), 2);
        let rex = zips
            .iter()
            .find(|p| p.to_string_lossy().contains("Rex"))
            .unwrap();
        let mut archive = zip::ZipArchive::new(std::fs::File::open(rex).unwrap()).unwrap();
        assert_eq!(archive.len(), 2);
        assert!(archive.by_index(0).is_ok());
    }
}

//! `cargo xtask ffmpeg` and `cargo xtask package`: an LGPL FFmpeg, then `dist/KDCP.app` and a
//! `.dmg` (plan Phase 7).
//!
//! The app bundle is self-contained: every non-system dynamic library the binary needs is
//! copied into `Contents/Frameworks` and the references are rewritten with `install_name_tool`
//! to `@executable_path/../Frameworks`. Signing is ad-hoc (`codesign -s -`): fine for running on
//! this Mac and on others after "Open Anyway". Developer ID signing and notarisation need a
//! Ketcom Apple Developer account.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};

const FFMPEG_VERSION: &str = "9.0.2";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .canonicalize()
        .expect("workspace root")
}

pub fn ffmpeg_prefix() -> PathBuf {
    std::env::var_os("KDCP_FFMPEG_LGPL")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".local/kdcp-tools/ffmpeg-lgpl")
        })
}

fn run(cmd: &mut Command) -> anyhow::Result<()> {
    eprintln!("$ {cmd:?}");
    let status = cmd.status().with_context(|| format!("{cmd:?}"))?;
    if !status.success() {
        bail!("{cmd:?} failed ({status})");
    }
    Ok(())
}

fn output(cmd: &mut Command) -> anyhow::Result<String> {
    let out = cmd.output().with_context(|| format!("{cmd:?}"))?;
    if !out.status.success() {
        bail!("{cmd:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Downloads and builds an LGPL-only FFmpeg shared library set (no x264/x265, no GPL parts)
/// into [`ffmpeg_prefix`]. Homebrew's FFmpeg is GPL, which an MIT app must not ship.
pub fn ffmpeg() -> anyhow::Result<()> {
    let prefix = ffmpeg_prefix();
    if prefix.join("lib/libavcodec.dylib").exists() {
        eprintln!("an LGPL FFmpeg is already in {}", prefix.display());
        return Ok(());
    }
    let work = std::env::temp_dir().join("kdcp-ffmpeg-build");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let tar = work.join("ffmpeg.tar.xz");
    run(Command::new("curl")
        .args(["-fsSL", "-o"])
        .arg(&tar)
        .arg(format!(
            "https://ffmpeg.org/releases/ffmpeg-{FFMPEG_VERSION}.tar.xz"
        )))?;
    run(Command::new("tar").arg("xf").arg(&tar).arg("-C").arg(&work))?;
    let src = work.join(format!("ffmpeg-{FFMPEG_VERSION}"));
    run(Command::new("./configure")
        .current_dir(&src)
        .arg(format!("--prefix={}", prefix.display()))
        .args([
            "--enable-shared",
            "--disable-static",
            "--disable-programs",
            "--disable-doc",
            "--disable-debug",
            "--disable-gpl",
            "--disable-nonfree",
            "--disable-autodetect",
            "--enable-zlib",
            "--enable-iconv",
            "--enable-videotoolbox",
            "--enable-pic",
            "--extra-libs=-liconv",
        ]))?;
    let jobs = std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get);
    run(Command::new("make")
        .current_dir(&src)
        .arg(format!("-j{jobs}")))?;
    run(Command::new("make").current_dir(&src).arg("install"))?;
    let _ = std::fs::remove_dir_all(&work);
    eprintln!(
        "LGPL FFmpeg {FFMPEG_VERSION} installed in {}",
        prefix.display()
    );
    Ok(())
}

pub fn package() -> anyhow::Result<()> {
    let root = root();
    let prefix = ffmpeg_prefix();
    if !prefix.join("lib/libavcodec.dylib").exists() {
        bail!(
            "no LGPL FFmpeg in {}: run `cargo xtask ffmpeg` first (Homebrew's FFmpeg is GPL and must not be bundled)",
            prefix.display()
        );
    }
    let version = env!("CARGO_PKG_VERSION");
    let target_dir = root.join("target/package");
    // 1. Build against the LGPL FFmpeg.
    run(Command::new(env!("CARGO"))
        .current_dir(&root)
        .env("CARGO_TARGET_DIR", &target_dir)
        .env("PKG_CONFIG_PATH", prefix.join("lib/pkgconfig"))
        .env("PKG_CONFIG_LIBDIR", prefix.join("lib/pkgconfig"))
        .args(["build", "--release", "-p", "kdcp"]))?;
    let binary = target_dir.join("release/kdcp");

    // 2. The bundle skeleton.
    let dist = root.join("dist");
    let app = dist.join("KDCP.app");
    let _ = std::fs::remove_dir_all(&app);
    let (macos, frameworks, resources) = (
        app.join("Contents/MacOS"),
        app.join("Contents/Frameworks"),
        app.join("Contents/Resources"),
    );
    for d in [&macos, &frameworks, &resources] {
        std::fs::create_dir_all(d)?;
    }
    std::fs::copy(&binary, macos.join("kdcp"))?;
    std::fs::copy(
        root.join("assets/brand/generated/KDCP.icns"),
        resources.join("KDCP.icns"),
    )
    .context("assets/brand/generated/KDCP.icns (run `cargo xtask icons`)")?;
    std::fs::write(app.join("Contents/Info.plist"), info_plist(version))?;
    std::fs::write(app.join("Contents/PkgInfo"), "APPL????")?;
    let licences = resources.join("Licenses");
    std::fs::create_dir_all(&licences)?;
    std::fs::copy(root.join("LICENSE"), licences.join("KDCP-MIT.txt"))?;
    std::fs::copy(root.join("ATTRIBUTION.md"), licences.join("ATTRIBUTION.md"))?;
    for f in std::fs::read_dir(root.join("assets/fonts"))? {
        let p = f?.path();
        if p.extension().is_some_and(|e| e == "txt") {
            std::fs::copy(&p, licences.join(p.file_name().expect("file name")))?;
        }
    }
    std::fs::write(licences.join("FFmpeg-LGPL.txt"), ffmpeg_notice())?;

    // 3. Bundle the dynamic libraries.
    bundle_libraries(&macos.join("kdcp"), &frameworks)?;

    // 4. Ad-hoc signature (each library, then the app), and checks.
    for lib in std::fs::read_dir(&frameworks)? {
        run(Command::new("codesign")
            .args(["--force", "--sign", "-", "--timestamp=none"])
            .arg(lib?.path()))?;
    }
    run(Command::new("codesign")
        .args(["--force", "--sign", "-", "--timestamp=none"])
        .arg(&app))?;
    run(Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&app))?;
    let left_over: Vec<String> = linked_libraries(&macos.join("kdcp"))?
        .into_iter()
        .filter(|l| !is_system(l) && !l.starts_with("@executable_path/"))
        .collect();
    if !left_over.is_empty() {
        bail!("the binary still links outside the bundle: {left_over:?}");
    }
    let v = output(Command::new(macos.join("kdcp")).arg("--version"))?;
    eprintln!("{}", v.trim());

    // 5. The disk image.
    let dmg = dist.join(format!("KDCP-{version}-{}.dmg", std::env::consts::ARCH));
    let stage = dist.join("dmg-stage");
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage)?;
    run(Command::new("cp").arg("-R").arg(&app).arg(&stage))?;
    std::os::unix::fs::symlink("/Applications", stage.join("Applications"))?;
    let _ = std::fs::remove_file(&dmg);
    run(Command::new("hdiutil")
        .args([
            "create",
            "-volname",
            "KDCP",
            "-ov",
            "-format",
            "UDZO",
            "-srcfolder",
        ])
        .arg(&stage)
        .arg(&dmg))?;
    let _ = std::fs::remove_dir_all(&stage);
    let _ = std::fs::remove_dir_all(&target_dir);
    eprintln!("\nbuilt {} and {}", app.display(), dmg.display());
    Ok(())
}

fn is_system(lib: &str) -> bool {
    lib.starts_with("/usr/lib/") || lib.starts_with("/System/")
}

/// Install names the binary or library links against.
fn linked_libraries(file: &Path) -> anyhow::Result<Vec<String>> {
    Ok(output(Command::new("otool").arg("-L").arg(file))?
        .lines()
        .skip(1)
        .filter_map(|l| l.trim().split(" (").next().map(str::to_string))
        .collect())
}

/// Copies every non-system library `binary` needs (and theirs, recursively) into `dest` and
/// points the references at `@executable_path/../Frameworks`.
fn bundle_libraries(binary: &Path, dest: &Path) -> anyhow::Result<()> {
    let mut queue = vec![binary.to_path_buf()];
    let mut done: BTreeSet<PathBuf> = BTreeSet::new();
    while let Some(file) = queue.pop() {
        for dep in linked_libraries(&file)? {
            if is_system(&dep) || dep.starts_with("@executable_path/") {
                continue;
            }
            let src = resolve(&dep, &file)?;
            let name = src
                .file_name()
                .expect("library name")
                .to_string_lossy()
                .into_owned();
            let target = dest.join(&name);
            if done.insert(target.clone()) {
                std::fs::copy(&src, &target).with_context(|| format!("copy {}", src.display()))?;
                let mut perms = std::fs::metadata(&target)?.permissions();
                std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
                std::fs::set_permissions(&target, perms)?;
                run(Command::new("install_name_tool")
                    .arg("-id")
                    .arg(format!("@executable_path/../Frameworks/{name}"))
                    .arg(&target))?;
                queue.push(target);
            }
            run(Command::new("install_name_tool")
                .arg("-change")
                .arg(&dep)
                .arg(format!("@executable_path/../Frameworks/{name}"))
                .arg(&file))?;
        }
    }
    eprintln!("bundled {} libraries", done.len());
    Ok(())
}

/// Finds the file an install name refers to (`@rpath` and `@loader_path` against `from`).
fn resolve(dep: &str, from: &Path) -> anyhow::Result<PathBuf> {
    let p = if let Some(rest) = dep.strip_prefix("@loader_path/") {
        from.parent().unwrap_or(Path::new("/")).join(rest)
    } else if let Some(rest) = dep.strip_prefix("@rpath/") {
        let prefix = ffmpeg_prefix().join("lib").join(rest);
        if prefix.exists() {
            prefix
        } else {
            PathBuf::from("/opt/homebrew/lib").join(rest)
        }
    } else {
        PathBuf::from(dep)
    };
    p.canonicalize()
        .with_context(|| format!("{dep} (needed by {})", from.display()))
}

fn info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>KDCP</string>
  <key>CFBundleDisplayName</key><string>KDCP</string>
  <key>CFBundleIdentifier</key><string>co.ketcom.kdcp</string>
  <key>CFBundleExecutable</key><string>kdcp</string>
  <key>CFBundleIconFile</key><string>KDCP</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>{version}</string>
  <key>CFBundleVersion</key><string>{version}</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.video</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSHumanReadableCopyright</key><string>© Ketcom. MIT licence.</string>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>KDCP project</string>
      <key>CFBundleTypeRole</key><string>Editor</string>
      <key>LSItemContentTypes</key><array><string>co.ketcom.kdcp.project</string></array>
    </dict>
    <dict>
      <key>CFBundleTypeName</key><string>DCP or project folder</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSItemContentTypes</key><array><string>public.folder</string></array>
    </dict>
    <dict>
      <key>CFBundleTypeName</key><string>Key Delivery Message</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>CFBundleTypeExtensions</key><array><string>xml</string></array>
    </dict>
  </array>
  <key>UTExportedTypeDeclarations</key>
  <array>
    <dict>
      <key>UTTypeIdentifier</key><string>co.ketcom.kdcp.project</string>
      <key>UTTypeDescription</key><string>KDCP project</string>
      <key>UTTypeConformsTo</key><array><string>public.json</string></array>
      <key>UTTypeTagSpecification</key>
      <dict><key>public.filename-extension</key><array><string>kdcp</string></array></dict>
    </dict>
  </array>
</dict>
</plist>
"#
    )
}

fn ffmpeg_notice() -> String {
    format!(
        "KDCP bundles FFmpeg {FFMPEG_VERSION} shared libraries (libavcodec, libavformat, libavutil,\n\
         libswscale, libswresample, libavfilter, libavdevice) under the GNU LGPL version 2.1 or later.\n\n\
         They were built without any GPL or non-free component:\n\
           ./configure --enable-shared --disable-static --disable-programs --disable-gpl\n\
             --disable-nonfree --disable-autodetect --enable-zlib --enable-iconv\n\
             --enable-videotoolbox --enable-pic --extra-libs=-liconv\n\n\
         Source: https://ffmpeg.org/releases/ffmpeg-{FFMPEG_VERSION}.tar.xz, unmodified. `cargo xtask ffmpeg`\n\
         in the KDCP repository rebuilds exactly these libraries. You can replace the libraries in\n\
         Contents/Frameworks with your own build of the same version (the app is ad-hoc signed;\n\
         re-sign it with `codesign --force --deep --sign - KDCP.app`).\n\n\
         FFmpeg licence: https://ffmpeg.org/legal.html\n"
    )
}

//! KDCP: the single app. With no arguments it opens the GUI; with a subcommand it runs
//! headless as the CLI (plan §7.6).

use kdcp::{cli, shell};

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use kdcp_ui::ModeId;

#[derive(Parser)]
#[command(name = "kdcp", version, about = "KDCP: Ketcom DCP suite")]
struct Cli {
    /// More detailed logging.
    #[arg(short, long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Open the app (the default when no subcommand is given).
    Gui {
        /// Mode to open in (default: the last one used).
        #[arg(long, value_enum)]
        mode: Option<ModeArg>,
        /// A project folder (opens in the Editor) or DCP folder (opens in the Player).
        path: Option<PathBuf>,
    },
    /// Create a project folder.
    New {
        dir: PathBuf,
        #[arg(long)]
        name: String,
        /// A project file to copy settings from, or a template name from the config folder.
        #[arg(long)]
        template: Option<PathBuf>,
    },
    /// Examine media files (or image-sequence folders) and add them to a project.
    Add {
        project: PathBuf,
        #[arg(required = true)]
        media: Vec<PathBuf>,
    },
    /// Change settings: `dcp.container=scope`, `markers.ffec=1440`, `content.0.video.fit=105%`.
    Set {
        project: PathBuf,
        #[arg(required = true)]
        assignments: Vec<String>,
    },
    /// Make the DCP.
    Make {
        project: PathBuf,
        /// Output folder (default: <project>/<DCP name>).
        #[arg(long, short)]
        output: Option<PathBuf>,
        /// Encode threads (default: all cores).
        #[arg(long)]
        threads: Option<usize>,
        /// Replace the DCP files in an existing output folder.
        #[arg(long)]
        force: bool,
        /// Skip the verification at the end.
        #[arg(long)]
        no_verify: bool,
    },
    /// Check a DCP: structure, hashes, signatures, JPEG2000 profile.
    Verify {
        dcp: PathBuf,
        /// For a version file: the OV folder(s) it refers to (repeatable).
        #[arg(long = "with")]
        with: Vec<PathBuf>,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Skip re-hashing the essence (fast).
        #[arg(long)]
        no_hash: bool,
    },
    /// Quality control: verifier findings plus picture bitrate and sound levels, silence,
    /// phase and A/V length. Exit status 1 when something is wrong.
    Qc {
        dcp: PathBuf,
        /// Which composition (index) when the DCP has several.
        #[arg(long, default_value_t = 0)]
        cpl: usize,
        /// A KDM for this machine's certificate (encrypted DCPs).
        #[arg(long)]
        kdm: Option<PathBuf>,
        /// Print everything as JSON.
        #[arg(long)]
        json: bool,
        /// Also write an HTML report here.
        #[arg(long)]
        html: Option<PathBuf>,
        /// Skip re-hashing the essence (fast).
        #[arg(long)]
        no_hash: bool,
        /// Picture bit rate limit in Mbit/s (default 250, the DCI limit). Raise it for a DCP
        /// made with higher bit rates on purpose (`dcp.higher_bitrates`).
        #[arg(long, default_value_t = 250.0)]
        limit_mbps: f64,
    },
    /// Merge compositions into one: a new CPL whose reels are theirs in order, over the same
    /// track files (hard-linked; nothing is decoded, so encrypted DCPs merge without KDMs).
    Merge {
        /// Two or more DCP folders, in play order. `FOLDER:N` picks composition N (default 0).
        #[arg(required = true, num_args = 2..)]
        sources: Vec<String>,
        /// Where to write the merged DCP (a new folder).
        #[arg(long, short)]
        output: PathBuf,
        /// Title of the merged composition (default: the first one's).
        #[arg(long)]
        title: Option<String>,
        /// Leave the CPL and PKL unsigned.
        #[arg(long)]
        unsigned: bool,
        /// Copy the track files instead of hard-linking them.
        #[arg(long)]
        copy: bool,
        /// Replace the DCP files in an existing output folder.
        #[arg(long)]
        force: bool,
    },
    /// Convert a subtitle file (SRT, ASS/SSA, DCP XML) to DCP subtitle XML, or a timed-text MXF.
    Subs {
        input: PathBuf,
        /// Output file: `.xml`, or `.mxf` for a SMPTE timed-text track file.
        #[arg(long, short)]
        output: PathBuf,
        /// smpte or interop (an `.mxf` output is always SMPTE).
        #[arg(long, default_value = "smpte")]
        standard: String,
        /// DCP frame rate.
        #[arg(long, default_value_t = 24)]
        fps: u32,
        /// RFC 5646 language, e.g. `fr` (default: what the file says, else `en`).
        #[arg(long)]
        language: Option<String>,
        /// Title written in the document (default: the input's file name).
        #[arg(long)]
        title: Option<String>,
        /// Font size in DCP points (792 = picture height).
        #[arg(long, default_value_t = 42)]
        size: u32,
        /// Fade each subtitle in over this many seconds.
        #[arg(long, default_value_t = 0.0)]
        fade_in: f64,
        /// Fade each subtitle out over this many seconds.
        #[arg(long, default_value_t = 0.0)]
        fade_out: f64,
        /// Shift all times by this many seconds (negative = earlier).
        #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
        offset: f64,
    },
    /// Edit a finished DCP without its source: a new composition over the same track files
    /// (hard-linked), re-hashed and re-signed.
    Edit {
        dcp: PathBuf,
        /// Where to write the edited DCP (a new folder).
        #[arg(long, short)]
        output: PathBuf,
        /// Which composition (index) when the DCP has several.
        #[arg(long, default_value_t = 0)]
        cpl: usize,
        /// New title (ContentTitleText and AnnotationText).
        #[arg(long)]
        title: Option<String>,
        /// New content kind (feature, trailer, test, …).
        #[arg(long)]
        kind: Option<String>,
        /// Replace the ratings: AGENCY=LABEL (repeatable; `--rating none` clears them).
        #[arg(long)]
        rating: Vec<String>,
        /// Set a marker: LABEL=FRAME from the start of the composition (repeatable).
        #[arg(long)]
        marker: Vec<String>,
        /// Remove a marker by label (repeatable).
        #[arg(long)]
        remove_marker: Vec<String>,
        /// Leave the CPL and PKL unsigned.
        #[arg(long)]
        unsigned: bool,
        /// Copy the track files instead of hard-linking them.
        #[arg(long)]
        copy: bool,
    },
    /// Describe a project, DCP folder or MXF file.
    Info { path: PathBuf },
    /// Export a DCP to an MP4 (H.264 + AAC) or ProRes MOV screener.
    Export {
        dcp: PathBuf,
        /// Output file (.mp4 or .mov).
        #[arg(short, long)]
        output: PathBuf,
        /// `mp4` (default) or `prores`.
        #[arg(long, default_value = "mp4")]
        format: String,
        /// Half resolution (faster).
        #[arg(long)]
        half: bool,
        /// Do not burn subtitles into the picture.
        #[arg(long)]
        no_subtitles: bool,
        /// Which CPL to export (see `kdcp info`), default the first.
        #[arg(long, default_value_t = 0)]
        cpl: usize,
        /// A KDM for this player's certificate, for encrypted DCPs.
        #[arg(long)]
        kdm: Option<PathBuf>,
    },
    /// Make KDMs for an encrypted project (or a DKDM) for one or more screens.
    Kdm {
        /// The project whose encrypted DCP to unlock.
        #[arg(long, conflicts_with = "dkdm")]
        project: Option<PathBuf>,
        /// Make the KDMs from a DKDM file instead of a project.
        #[arg(long)]
        dkdm: Option<PathBuf>,
        /// Composition id (default: the newest encrypted one).
        #[arg(long)]
        cpl: Option<kdcp_core::Uuid>,
        /// A screen's certificate (PEM); repeat for several screens.
        #[arg(long = "cert")]
        certs: Vec<PathBuf>,
        /// A cinema in the cinemas database (all its screens, or --screen).
        #[arg(long)]
        cinema: Option<String>,
        #[arg(long, requires = "cinema")]
        screen: Option<String>,
        /// Valid from: 2026-10-09, 2026-10-09T12:00, ISO 8601, or +2d.
        #[arg(long, default_value = "+0h")]
        from: String,
        /// Valid until, same forms (e.g. +1w).
        #[arg(long)]
        to: String,
        /// mt1, mmt1, dci-any or dci-specific.
        #[arg(long, default_value = "mt1")]
        formulation: String,
        /// Disable forensic marking of the picture (modified-transitional formulations).
        #[arg(long)]
        no_forensic_picture: bool,
        #[arg(long)]
        no_forensic_audio: bool,
        /// A .xml file (one KDM) or a folder.
        #[arg(long, short)]
        output: Option<PathBuf>,
        /// File name template: {film} {cinema} {screen} {from} {to}.
        #[arg(long)]
        template: Option<String>,
        #[arg(long)]
        folder_per_cinema: bool,
        /// One zip per cinema.
        #[arg(long)]
        zip: bool,
    },
    /// Make a DKDM for the project's encrypted composition, for our own decryption certificate.
    Dkdm {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        cpl: Option<kdcp_core::Uuid>,
        #[arg(long, short)]
        output: PathBuf,
    },
    /// Headless queue: `kdcp batch run <project...>` makes each project in order.
    Batch {
        /// Only `run` for now.
        action: String,
        /// Project folders, or folders of projects.
        projects: Vec<PathBuf>,
        #[arg(long)]
        threads: Option<usize>,
    },
    /// Certificates: `init` (create), `show`, `export` the player certificate (for KDM makers).
    Certs {
        action: String,
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Editor,
    Player,
    Batch,
    Kdm,
}

impl From<ModeArg> for ModeId {
    fn from(m: ModeArg) -> ModeId {
        match m {
            ModeArg::Editor => ModeId::Editor,
            ModeArg::Player => ModeId::Player,
            ModeArg::Batch => ModeId::Batch,
            ModeArg::Kdm => ModeId::Kdm,
        }
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    kdcp_core::init_tracing(cli.verbose);
    match cli.command {
        None => shell::run(None, None),
        Some(Command::Gui { mode, path }) => shell::run(mode.map(Into::into), path),
        Some(Command::New {
            dir,
            name,
            template,
        }) => cli::new(&dir, &name, template.as_deref()),
        Some(Command::Add { project, media }) => cli::add(&project, &media),
        Some(Command::Set {
            project,
            assignments,
        }) => cli::set(&project, &assignments),
        Some(Command::Make {
            project,
            output,
            threads,
            force,
            no_verify,
        }) => cli::make(&project, output, threads, force, !no_verify),
        Some(Command::Verify {
            dcp,
            with,
            json,
            no_hash,
        }) => {
            if !cli::verify(&dcp, &with, json, !no_hash)? {
                std::process::exit(1);
            }
            Ok(())
        }
        Some(Command::Qc {
            dcp,
            cpl,
            kdm,
            json,
            html,
            no_hash,
            limit_mbps,
        }) => {
            if !cli::qc(
                &dcp,
                cpl,
                kdm.as_deref(),
                json,
                html.as_deref(),
                !no_hash,
                limit_mbps,
            )? {
                std::process::exit(1);
            }
            Ok(())
        }
        Some(Command::Edit {
            dcp,
            output,
            cpl,
            title,
            kind,
            rating,
            marker,
            remove_marker,
            unsigned,
            copy,
        }) => cli::edit(cli::EditArgs {
            dcp,
            output,
            cpl,
            title,
            kind,
            rating,
            marker,
            remove_marker,
            unsigned,
            copy,
        }),
        Some(Command::Merge {
            sources,
            output,
            title,
            unsigned,
            copy,
            force,
        }) => cli::merge(&sources, &output, title, unsigned, copy, force),
        Some(Command::Subs {
            input,
            output,
            standard,
            fps,
            language,
            title,
            size,
            fade_in,
            fade_out,
            offset,
        }) => cli::subs(cli::SubsArgs {
            input,
            output,
            standard,
            fps,
            language,
            title,
            size,
            fade_in,
            fade_out,
            offset,
        }),
        Some(Command::Info { path }) => cli::info(&path),
        Some(Command::Export {
            dcp,
            output,
            format,
            half,
            no_subtitles,
            cpl,
            kdm,
        }) => cli::export(
            &dcp,
            &output,
            &format,
            half,
            !no_subtitles,
            cpl,
            kdm.as_deref(),
        ),
        Some(Command::Kdm {
            project,
            dkdm,
            cpl,
            certs,
            cinema,
            screen,
            from,
            to,
            formulation,
            no_forensic_picture,
            no_forensic_audio,
            output,
            template,
            folder_per_cinema,
            zip,
        }) => cli::kdm(cli::KdmArgs {
            project,
            dkdm,
            cpl,
            certs,
            cinema,
            screen,
            from,
            to,
            formulation,
            no_forensic_picture,
            no_forensic_audio,
            output,
            template,
            folder_per_cinema,
            zip,
        }),
        Some(Command::Batch {
            action,
            projects,
            threads,
        }) => {
            if action != "run" {
                anyhow::bail!("unknown batch action {action:?} (run)");
            }
            if !cli::batch_run(&projects, threads)? {
                std::process::exit(1);
            }
            Ok(())
        }
        Some(Command::Dkdm {
            project,
            cpl,
            output,
        }) => cli::dkdm(&project, cpl, &output),
        Some(Command::Certs { action, output }) => cli::certs(&action, output.as_deref()),
    }
}

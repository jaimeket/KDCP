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
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Skip re-hashing the essence (fast).
        #[arg(long)]
        no_hash: bool,
    },
    /// Describe a project, DCP folder or MXF file.
    Info { path: PathBuf },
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
        Some(Command::Verify { dcp, json, no_hash }) => {
            if !cli::verify(&dcp, json, !no_hash)? {
                std::process::exit(1);
            }
            Ok(())
        }
        Some(Command::Info { path }) => cli::info(&path),
    }
}

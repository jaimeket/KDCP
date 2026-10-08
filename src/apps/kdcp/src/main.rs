//! KDCP: the single app. With no arguments it opens the GUI; with a subcommand it runs
//! headless as the CLI (plan §7.6).

mod shell;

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
        /// Mode to open in.
        #[arg(long, value_enum, default_value_t = ModeArg::Editor)]
        mode: ModeArg,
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
        None => shell::run(ModeId::Editor),
        Some(Command::Gui { mode }) => shell::run(mode.into()),
    }
}

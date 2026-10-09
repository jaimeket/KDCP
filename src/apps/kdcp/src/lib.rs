//! The KDCP app as a library: the CLI commands and the GUI shell (the `kdcp` binary is a thin
//! `main` over these; UI tests build the shell directly).

pub mod cli;
pub mod dialogs;
pub mod instance;
pub mod platform;
pub mod shell;

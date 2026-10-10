//! KDCP app shell pieces: brand theme tokens, logo rendering, the header bar and the
//! [`Mode`] trait that each app mode (Editor, Player, Batch, KDM) implements.

pub mod brand;
pub mod config;
pub mod files;
pub mod fonts;
pub mod header;
pub mod jobs;
pub mod mode;
pub mod theme;
pub mod widgets;

pub use mode::{AppContext, MenuCommand, Mode, ModeId, NavRequest};
pub use theme::Tokens;

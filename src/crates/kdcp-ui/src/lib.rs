//! KDCP app shell pieces: brand theme tokens, logo rendering, the header bar and the
//! [`Mode`] trait that each app mode (Editor, Player, Batch, KDM) implements.

pub mod brand;
pub mod header;
pub mod mode;
pub mod theme;

pub use mode::{AppContext, Mode, ModeId, NavRequest};
pub use theme::Tokens;

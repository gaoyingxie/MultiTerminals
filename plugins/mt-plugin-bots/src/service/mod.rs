//! `impl BotsService`, grouped by domain.
//!
//! `lib.rs` keeps the struct, its constructors, and the module-level API;
//! everything callable from `commands.rs` lives in one of these files so a
//! change to, say, item answers does not have to be found in a 4,500-line
//! `impl` block. Methods are inherent, so they are all the same type: the
//! split is about where to look, not about new abstractions.
//!
//! A method that was private in `lib.rs` is `pub(crate)` here — an inherent
//! method is only callable from the module that defines it otherwise.

mod core;
mod bots;
mod sessions;
mod items;
mod automations;
mod triggers;
mod delivery;
mod skills;
mod suggestions;
mod workspace;
mod tools;

pub(crate) use core::resolve_delivery_session;

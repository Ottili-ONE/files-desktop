//! Everything the sync engine does not do itself: the disk of this computer, what survives a restart, and the
//! server. [`run::Mirror`] puts them together.
//!
//! The disk part is written for Linux and macOS. Windows still uses the older engine of `ottili-files-core`.
#![cfg(unix)]

pub mod disk;
pub mod run;
pub mod server;
pub mod store;

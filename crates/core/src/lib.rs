//! Code shared by the LinuxCleaner app and its root helper.
//!
//! `safefs` does every filesystem change without following symlinks, so a
//! file swapped for a link between scanning and cleaning can't redirect a
//! delete somewhere else. `system` turns a high level action ("clean old
//! auth logs") into a list of concrete operations. `protocol` is the JSON
//! the app sends to the helper.

pub mod nonet;
pub mod protocol;
pub mod safefs;
pub mod system;
pub mod util;

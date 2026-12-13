//! Files for the Lathe extension API's `workspace` interface: reading,
//! finding, searching and editing files in the folders open in Lathe, and
//! telling extensions when watched files change.
//!
//! Every path must be inside a visible folder of a local project, must not
//! be private (`private_files`), and must not lead outside its folder
//! through `..` or a symlink.

mod edit;
mod paths;
mod read;
#[cfg(test)]
mod tests;
mod watch;

pub use edit::apply_edit;
pub use read::{find_files, read_file, search_text};
pub use watch::init;

//! Where the arrangement of Launchpad is kept, beside Lumen's settings.

use std::io;
use std::path::{Path, PathBuf};

use super::layout::Layout;

pub fn path() -> PathBuf {
    crate::config::path().with_file_name("launchpad.toml")
}

/// The saved arrangement, or an empty one when there is none yet. An error means a file is
/// there that could not be read or set aside, so nothing may be saved over it.
pub fn load(path: &Path) -> io::Result<Layout> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Layout::default()),
        Err(e) => return Err(e),
    };
    match toml::from_str(&text) {
        Ok(layout) => Ok(layout),
        Err(e) => {
            crate::warn!("Launchpad layout is damaged and is set aside: {e}");
            // Kept, so that saving the new one does not destroy what the user arranged.
            std::fs::rename(path, path.with_extension("toml.bad"))?;
            Ok(Layout::default())
        }
    }
}

/// Keeps a copy of the arrangement before it is rearranged.
pub fn back_up(path: &Path) -> io::Result<()> {
    std::fs::copy(path, path.with_extension("toml.old")).map(drop)
}

/// Sets the arrangement aside, so the next opening starts from the first-run order.
/// Nothing saved yet is not an error.
pub fn set_aside(path: &Path) -> io::Result<()> {
    match std::fs::rename(path, path.with_extension("toml.old")) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub fn save(path: &Path, layout: &Layout) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = toml::to_string_pretty(layout).map_err(io::Error::other)?;
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;

//! What a folder kept in the Dock holds, for its list.

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;

/// The newest first, as a Mac sorts Downloads by date added.
pub fn newest(folder: &Path, most: usize) -> std::io::Result<Vec<(String, PathBuf)>> {
    let mut found: Vec<(SystemTime, String, PathBuf)> = std::fs::read_dir(folder)?
        .filter_map(|e| {
            let e = e.ok()?;
            // Gone again between the listing and the question: left out.
            let data = e.metadata().ok()?;
            if data.file_attributes() & HIDDEN_OR_SYSTEM != 0 {
                return None;
            }
            Some((data.created().unwrap_or(SystemTime::UNIX_EPOCH), e.file_name().to_string_lossy().into_owned(), e.path()))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.truncate(most);
    Ok(found.into_iter().map(|(_, name, path)| (name, path)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_folder_is_cut_and_a_missing_one_is_an_error() {
        let dir = std::env::temp_dir().join(format!("lumen-stack-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..9 {
            std::fs::write(dir.join(format!("f{i:02}")), "").unwrap();
        }
        let listed = newest(&dir, 4);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(listed.unwrap().len(), 4);
        assert!(newest(&dir, 4).is_err());
    }
}

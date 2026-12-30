//! Things Windows is slow to give, kept on disk so the next start has them at once: the list of
//! installed apps and the pictures of their icons. Everything here can be deleted at any time.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::launcher::icons::Pixels;

/// An icon kept longer than this is asked for again: a Store app can change its icon with no
/// file of ours to tell by.
const ICON_LIFETIME: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// Width, height and the length of the app's name, four bytes each.
const HEADER: usize = 12;
const BYTES_PER_PIXEL: usize = 4;

pub fn dir() -> PathBuf {
    crate::log::dir().join("cache")
}

/// Writes the whole file or none of it.
pub fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

fn icon_path(dir: &Path, target: &str, px: i32) -> PathBuf {
    let mut h = DefaultHasher::new();
    target.hash(&mut h);
    dir.join("icons").join(format!("{:016x}-{px}.bin", h.finish()))
}

/// The kept icon of `target`, unless it is old or `target` is a file that has changed since.
pub fn load_icon(dir: &Path, target: &str, px: i32, now: SystemTime) -> Option<Pixels> {
    let path = icon_path(dir, target, px);
    let kept = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
    let changed = std::fs::metadata(target).and_then(|m| m.modified()).is_ok_and(|t| t > kept);
    if changed || now.duration_since(kept).is_ok_and(|age| age > ICON_LIFETIME) {
        return None;
    }
    decode_icon(&std::fs::read(path).ok()?, target)
}

pub fn store_icon(dir: &Path, target: &str, px: i32, icon: &Pixels) -> io::Result<()> {
    write(&icon_path(dir, target, px), &encode_icon(target, icon))
}

fn encode_icon(target: &str, icon: &Pixels) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + target.len() + icon.data.len());
    for n in [icon.w, icon.h, target.len() as u32] {
        out.extend_from_slice(&n.to_le_bytes());
    }
    out.extend_from_slice(target.as_bytes());
    out.extend_from_slice(&icon.data);
    out
}

/// None for a cut off file, or one that is another app's (two names can share a file name).
fn decode_icon(bytes: &[u8], target: &str) -> Option<Pixels> {
    let number = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let (w, h, name) = (number(0)?, number(4)?, number(8)? as usize);
    let rest = bytes.get(HEADER..)?;
    if rest.get(..name)? != target.as_bytes() {
        return None;
    }
    let data = &rest[name..];
    let size = (w as usize).checked_mul(h as usize)?.checked_mul(BYTES_PER_PIXEL)?;
    (size > 0 && data.len() == size).then(|| Pixels { w, h, data: data.to_vec() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn icon() -> Pixels {
        Pixels { w: 2, h: 1, data: vec![1, 2, 3, 4, 5, 6, 7, 8] }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lumen-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_kept_icon_comes_back_as_it_was() {
        let dir = scratch("back");
        store_icon(&dir, "shell:AppsFolder\\x", 2, &icon()).unwrap();
        let got = load_icon(&dir, "shell:AppsFolder\\x", 2, SystemTime::now()).unwrap();
        assert_eq!((got.w, got.h, got.data), (2, 1, icon().data));
        assert!(load_icon(&dir, "shell:AppsFolder\\x", 3, SystemTime::now()).is_none(), "another size");
        assert!(load_icon(&dir, "shell:AppsFolder\\y", 2, SystemTime::now()).is_none(), "another app");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_old_icon_or_one_of_a_changed_file_is_asked_for_again() {
        let dir = scratch("old");
        store_icon(&dir, "shell:AppsFolder\\x", 2, &icon()).unwrap();
        let later = SystemTime::now() + ICON_LIFETIME + Duration::from_secs(60);
        assert!(load_icon(&dir, "shell:AppsFolder\\x", 2, later).is_none());

        let app = dir.join("app.lnk");
        std::fs::write(&app, "a").unwrap();
        let target = app.display().to_string();
        store_icon(&dir, &target, 2, &icon()).unwrap();
        assert!(load_icon(&dir, &target, 2, SystemTime::now()).is_some());
        let newer = SystemTime::now() + Duration::from_secs(60);
        std::fs::File::options().write(true).open(&app).unwrap().set_modified(newer).unwrap();
        assert!(load_icon(&dir, &target, 2, SystemTime::now()).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_cut_off_file_is_no_icon() {
        let whole = encode_icon("a", &icon());
        for end in [0, 5, HEADER, whole.len() - 1] {
            assert!(decode_icon(&whole[..end], "a").is_none());
        }
        assert!(decode_icon(&whole, "a").is_some());
    }
}

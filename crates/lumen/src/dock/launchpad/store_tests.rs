use super::*;
use crate::dock::launchpad::layout::{Page, Slot};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lumen-launchpad-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir.join("launchpad.toml")
}

#[test]
fn what_is_saved_comes_back() {
    let path = scratch("roundtrip");
    let layout = Layout {
        hidden: vec!["gone".into()],
        pages: vec![Page { slots: vec![Slot::App("a".into()), Slot::Folder { name: "Tools".into(), apps: vec!["b".into(), "c".into()] }] }],
        ..Layout::default()
    };
    save(&path, &layout).unwrap();
    assert_eq!(load(&path).unwrap(), layout);
}

#[test]
fn nothing_saved_is_an_empty_layout() {
    assert_eq!(load(&scratch("missing")).unwrap(), Layout::default());
}

#[test]
fn a_damaged_file_is_set_aside() {
    let path = scratch("damaged");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "pages = 3").unwrap();
    assert_eq!(load(&path).unwrap(), Layout::default());
    assert!(path.with_extension("toml.bad").exists());
}

#[test]
fn a_file_that_cannot_be_read_is_not_taken_for_an_empty_one() {
    let path = scratch("unreadable");
    // A folder where the file should be: it exists, and reading it fails.
    std::fs::create_dir_all(&path).unwrap();
    assert!(load(&path).is_err());
}

#[test]
fn setting_aside_keeps_a_copy_and_leaves_nothing_to_load() {
    let dir = std::env::temp_dir().join(format!("lumen-lp-aside-{}", std::process::id()));
    let path = dir.join("launchpad.toml");
    set_aside(&path).expect("nothing to set aside");
    save(&path, &Layout { fresh: vec!["a".into()], ..Layout::default() }).unwrap();
    set_aside(&path).unwrap();
    assert_eq!(load(&path).unwrap(), Layout::default());
    assert!(path.with_extension("toml.old").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

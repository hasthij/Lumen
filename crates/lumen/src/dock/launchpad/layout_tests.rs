use super::*;
use crate::dock::launchpad::kinds::Kind;

fn found(names: &[&str]) -> Vec<Found> {
    names.iter().map(|n| Found { id: n.to_lowercase(), name: (*n).to_string(), kind: Kind::Other }).collect()
}

fn app(id: &str) -> Slot {
    Slot::App(id.into())
}

fn pages(layout: &[&[&str]]) -> Layout {
    Layout { hidden: Vec::new(), pages: layout.iter().map(|p| Page { slots: p.iter().map(|a| app(a)).collect() }).collect(), ..Layout::default() }
}

fn at(page: usize, slot: usize) -> Pos {
    Pos { page, slot }
}

#[test]
fn first_run_orders_from_a_to_z_and_groups_tools() {
    let apps = found(&["Zed", "Task Manager", "notepad", "Command Prompt", "Anki", " File Explorer"]);
    let layout = Layout::first_run(&apps, 4);
    let tools = Slot::Folder { name: "Utilities".into(), apps: vec!["command prompt".into(), "task manager".into()] };
    assert_eq!(layout.pages[0].slots, vec![app("anki"), app(" file explorer"), app("notepad"), tools]);
    assert_eq!(layout.pages[1].slots, vec![app("zed")]);
}

#[test]
fn reconcile_keeps_order_drops_gone_apps_and_appends_new_ones() {
    let mut layout = pages(&[&["c", "a"], &["b"]]);
    assert!(layout.reconcile(&found(&["a", "b", "d"]), 2));
    assert_eq!(layout.pages, pages(&[&["a"], &["b", "d"]]).pages);
    assert_eq!(layout.fresh, ["d"]);
    assert!(!layout.reconcile(&found(&["a", "b", "d"]), 2));
}

#[test]
fn an_empty_scan_changes_nothing() {
    let mut layout = pages(&[&["a"]]);
    assert!(!layout.reconcile(&[], 4));
    assert_eq!(layout, pages(&[&["a"]]));
}

#[test]
fn a_folder_left_with_one_app_dissolves() {
    let mut layout = pages(&[&["a", "b"]]);
    layout.merge(at(0, 0), at(0, 1)).unwrap();
    layout.reconcile(&found(&["a"]), 4);
    assert_eq!(layout.pages, pages(&[&["a"]]).pages);
}

#[test]
fn merge_makes_a_folder_and_reports_its_new_place() {
    let mut layout = pages(&[&["a", "b", "c"]]);
    assert_eq!(layout.merge(at(0, 0), at(0, 2)), Some(at(0, 1)));
    assert_eq!(layout.pages[0].slots, vec![app("b"), Slot::Folder { name: NEW_FOLDER.into(), apps: vec!["c".into(), "a".into()] }]);
    assert_eq!(layout.merge(at(0, 1), at(0, 0)), None, "a folder cannot go into another icon");
}

#[test]
fn moving_into_a_full_page_pushes_the_last_icon_on() {
    let mut layout = pages(&[&["a", "b"], &["c"]]);
    assert_eq!(layout.move_slot(at(1, 0), at(0, 0), 2), Some(at(0, 0)));
    layout.tidy(2);
    assert_eq!(layout, pages(&[&["c", "a"], &["b"]]));
}

#[test]
fn dragging_past_the_last_page_starts_a_new_one() {
    let mut layout = pages(&[&["a", "b"]]);
    assert_eq!(layout.move_slot(at(0, 0), at(1, 0), 4), Some(at(1, 0)));
    assert_eq!(layout, pages(&[&["b"], &["a"]]));
}

#[test]
fn an_app_can_leave_a_folder() {
    let mut layout = pages(&[&["a", "b", "c"]]);
    let folder = layout.merge(at(0, 1), at(0, 0)).unwrap();
    assert_eq!(layout.take_out(folder, 0, at(0, 2), 4), Some(at(0, 2)));
    layout.tidy(4);
    assert_eq!(layout, pages(&[&["b", "c", "a"]]));
}

#[test]
fn hidden_apps_stay_hidden() {
    let mut layout = pages(&[&["a", "b"]]);
    layout.hide("a", 4);
    layout.reconcile(&found(&["a", "b"]), 4);
    assert_eq!(layout.pages, pages(&[&["b"]]).pages);
    assert_eq!(layout.hidden, vec!["a".to_string()]);
}

#[test]
fn rename_ignores_an_empty_name() {
    let mut layout = pages(&[&["a", "b"]]);
    let folder = layout.merge(at(0, 1), at(0, 0)).unwrap();
    layout.rename(folder, "  Games ");
    layout.rename(folder, "   ");
    assert!(matches!(layout.get(folder), Some(Slot::Folder { name, .. }) if name == "Games"));
}

#[test]
fn search_ranks_name_starts_before_word_starts_before_the_rest() {
    let apps = found(&["Snipping Tool", "Tool Box", "Stool"]);
    assert_eq!(search(&apps, "tool"), vec!["tool box", "snipping tool", "stool"]);
    assert!(search(&apps, "  ").is_empty());
}

#[test]
fn uninstallers_and_manuals_are_clutter() {
    assert!(is_clutter("Uninstall Foo", None));
    assert!(is_clutter("Foo Help", Some("C:\\foo\\help.CHM")));
    assert!(!is_clutter("Foo", Some("C:\\foo\\foo.exe")));
}

#[test]
fn a_returned_app_gets_its_place_back_within_a_day() {
    let mut layout = Layout::first_run(&found(&["a", "b", "c"]), 4);
    let before = layout.pages.clone();
    assert!(layout.reconcile_at(&found(&["a", "c"]), 4, 100));
    assert!(layout.reconcile_at(&found(&["a", "b", "c"]), 4, 200));
    assert_eq!(layout.pages, before);
    assert!(layout.fresh.is_empty() && layout.gone.is_empty());
}

#[test]
fn a_late_return_counts_as_new_until_opened() {
    let mut layout = Layout::first_run(&found(&["a", "b", "c"]), 4);
    layout.reconcile_at(&found(&["a", "c"]), 4, 100);
    layout.reconcile_at(&found(&["a", "b", "c"]), 4, 100 + RECALL_SECS + 1);
    assert_eq!(layout.pages[0].slots.last(), Some(&Slot::App("b".into())));
    assert!(layout.seen("b"));
    assert!(!layout.seen("b"));
}

#[test]
fn a_deleted_folder_leaves_its_apps_in_its_place_and_spills_what_does_not_fit() {
    let folder = Slot::Folder { name: "F".into(), apps: vec!["b".into(), "c".into()] };
    let slots = vec![Slot::App("a".into()), folder, Slot::App("d".into())];
    let mut layout = Layout { pages: vec![Page { slots }], ..Layout::default() };
    assert!(layout.dissolve(Pos { page: 0, slot: 1 }, 3));
    let ids = |ids: &[&str]| ids.iter().map(|i| Slot::App((*i).into())).collect::<Vec<_>>();
    assert_eq!(layout.pages[0].slots, ids(&["a", "b", "c"]));
    assert_eq!(layout.pages[1].slots, ids(&["d"]));
}

#[test]
fn a_folder_takes_its_place_by_its_own_name() {
    let mut apps = found(&["Anki", "Dfrgui", "Magnifier", "Terminal", "Excel"]);
    apps.iter_mut().filter(|a| a.name == "Dfrgui" || a.name == "Magnifier").for_each(|a| a.kind = Kind::System);
    let layout = Layout::first_run(&apps, 10);
    let system = Slot::Folder { name: "System".into(), apps: vec!["dfrgui".into(), "magnifier".into()] };
    assert_eq!(layout.pages[0].slots, vec![app("anki"), app("excel"), system, app("terminal")]);
}

#[test]
fn an_older_order_is_sorted_again() {
    let mut layout = pages(&[&["b", "a"]]);
    layout.order = ORDER - 1;
    assert!(layout.is_unsorted());
    layout.sort_by_name(&found(&["a", "b"]), 4);
    assert_eq!(layout.pages[0].slots, vec![app("a"), app("b")]);
    assert!(!layout.is_unsorted());
}

#[test]
fn a_second_system_folder_is_numbered_and_sorting_again_replaces_both() {
    let mut apps = found(&["A", "B", "C", "D"]);
    apps.iter_mut().for_each(|a| a.kind = Kind::System);
    let names = |l: &Layout| -> Vec<String> {
        let slots = l.pages.iter().flat_map(|p| &p.slots);
        slots.filter_map(|s| match s { Slot::Folder { name, .. } => Some(name.clone()), Slot::App(_) => None }).collect()
    };
    let mut layout = Layout::first_run(&apps, 2);
    assert_eq!(names(&layout), ["System", "System 2"]);
    layout.sort_by_name(&apps, 2);
    assert_eq!(names(&layout), ["System", "System 2"]);
}

#[test]
fn sorting_keeps_hidden_apps_and_the_users_folders() {
    let mut layout = pages(&[&["c", "b", "a", "d"]]);
    layout.merge(at(0, 0), at(0, 1)).unwrap();
    layout.hidden.push("d".into());
    assert!(layout.is_unsorted());
    layout.sort_by_name(&found(&["a", "b", "c", "d"]), 10);
    let mine = Slot::Folder { name: NEW_FOLDER.into(), apps: vec!["b".into(), "c".into()] };
    assert_eq!(layout.pages[0].slots, vec![app("a"), mine]);
    assert_eq!(layout.hidden, ["d"]);
    assert!(!layout.is_unsorted());
}

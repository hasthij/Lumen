use super::super::layout::Page;
use super::*;
use crate::dock::launchpad::kinds::Kind;

fn geo() -> Geo {
    Geo::new(1920.0, 1080.0, 1.0)
}

fn board(ids: &[&str]) -> Board {
    let apps: Vec<Found> = ids.iter().map(|i| Found { id: (*i).into(), name: (*i).into(), kind: Kind::Other }).collect();
    let layout = Layout { hidden: Vec::new(), pages: vec![Page { slots: ids.iter().map(|i| Slot::App((*i).into())).collect() }], ..Layout::default() };
    Board::new(layout, apps)
}

fn center(i: usize) -> (f32, f32) {
    let r = geo().icon_in(geo().cell(i));
    (r.x + r.w / 2.0, r.y + r.h / 2.0)
}

fn click(b: &mut Board, x: f32, y: f32) -> Outcome {
    b.down(&geo(), x, y, 0);
    b.up(&geo(), x, y)
}

fn ids(b: &Board) -> Vec<Slot> {
    b.shown()
}

fn app(id: &str) -> Slot {
    Slot::App(id.into())
}

#[test]
fn a_click_launches_and_a_click_on_nothing_closes() {
    let mut b = board(&["a", "b"]);
    let (x, y) = center(1);
    assert_eq!(click(&mut b, x, y), Outcome::Launch("b".into()));
    assert_eq!(click(&mut b, 5.0, 1000.0), Outcome::Close);
}

#[test]
fn dropping_one_app_on_another_makes_a_folder_that_opens() {
    let mut b = board(&["a", "b"]);
    let (from, to) = (center(0), center(1));
    b.down(&geo(), from.0, from.1, 0);
    b.moved(&geo(), to.0, to.1, 10);
    b.up(&geo(), to.0, to.1);
    assert_eq!(ids(&b), vec![Slot::Folder { name: "Folder".into(), apps: vec!["b".into(), "a".into()] }]);
    let folder = center(0);
    assert_eq!(click(&mut b, folder.0, folder.1), Outcome::None);
    assert_eq!(ids(&b), vec![app("b"), app("a")]);
    assert_eq!(b.key(Key::Escape), Outcome::None, "escape closes the folder first");
    assert_eq!(b.key(Key::Escape), Outcome::Close);
}

#[test]
fn others_make_way_only_after_the_held_icon_waits() {
    let mut b = board(&["a", "b", "c"]);
    let from = center(0);
    let cell = geo().cell(2);
    let (x, y) = (cell.x + 2.0, cell.y + cell.h / 2.0);
    b.down(&geo(), from.0, from.1, 0);
    b.moved(&geo(), x, y, 10);
    assert_eq!(ids(&b)[0], app("a"));
    b.tick(&geo(), 10 + REFLOW_MS);
    assert_eq!(ids(&b), vec![app("b"), app("c"), app("a")]);
    b.up(&geo(), x, y);
    assert!(b.dirty);
}

#[test]
fn holding_at_the_side_takes_the_icon_to_a_new_page() {
    let mut b = board(&["a", "b"]);
    let from = center(0);
    b.down(&geo(), from.0, from.1, 0);
    b.moved(&geo(), 1915.0, 500.0, 10);
    b.tick(&geo(), 10 + EDGE_MS);
    assert_eq!(b.page, 1);
    b.up(&geo(), 1915.0, 500.0);
    assert_eq!(b.layout.pages.len(), 2);
    assert_eq!(ids(&b), vec![app("a")]);
}

#[test]
fn a_long_press_wiggles_without_launching() {
    let mut b = board(&["a"]);
    let (x, y) = center(0);
    b.down(&geo(), x, y, 0);
    b.tick(&geo(), LONG_PRESS_MS);
    assert!(b.wiggle);
    assert_eq!(b.up(&geo(), x, y), Outcome::None);
    let badge = geo().badge_in(geo().cell(0));
    assert_eq!(click(&mut b, badge.x + 2.0, badge.y + 2.0), Outcome::Uninstall("a".into()));
}

#[test]
fn typing_searches_and_enter_opens_the_first_result() {
    let mut b = board(&["paint", "notepad"]);
    for c in "note".chars() {
        b.key(Key::Char(c));
    }
    assert_eq!(ids(&b), vec![app("notepad")]);
    assert_eq!(b.key(Key::Enter), Outcome::Launch("notepad".into()));
    b.key(Key::Escape);
    assert_eq!(ids(&b).len(), 2);
}

#[test]
fn arrows_select_and_enter_opens() {
    let mut b = board(&["a", "b"]);
    b.key(Key::Right);
    b.key(Key::Right);
    b.key(Key::Right);
    assert_eq!(b.key(Key::Enter), Outcome::Launch("b".into()));
}

#[test]
fn a_folder_can_be_renamed() {
    let mut b = board(&["a", "b"]);
    b.layout.merge(Pos { page: 0, slot: 1 }, Pos { page: 0, slot: 0 });
    b.folder = Some(Pos { page: 0, slot: 0 });
    let title = geo().title(2);
    click(&mut b, title.x + 4.0, title.y + 4.0);
    b.key(Key::Backspace);
    b.key(Key::Char('!'));
    b.key(Key::Enter);
    assert_eq!(b.folder_name(), Some("Folde!"));
}

#[test]
fn an_interrupted_drag_puts_the_icon_back_and_a_typed_name_is_kept() {
    let mut b = board(&["a", "b", "c"]);
    let (from, to) = (center(0), center(2));
    b.down(&geo(), from.0, from.1, 0);
    b.moved(&geo(), to.0, to.1, 10);
    b.interrupt();
    assert!(b.drag.is_none());
    assert_eq!(ids(&b), vec![app("a"), app("b"), app("c")]);

    b.layout.pages[0].slots = vec![Slot::Folder { name: "Folder".into(), apps: vec!["a".into(), "b".into()] }];
    b.folder = Some(Pos { page: 0, slot: 0 });
    b.renaming = Some("Games".into());
    b.interrupt();
    assert_eq!(b.folder_name(), Some("Games"));
    assert!(b.dirty);
}

#[test]
fn an_open_folder_is_found_again_after_a_new_scan() {
    let mut b = board(&["a", "b", "c"]);
    b.layout.pages[0].slots = vec![app("a"), Slot::Folder { name: "Tools".into(), apps: vec!["b".into(), "c".into()] }];
    b.folder = Some(Pos { page: 0, slot: 1 });
    // "a" was uninstalled, so the folder moves up a place.
    let left = ["b", "c"].map(|i| Found { id: i.into(), name: i.into(), kind: Kind::Other }).to_vec();
    b.refresh(left);
    assert_eq!(b.folder_name(), Some("Tools"));
}

#[test]
fn swiping_empty_space_turns_the_page_and_does_not_close() {
    let ids: Vec<String> = (0..40).map(|i| format!("a{i:02}")).collect();
    let mut b = board(&ids.iter().map(String::as_str).collect::<Vec<_>>());
    let g = geo();
    b.down(&g, 30.0, 500.0, 0);
    b.moved(&g, 500.0, 500.0, 10);
    assert_eq!(b.swiped(), Some(470.0 * RUBBER));
    assert_eq!(b.up(&g, 500.0, 500.0), Outcome::None);
    assert_eq!(b.page, 0);
    b.down(&g, 1900.0, 500.0, 20);
    b.moved(&g, 1400.0, 500.0, 30);
    assert_eq!(b.up(&g, 1400.0, 500.0), Outcome::None);
    assert_eq!(b.page, 1);
}

#[test]
fn alt_wiggles_only_while_held() {
    let mut b = board(&["a"]);
    b.key(Key::Option(true));
    assert!(b.wiggle);
    b.key(Key::Option(false));
    assert!(!b.wiggle);
}

#[test]
fn a_smaller_grid_spills_onto_new_pages() {
    let apps = ["a", "b", "c", "d", "e"].map(|id| Found { id: id.into(), name: id.into(), kind: Kind::Other });
    let b = Board::with_grid(Layout::default(), apps.to_vec(), 2, 2);
    assert_eq!(b.pages(), 2);
    assert!(b.dirty);
}

/// A board of `a`, `b`, `c` with the first two already in a folder.
fn board_with_folder() -> Board {
    let mut b = board(&["a", "b", "c"]);
    b.layout.merge(Pos { page: 0, slot: 1 }, Pos { page: 0, slot: 0 });
    b
}

#[test]
fn the_badge_on_a_wiggling_folder_deletes_it_and_keeps_its_apps() {
    let mut b = board_with_folder();
    b.wiggle = true;
    let badge = geo().badge_in(geo().cell(0));
    assert_eq!(click(&mut b, badge.x + badge.w / 2.0, badge.y + badge.h / 2.0), Outcome::None);
    assert_eq!(ids(&b), vec![app("a"), app("b"), app("c")]);
}

#[test]
fn deleting_an_app_place_does_nothing() {
    let mut b = board_with_folder();
    let before = ids(&b);
    b.delete_folder(1);
    assert_eq!(ids(&b), before);
}

#[test]
fn renaming_from_the_menu_opens_the_folder_and_takes_typing() {
    let mut b = board_with_folder();
    b.rename_folder(0);
    b.key(Key::Char('s'));
    let title = geo().title(2);
    click(&mut b, title.x + 4.0, title.y + 4.0);
    b.key(Key::Enter);
    assert_eq!(b.folder_name(), Some("Folders"));
}

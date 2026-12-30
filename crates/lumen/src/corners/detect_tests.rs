use super::*;

fn screen(left: i32, top: i32, primary: bool) -> Screen {
    Screen { area: Area { left, top, right: left + 1920, bottom: top + 1080 }, primary }
}

fn one() -> Vec<Zone> {
    zones(&[screen(0, 0, true)], "outer", 4, |_| true)
}

fn corners_of(zones: &[Zone]) -> Vec<(i32, Corner)> {
    zones.iter().map(|z| (z.area.left, z.corner)).collect()
}

#[test]
fn a_zone_reaches_the_last_pixel_of_the_screen() {
    let all = one();
    assert_eq!(all.len(), 4);
    assert!(all[3].area.holds(1919, 1079) && all[0].area.holds(0, 0));
    assert!(!all[0].area.holds(4, 0));
}

#[test]
fn only_wanted_corners_have_zones() {
    let zones = zones(&[screen(0, 0, true)], "outer", 4, |c| c == Corner::BottomLeft);
    assert_eq!(corners_of(&zones), [(0, Corner::BottomLeft)]);
}

#[test]
fn outer_leaves_out_the_corners_two_screens_share() {
    let screens = [screen(0, 0, true), screen(1920, 0, false)];
    let outer = zones(&screens, "outer", 4, |_| true);
    assert_eq!(corners_of(&outer), [(0, Corner::TopLeft), (0, Corner::BottomLeft), (3836, Corner::TopRight), (3836, Corner::BottomRight)]);
    assert_eq!(zones(&screens, "each", 4, |_| true).len(), 8);
    assert!(zones(&screens, "primary", 4, |_| true).iter().all(|z| z.area.right <= 1920));
}

#[test]
fn a_corner_acts_once_after_resting_there() {
    let zones = one();
    let mut d = Detector::default();
    assert_eq!(d.moved(500, 500, &zones), Step::Nothing);
    assert_eq!(d.moved(0, 0, &zones), Step::Arm(zones[0]));
    assert_eq!(d.moved(1, 1, &zones), Step::Nothing);
    assert_eq!(d.dwelled(1, 1), Some(zones[0]));
    assert_eq!(d.moved(0, 0, &zones), Step::Nothing);
    assert_eq!(d.dwelled(0, 0), None);
}

#[test]
fn it_takes_a_real_departure_to_act_again() {
    let zones = one();
    let mut d = Detector::default();
    d.moved(500, 500, &zones);
    d.moved(0, 0, &zones);
    d.dwelled(0, 0);
    // A jitter just outside is not a departure.
    d.moved(10, 10, &zones);
    assert_eq!(d.moved(0, 0, &zones), Step::Nothing);
    d.moved(100, 100, &zones);
    assert_eq!(d.moved(0, 0, &zones), Step::Arm(zones[0]));
}

#[test]
fn leaving_early_calls_it_off() {
    let zones = one();
    let mut d = Detector::default();
    d.moved(500, 500, &zones);
    d.moved(0, 0, &zones);
    assert_eq!(d.moved(50, 50, &zones), Step::Disarm);
    assert_eq!(d.dwelled(50, 50), None);
}

#[test]
fn a_mouse_already_in_a_corner_sets_nothing_off() {
    let zones = one();
    let mut d = Detector::default();
    assert_eq!(d.moved(0, 0, &zones), Step::Nothing);
    assert_eq!(d.dwelled(0, 0), None);
}

#[test]
fn a_click_in_the_corner_calls_it_off_until_the_mouse_leaves() {
    let zones = zones(&[Screen { area: Area { left: 0, top: 0, right: 1920, bottom: 1080 }, primary: true }], "each", 4, |_| true);
    let mut d = Detector::default();
    d.moved(500, 500, &zones);
    assert!(matches!(d.moved(0, 0, &zones), Step::Arm(_)));
    assert_eq!(d.pressed(), Step::Disarm);
    assert_eq!(d.moved(1, 1, &zones), Step::Nothing);
    assert_eq!(d.dwelled(1, 1), None);
}

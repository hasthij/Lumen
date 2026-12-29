//! The Dock from the keyboard: Ctrl+Alt+F3 goes to it, the arrows move along it.

use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_DOWN, VK_ESCAPE, VK_F3, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::geo::Edge;
use super::items::Kind;
use super::stage::Stage;
use super::window;

const FOCUS: usize = 1;
/// The arrows are taken from every other program while the Dock has them, so not for long.
const IDLE_MS: u32 = 8000;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Press {
    Back,
    On,
    Menu,
    Open,
    Leave,
}

/// Registered while the Dock has the keyboard. The id is the place in this list after `FOCUS`.
const KEYS: [u16; 6] = [VK_LEFT.0, VK_RIGHT.0, VK_UP.0, VK_DOWN.0, VK_RETURN.0, VK_ESCAPE.0];

fn meaning(id: usize, edge: Edge) -> Option<Press> {
    let code = *KEYS.get(id.checked_sub(FOCUS + 1)?)?;
    // Along the Dock moves; away from its edge opens the menu.
    let (back, on, menu) = match edge {
        Edge::Bottom => (VK_LEFT, VK_RIGHT, VK_UP),
        Edge::Left => (VK_UP, VK_DOWN, VK_RIGHT),
        Edge::Right => (VK_UP, VK_DOWN, VK_LEFT),
    };
    match code {
        c if c == back.0 => Some(Press::Back),
        c if c == on.0 => Some(Press::On),
        c if c == menu.0 => Some(Press::Menu),
        c if c == VK_RETURN.0 => Some(Press::Open),
        c if c == VK_ESCAPE.0 => Some(Press::Leave),
        _ => None,
    }
}

/// The next place that can be chosen, going round at the ends.
fn next(usable: &[bool], from: usize, on: bool) -> Option<usize> {
    let n = usable.len();
    (1..=n).map(|step| (from + if on { step } else { n - step }) % n).find(|&i| usable[i])
}

/// The one hotkey that is always there.
pub fn listen(input: windows::Win32::Foundation::HWND) {
    if let Err(e) = unsafe { RegisterHotKey(input, FOCUS as i32, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_F3.0.into()) } {
        crate::warn!("Ctrl+Alt+F3 is taken; the Dock cannot be reached from the keyboard: {e}");
    }
}

impl Stage {
    pub fn hotkey(&mut self, id: usize) {
        if id == FOCUS {
            return match self.focus {
                Some(_) => self.leave_keyboard(),
                None => self.take_keyboard(),
            };
        }
        let Some(press) = meaning(id, self.geo.edge) else { return };
        // The item may have closed since it was chosen: give the keys back.
        let Some(at) = self.focus.as_ref().and_then(|k| self.index_of(k)) else { return self.leave_keyboard() };
        match press {
            Press::Back | Press::On => {
                if let Some(i) = next(&self.usable(), at, press == Press::On) {
                    self.focus = Some(self.items[i].entry.key.clone());
                    self.keep_keyboard();
                }
            }
            Press::Leave => self.leave_keyboard(),
            Press::Open | Press::Menu => {
                let Some(key) = self.focus.clone() else { return };
                self.leave_keyboard();
                if press == Press::Open {
                    self.click(&key, false);
                } else {
                    self.open_menu(&key);
                }
            }
        }
    }

    fn usable(&self) -> Vec<bool> {
        self.items.iter().map(|i| !i.leaving && i.entry.kind != Kind::Separator).collect()
    }

    fn take_keyboard(&mut self) {
        let Some(first) = self.usable().iter().position(|&u| u) else { return };
        self.focus = Some(self.items[first].entry.key.clone());
        let none = HOT_KEY_MODIFIERS(0);
        for (id, code) in (FOCUS as i32 + 1..).zip(KEYS) {
            if let Err(e) = unsafe { RegisterHotKey(self.input, id, none, code.into()) } {
                crate::warn!("the Dock will not hear key {code:#x}: {e}");
            }
        }
        self.keep_keyboard();
    }

    fn keep_keyboard(&mut self) {
        unsafe {
            SetTimer(self.input, window::TIMER_KEYBOARD, IDLE_MS, None);
        }
        self.wake();
    }

    pub fn leave_keyboard(&mut self) {
        if self.focus.take().is_none() {
            return;
        }
        unsafe {
            // Each fails only when setting it up did, which was already reported.
            let _ = KillTimer(self.input, window::TIMER_KEYBOARD);
            for (id, _) in (FOCUS as i32 + 1..).zip(KEYS) {
                let _ = UnregisterHotKey(self.input, id);
            }
        }
        self.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arrows_follow_the_edge_the_dock_is_on() {
        assert_eq!((meaning(2, Edge::Bottom), meaning(3, Edge::Bottom), meaning(4, Edge::Bottom)), (Some(Press::Back), Some(Press::On), Some(Press::Menu)));
        assert_eq!((meaning(4, Edge::Left), meaning(5, Edge::Left), meaning(3, Edge::Left), meaning(2, Edge::Right)), (Some(Press::Back), Some(Press::On), Some(Press::Menu), Some(Press::Menu)));
        assert_eq!((meaning(6, Edge::Left), meaning(7, Edge::Right), meaning(FOCUS, Edge::Bottom), meaning(8, Edge::Bottom)), (Some(Press::Open), Some(Press::Leave), None, None));
    }

    #[test]
    fn moving_passes_over_separators_and_goes_round() {
        let usable = [true, false, true];
        assert_eq!((next(&usable, 0, true), next(&usable, 2, true), next(&usable, 0, false)), (Some(2), Some(0), Some(2)));
        assert_eq!(next(&[false], 0, true), None);
    }
}

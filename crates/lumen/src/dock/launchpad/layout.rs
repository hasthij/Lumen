//! What Launchpad shows and in which order: pages of apps and folders.

use serde::{Deserialize, Serialize};

use super::kinds::Kind;
use std::collections::{HashMap, HashSet};

/// Name a folder gets when two apps are dropped together.
pub const NEW_FOLDER: &str = "Folder";
const UTILITIES: &str = "Utilities";
/// The folder for the rest of what came with Windows.
const SYSTEM: &str = "System";
/// The nth system folder, told apart by number after the first.
fn system_folder(n: usize) -> String {
    match n {
        0 => SYSTEM.into(),
        _ => format!("{SYSTEM} {}", n + 1),
    }
}

fn is_system_folder(name: &str) -> bool {
    name.strip_prefix(SYSTEM).is_some_and(|rest| rest.is_empty() || rest.trim_start().parse::<usize>().is_ok())
}

/// An app that disappeared gets its old place back for this long: updates reinstall apps.
const RECALL_SECS: u64 = 24 * 60 * 60;
/// Raised when the order of a new arrangement changes, so that saved ones are sorted again once.
const ORDER: u8 = 2;

/// System tools that a new layout groups into one folder.
const UTILITY_APPS: [&str; 12] = [
    "Command Prompt",
    "Windows PowerShell",
    "Task Manager",
    "Control Panel",
    "Registry Editor",
    "Services",
    "Event Viewer",
    "Disk Cleanup",
    "Resource Monitor",
    "System Information",
    "Character Map",
    "Run",
];

const CLUTTER_WORDS: [&str; 6] = ["uninstall", "readme", "documentation", "website", "license", "release notes"];
const CLUTTER_EXTENSIONS: [&str; 6] = ["url", "chm", "txt", "htm", "html", "pdf"];

/// One icon on a page.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub enum Slot {
    App(String),
    Folder { name: String, apps: Vec<String> },
}

#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Page {
    pub slots: Vec<Slot>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pos {
    pub page: usize,
    pub slot: usize,
}

/// An installed app, as the layout needs to know it.
#[derive(Clone, PartialEq, Debug)]
pub struct Found {
    pub id: String,
    pub name: String,
    pub kind: Kind,
}

#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Layout {
    /// The order this was arranged in; anything below [`ORDER`] is sorted again once.
    pub order: u8,
    /// Apps the user removed from Launchpad.
    pub hidden: Vec<String>,
    pub pages: Vec<Page>,
    /// Apps installed since the first run that were not opened yet.
    pub fresh: Vec<String>,
    pub gone: Vec<Gone>,
}

/// Where an app that is no longer installed used to sit.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Gone {
    pub id: String,
    pub page: usize,
    pub slot: usize,
    pub folder: Option<String>,
    pub at: u64,
}

fn now_secs() -> u64 {
    // A clock before 1970 only makes old places expire early.
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Start menu entries that are not apps: uninstallers, manuals, web links.
pub fn is_clutter(name: &str, target: Option<&str>) -> bool {
    let name = name.to_lowercase();
    if CLUTTER_WORDS.iter().any(|w| name.contains(w)) {
        return true;
    }
    target
        .and_then(|t| t.rsplit_once('.'))
        .is_some_and(|(_, ext)| CLUTTER_EXTENSIONS.iter().any(|c| ext.eq_ignore_ascii_case(c)))
}

/// Ids whose name matches `query`: name starts first, then word starts, then the rest.
pub fn search(apps: &[Found], query: &str) -> Vec<String> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(u8, String, &str)> = apps
        .iter()
        .filter_map(|a| {
            let name = a.name.to_lowercase();
            let rank = if name.starts_with(&query) {
                0
            } else if name.split_whitespace().any(|w| w.starts_with(&query)) {
                1
            } else if name.contains(&query) {
                2
            } else {
                return None;
            };
            Some((rank, name, a.id.as_str()))
        })
        .collect();
    hits.sort();
    hits.into_iter().map(|(_, _, id)| id.to_string()).collect()
}

impl Layout {
    /// The layout for someone who has never opened Launchpad.
    pub fn first_run(apps: &[Found], capacity: usize) -> Self {
        Self::arrange(apps, Vec::new(), capacity)
    }

    pub fn is_unsorted(&self) -> bool {
        !self.pages.is_empty() && self.order < ORDER
    }

    /// Arranges everything as on a first run, keeping what was hidden and the user's own folders.
    pub fn sort_by_name(&mut self, apps: &[Found], capacity: usize) {
        if apps.is_empty() {
            return;
        }
        let installed: HashSet<&str> = apps.iter().map(|a| a.id.as_str()).collect();
        let folders: Vec<Slot> = self
            .pages
            .iter()
            .flat_map(|p| &p.slots)
            .filter_map(|s| match s {
                Slot::Folder { name, apps } if name != UTILITIES && !is_system_folder(name) => {
                    let apps: Vec<String> = apps.iter().filter(|id| installed.contains(id.as_str())).cloned().collect();
                    (!apps.is_empty()).then(|| Slot::Folder { name: name.clone(), apps })
                }
                _ => None,
            })
            .collect();
        let visible: Vec<Found> = apps.iter().filter(|a| !self.hidden.contains(&a.id)).cloned().collect();
        let sorted = Self::arrange(&visible, folders, capacity);
        self.pages = sorted.pages;
        self.order = sorted.order;
        self.gone.clear();
    }

    /// The system's tools in their folders, then everything, folders included, from A to Z.
    fn arrange(apps: &[Found], folders: Vec<Slot>, capacity: usize) -> Self {
        let names: HashMap<&str, String> = apps.iter().map(|a| (a.id.as_str(), a.name.trim().to_lowercase())).collect();
        let name_of = |id: &str| names.get(id).cloned().unwrap_or_default();
        let named = |wanted: &str| apps.iter().find(|a| a.name.eq_ignore_ascii_case(wanted));
        let mut used: HashSet<String> = folders
            .iter()
            .flat_map(|s| match s {
                Slot::Folder { apps, .. } => apps.clone(),
                Slot::App(id) => vec![id.clone()],
            })
            .collect();
        let mut slots = folders;
        let mut tools: Vec<String> =
            UTILITY_APPS.iter().filter_map(|n| named(n)).filter(|a| used.insert(a.id.clone())).map(|a| a.id.clone()).collect();
        tools.sort_by_cached_key(|id| name_of(id));
        match tools.len() {
            0 => {}
            1 => slots.push(Slot::App(tools.remove(0))),
            _ => slots.push(Slot::Folder { name: UTILITIES.into(), apps: tools }),
        }
        let mut system: Vec<&Found> = apps.iter().filter(|a| a.kind == Kind::System && !used.contains(&a.id)).collect();
        system.sort_by_cached_key(|a| name_of(&a.id));
        // A folder holds one page, so many tools make more than one.
        for (n, some) in system.chunks(capacity.max(1)).enumerate() {
            used.extend(some.iter().map(|a| a.id.clone()));
            match some {
                [one] => slots.push(Slot::App(one.id.clone())),
                _ => slots.push(Slot::Folder { name: system_folder(n), apps: some.iter().map(|a| a.id.clone()).collect() }),
            }
        }
        slots.extend(apps.iter().filter(|a| !used.contains(&a.id)).map(|a| Slot::App(a.id.clone())));
        slots.sort_by_cached_key(|s| match s {
            Slot::App(id) => name_of(id),
            Slot::Folder { name, .. } => name.to_lowercase(),
        });
        let mut layout = Layout { order: ORDER, ..Layout::default() };
        layout.pages.extend(slots.chunks(capacity.max(1)).map(|c| Page { slots: c.to_vec() }));
        layout.tidy(capacity);
        layout
    }

    /// Brings the layout in line with what is installed, without reordering what the user placed.
    /// An empty scan means the scan failed, so it changes nothing. Returns whether anything changed.
    pub fn reconcile(&mut self, apps: &[Found], capacity: usize) -> bool {
        self.reconcile_at(apps, capacity, now_secs())
    }

    fn reconcile_at(&mut self, apps: &[Found], capacity: usize, now: u64) -> bool {
        if apps.is_empty() {
            return false;
        }
        if self.pages.is_empty() {
            let hidden = std::mem::take(&mut self.hidden);
            let visible: Vec<Found> = apps.iter().filter(|a| !hidden.contains(&a.id)).cloned().collect();
            *self = Layout::first_run(&visible, capacity);
            self.hidden = hidden;
            return true;
        }
        let before = self.clone();
        let installed: HashSet<&str> = apps.iter().map(|a| a.id.as_str()).collect();
        self.remember_gone(&installed, now);
        self.fresh.retain(|id| installed.contains(id.as_str()));
        let mut placed = HashSet::new();
        let mut keep = |id: &String| installed.contains(id.as_str()) && placed.insert(id.clone());
        for page in &mut self.pages {
            page.slots.retain_mut(|slot| match slot {
                Slot::App(id) => keep(id),
                Slot::Folder { apps, .. } => {
                    apps.retain(&mut keep);
                    !apps.is_empty()
                }
            });
        }
        let mut new: Vec<&Found> =
            apps.iter().filter(|a| !placed.contains(&a.id) && !self.hidden.contains(&a.id)).collect();
        new.sort_by_cached_key(|a| a.name.trim().to_lowercase());
        for app in new {
            if let Some(at) = self.gone.iter().position(|g| g.id == app.id) {
                let gone = self.gone.remove(at);
                self.restore(gone, capacity);
            } else {
                self.append(Slot::App(app.id.clone()), capacity);
                self.fresh.push(app.id.clone());
            }
        }
        self.tidy(capacity);
        *self != before
    }

    fn remember_gone(&mut self, installed: &HashSet<&str>, now: u64) {
        self.gone.retain(|g| now.saturating_sub(g.at) <= RECALL_SECS);
        for (page, p) in self.pages.iter().enumerate() {
            for (slot, s) in p.slots.iter().enumerate() {
                let (ids, folder) = match s {
                    Slot::App(id) => (std::slice::from_ref(id), None),
                    Slot::Folder { name, apps } => (apps.as_slice(), Some(name)),
                };
                for id in ids.iter().filter(|id| !installed.contains(id.as_str())) {
                    self.gone.push(Gone { id: id.clone(), page, slot, folder: folder.cloned(), at: now });
                }
            }
        }
    }

    /// Puts a returned app back into its folder, or else into its place.
    fn restore(&mut self, gone: Gone, capacity: usize) {
        let folder = self.pages.get_mut(gone.page).and_then(|p| {
            p.slots.iter_mut().find_map(|s| match s {
                Slot::Folder { name, apps } if Some(&*name) == gone.folder.as_ref() => Some(apps),
                _ => None,
            })
        });
        match folder {
            Some(apps) => apps.push(gone.id),
            None => {
                self.insert(Slot::App(gone.id), Pos { page: gone.page, slot: gone.slot }, capacity);
            }
        }
    }

    /// The app was opened, so it is no longer new. Returns whether it was.
    pub fn seen(&mut self, id: &str) -> bool {
        let before = self.fresh.len();
        self.fresh.retain(|f| f != id);
        self.fresh.len() != before
    }

    fn append(&mut self, slot: Slot, capacity: usize) {
        match self.pages.last_mut() {
            Some(page) if page.slots.len() < capacity => page.slots.push(slot),
            _ => self.pages.push(Page { slots: vec![slot] }),
        }
    }

    /// Dissolves folders of one, pushes overflow to later pages and drops empty pages.
    pub fn tidy(&mut self, capacity: usize) {
        for slot in self.pages.iter_mut().flat_map(|p| &mut p.slots) {
            if let Slot::Folder { apps, .. } = slot {
                if apps.len() == 1 {
                    *slot = Slot::App(apps.remove(0));
                }
            }
        }
        for page in &mut self.pages {
            page.slots.retain(|s| !matches!(s, Slot::Folder { apps, .. } if apps.is_empty()));
        }
        self.spill(0, capacity);
        self.pages.retain(|p| !p.slots.is_empty());
    }

    /// Carries what no longer fits on a page to the front of the next one.
    fn spill(&mut self, from: usize, capacity: usize) {
        let capacity = capacity.max(1);
        let mut page = from;
        while page < self.pages.len() {
            if self.pages[page].slots.len() > capacity {
                let extra = self.pages[page].slots.split_off(capacity);
                if page + 1 == self.pages.len() {
                    self.pages.push(Page::default());
                }
                self.pages[page + 1].slots.splice(0..0, extra);
            }
            page += 1;
        }
    }

    /// Where the folder holding any of `ids` is.
    pub fn folder_with(&self, ids: &[String]) -> Option<Pos> {
        self.pages.iter().enumerate().find_map(|(page, p)| {
            let slot = p.slots.iter().position(|s| matches!(s, Slot::Folder { apps, .. } if apps.iter().any(|a| ids.contains(a))))?;
            Some(Pos { page, slot })
        })
    }

    pub fn get(&self, at: Pos) -> Option<&Slot> {
        self.pages.get(at.page)?.slots.get(at.slot)
    }

    /// Moves an icon so it sits at `to`. A page index one past the end starts a new page.
    /// Empty pages stay until `tidy`, so a drag can still return to them.
    pub fn move_slot(&mut self, from: Pos, to: Pos, capacity: usize) -> Option<Pos> {
        self.get(from)?;
        let item = self.pages[from.page].slots.remove(from.slot);
        Some(self.insert(item, to, capacity))
    }

    fn insert(&mut self, item: Slot, to: Pos, capacity: usize) -> Pos {
        let page = to.page.min(self.pages.len());
        if page == self.pages.len() {
            self.pages.push(Page::default());
        }
        let slots = &mut self.pages[page].slots;
        let slot = to.slot.min(slots.len()).min(capacity.saturating_sub(1));
        slots.insert(slot, item);
        self.spill(page, capacity);
        Pos { page, slot }
    }

    /// Drops the app at `from` onto the icon at `onto`, making or filling a folder.
    /// Returns where the folder is now. Folders cannot be put inside folders.
    pub fn merge(&mut self, from: Pos, onto: Pos) -> Option<Pos> {
        if from == onto || self.get(onto).is_none() {
            return None;
        }
        let Some(Slot::App(moved)) = self.get(from).cloned() else { return None };
        match &mut self.pages[onto.page].slots[onto.slot] {
            Slot::Folder { apps, .. } => apps.push(moved),
            target @ Slot::App(_) => {
                let Slot::App(under) = target.clone() else { return None };
                *target = Slot::Folder { name: NEW_FOLDER.into(), apps: vec![under, moved] };
            }
        }
        self.pages[from.page].slots.remove(from.slot);
        let shift = usize::from(from.page == onto.page && from.slot < onto.slot);
        Some(Pos { page: onto.page, slot: onto.slot - shift })
    }

    /// Takes one app out of the folder at `folder` and places it at `to`.
    pub fn take_out(&mut self, folder: Pos, index: usize, to: Pos, capacity: usize) -> Option<Pos> {
        let Some(Slot::Folder { apps, .. }) = self.pages.get_mut(folder.page)?.slots.get_mut(folder.slot) else {
            return None;
        };
        if index >= apps.len() {
            return None;
        }
        let id = apps.remove(index);
        Some(self.insert(Slot::App(id), to, capacity))
    }

    pub fn reorder_in_folder(&mut self, folder: Pos, from: usize, to: usize) {
        let Some(page) = self.pages.get_mut(folder.page) else { return };
        if let Some(Slot::Folder { apps, .. }) = page.slots.get_mut(folder.slot) {
            if from < apps.len() {
                let id = apps.remove(from);
                apps.insert(to.min(apps.len()), id);
            }
        }
    }

    /// Deletes the folder at `folder`; its apps take its place, in their order.
    pub fn dissolve(&mut self, folder: Pos, capacity: usize) -> bool {
        let Some(page) = self.pages.get_mut(folder.page) else { return false };
        let Some(Slot::Folder { apps, .. }) = page.slots.get(folder.slot) else { return false };
        let apps: Vec<Slot> = apps.iter().cloned().map(Slot::App).collect();
        page.slots.splice(folder.slot..=folder.slot, apps);
        self.spill(folder.page, capacity);
        true
    }

    /// An empty name keeps the old one.
    pub fn rename(&mut self, folder: Pos, new_name: &str) {
        let new_name = new_name.trim();
        let Some(page) = self.pages.get_mut(folder.page) else { return };
        if let Some(Slot::Folder { name, .. }) = page.slots.get_mut(folder.slot) {
            if !new_name.is_empty() {
                *name = new_name.to_string();
            }
        }
    }

    /// Removes an app from Launchpad and remembers not to add it back.
    pub fn hide(&mut self, id: &str, capacity: usize) {
        if !self.hidden.iter().any(|h| h == id) {
            self.hidden.push(id.to_string());
        }
        for page in &mut self.pages {
            page.slots.retain_mut(|slot| match slot {
                Slot::App(app) => app != id,
                Slot::Folder { apps, .. } => {
                    apps.retain(|a| a != id);
                    true
                }
            });
        }
        self.tidy(capacity);
    }
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;

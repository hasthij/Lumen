//! Files dragged from Explorer and other programs onto the Dock.

use std::cell::RefCell;

use windows::core::{implement, Result, PCWSTR};
use windows::Win32::Foundation::{HWND, POINTL};
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, SHFileOperationW, FOF_ALLOWUNDO, FOF_WANTNUKEWARNING, FO_COPY, FO_DELETE, FO_MOVE, HDROP, SHFILEOPSTRUCTW};

use super::window::{push, Event};

thread_local! {
    /// What is being dragged over the Dock.
    static FILES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub fn take() -> Vec<String> {
    FILES.take()
}

/// Whether what is held now would be moved into `folder` rather than copied.
pub fn moves(folder: &str) -> bool {
    FILES.with_borrow(|f| f.iter().all(|p| same_drive(p, folder)))
}

fn same_drive(a: &str, b: &str) -> bool {
    let drive = |p: &str| std::path::Path::new(p).components().next().map(|c| c.as_os_str().to_ascii_lowercase());
    drive(a) == drive(b)
}

/// False for what is in the folder already, and for a folder dropped into itself.
fn can_go_into(path: &str, folder: &str) -> bool {
    let (path, folder) = (path.to_lowercase(), folder.to_lowercase());
    let (path, folder) = (std::path::Path::new(&path), std::path::Path::new(&folder));
    path.parent() != Some(folder) && !folder.starts_with(path)
}

/// Lets a window take files for as long as this lives.
pub struct Registration(HWND);

impl Registration {
    pub fn new(hwnd: HWND) -> Result<Self> {
        let target: IDropTarget = Target.into();
        unsafe { RegisterDragDrop(hwnd, &target)? };
        Ok(Self(hwnd))
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        unsafe {
            // Fails when the window is already gone, and its registration with it.
            let _ = RevokeDragDrop(self.0);
        }
    }
}

#[implement(IDropTarget)]
struct Target;

/// The files stay where they are, so the effect is never "move": the source would delete them.
fn effect(allowed: DROPEFFECT) -> DROPEFFECT {
    [DROPEFFECT_LINK, DROPEFFECT_COPY].into_iter().find(|e| allowed.0 & e.0 != 0).unwrap_or(DROPEFFECT_COPY)
}

unsafe fn answer(out: *mut DROPEFFECT) {
    if let Some(e) = out.as_mut() {
        *e = if FILES.with_borrow(Vec::is_empty) { DROPEFFECT_NONE } else { effect(*e) };
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Option<&IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, out: *mut DROPEFFECT) -> Result<()> {
        let files = data.map(files_of).unwrap_or_default();
        if !files.is_empty() {
            push(Event::Files);
        }
        FILES.set(files);
        unsafe { answer(out) };
        Ok(())
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, out: *mut DROPEFFECT) -> Result<()> {
        if !FILES.with_borrow(Vec::is_empty) {
            push(Event::Files);
        }
        unsafe { answer(out) };
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        FILES.take();
        push(Event::FilesLeft);
        Ok(())
    }

    fn Drop(&self, _: Option<&IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, out: *mut DROPEFFECT) -> Result<()> {
        unsafe { answer(out) };
        push(Event::FilesDropped);
        Ok(())
    }
}

fn files_of(data: &IDataObject) -> Vec<String> {
    let format = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
    unsafe {
        // Not files: text or a picture from a program.
        let Ok(mut medium) = data.GetData(&format) else { return Vec::new() };
        let drop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(drop, u32::MAX, None);
        let files = (0..count)
            .map(|i| {
                let mut name = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
                let n = DragQueryFileW(drop, i, Some(&mut name)) as usize;
                String::from_utf16_lossy(&name[..n])
            })
            .filter(|f| !f.is_empty())
            .collect();
        ReleaseStgMedium(&mut medium);
        files
    }
}

/// The list Windows wants: every path ends with a zero, the list with another one.
fn path_list(paths: &[String]) -> Vec<u16> {
    paths.iter().flat_map(|p| p.encode_utf16().chain([0])).chain([0]).collect()
}

/// Moves files to the Recycle Bin. Windows asks first when something would be gone for good.
pub fn recycle(paths: Vec<String>) {
    let work = move || {
        let from = path_list(&paths);
        let mut op = SHFILEOPSTRUCTW { wFunc: FO_DELETE, pFrom: PCWSTR(from.as_ptr()), fFlags: (FOF_ALLOWUNDO | FOF_WANTNUKEWARNING).0 as u16, ..Default::default() };
        let failed = unsafe { SHFileOperationW(&mut op) };
        if failed != 0 && !op.fAnyOperationsAborted.as_bool() {
            crate::warn!("files could not be moved to the Recycle Bin: error {failed:#x}");
        }
    };
    if let Err(e) = std::thread::Builder::new().name("lumen-dock-recycle".into()).spawn(work) {
        crate::warn!("files could not be moved to the Recycle Bin: {e}");
    }
}

/// Moves files into a folder on the same drive and copies them to another, as a Mac does.
/// Windows asks before anything is replaced, and Explorer can undo it.
pub fn transfer(paths: Vec<String>, folder: String) {
    let paths: Vec<String> = paths.into_iter().filter(|p| can_go_into(p, &folder)).collect();
    if paths.is_empty() {
        return;
    }
    let work = move || {
        let func = if paths.iter().all(|p| same_drive(p, &folder)) { FO_MOVE } else { FO_COPY };
        let from = path_list(&paths);
        let to = path_list(std::slice::from_ref(&folder));
        let mut op = SHFILEOPSTRUCTW { wFunc: func, pFrom: PCWSTR(from.as_ptr()), pTo: PCWSTR(to.as_ptr()), fFlags: FOF_ALLOWUNDO.0 as u16, ..Default::default() };
        let failed = unsafe { SHFileOperationW(&mut op) };
        if failed != 0 && !op.fAnyOperationsAborted.as_bool() {
            crate::warn!("files could not be put into {folder}: error {failed:#x}");
        }
    };
    if let Err(e) = std::thread::Builder::new().name("lumen-dock-transfer".into()).spawn(work) {
        crate::warn!("files could not be put into the folder: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_never_moves_the_files() {
        assert_eq!(effect(DROPEFFECT(DROPEFFECT_COPY.0 | 2 | DROPEFFECT_LINK.0)), DROPEFFECT_LINK);
        assert_eq!(effect(DROPEFFECT(DROPEFFECT_COPY.0 | 2)), DROPEFFECT_COPY);
        assert_eq!(effect(DROPEFFECT(2)), DROPEFFECT_COPY);
    }

    #[test]
    fn nothing_goes_into_itself_or_where_it_already_is() {
        assert!(can_go_into(r"C:\a\x.txt", r"C:\b"));
        assert!(!can_go_into(r"C:\B\x.txt", r"c:\b"));
        assert!(!can_go_into(r"C:\a", r"C:\a\inner"));
        assert!(!can_go_into(r"C:\a", r"C:\a"));
        assert!(same_drive(r"c:\x", r"C:\y") && !same_drive(r"D:\x", r"C:\y"));
    }

    #[test]
    fn the_list_for_windows_ends_with_two_zeros() {
        assert_eq!(path_list(&["a".into(), "bc".into()]), [97, 0, 98, 99, 0, 0]);
    }
}

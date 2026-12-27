//! Receives dragged files the way Explorer does: moved on the same disk, copied to another one.
//! Ctrl always copies and Shift always moves.

use crate::shellops::{dragging, names, Op};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use windows::core::{implement, BOOL, HRESULT, Ref, Result};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::*;
use windows::Win32::UI::Shell::HDROP;

/// What a window does with files over it. Points are in screen coordinates.
pub struct Hooks {
    /// The folder under the mouse.
    pub folder: fn(POINT) -> Option<PathBuf>,
    /// Tells the person what letting go would do; None when the mouse has left.
    pub show: fn(Option<(Op, &Path)>),
    /// Starts the work. The flag says to finish before returning, because the program that the
    /// files come from may delete its temporary copies right after.
    pub start: fn(Op, Vec<PathBuf>, PathBuf, bool),
}

#[implement(IDropTarget)]
struct Target {
    hooks: Hooks,
    files: Mutex<Vec<PathBuf>>,
}

pub fn accept(h: HWND, hooks: Hooks) {
    let t: IDropTarget = Target { hooks, files: Default::default() }.into();
    unsafe { _ = RegisterDragDrop(h, &t) };
}

fn files_of(d: &IDataObject) -> Vec<PathBuf> {
    let f = FORMATETC {
        cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let Ok(mut m) = d.GetData(&f) else { return Vec::new() };
        let v = names(HDROP(m.u.hGlobal.0));
        ReleaseStgMedium(&mut m);
        v
    }
}

fn same_disk(a: &Path, b: &Path) -> bool {
    let disk = |p: &Path| p.components().next().map(|c| c.as_os_str().to_ascii_lowercase());
    disk(a) == disk(b)
}

/// What dropping these files into a folder should do. None when it makes no sense.
fn plan(files: &[PathBuf], to: &Path, keys: MODIFIERKEYS_FLAGS, allowed: DROPEFFECT) -> Option<Op> {
    if files.is_empty() || to.as_os_str().is_empty() || files.iter().any(|f| to.starts_with(f)) {
        return None;
    }
    let here = files.iter().filter(|f| f.parent() == Some(to)).count();
    let copy = keys.contains(MK_CONTROL) || (!keys.contains(MK_SHIFT) && !same_disk(&files[0], to));
    if copy || !allowed.contains(DROPEFFECT_MOVE) {
        // Without Ctrl, letting go where the files already are does nothing.
        return match here {
            _ if !allowed.contains(DROPEFFECT_COPY) => None,
            0 => Some(Op::Copy),
            n if n == files.len() && keys.contains(MK_CONTROL) => Some(Op::Duplicate),
            _ => None,
        };
    }
    (here == 0).then_some(Op::Move)
}

impl Target_Impl {
    fn look(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Option<(Op, PathBuf)> {
        let allowed = unsafe { *effect };
        let found = (self.hooks.folder)(POINT { x: at.x, y: at.y })
            .and_then(|to| plan(&self.files.lock().unwrap(), &to, keys, allowed).map(|op| (op, to)));
        (self.hooks.show)(found.as_ref().map(|(op, to)| (*op, to.as_path())));
        let e = match found {
            Some((Op::Move, _)) => DROPEFFECT_MOVE,
            Some(_) => DROPEFFECT_COPY,
            None => DROPEFFECT_NONE,
        };
        unsafe { *effect = e };
        found
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, d: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        *self.files.lock().unwrap() = d.as_ref().map(files_of).unwrap_or_default();
        self.look(keys, at, effect);
        Ok(())
    }
    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.look(keys, at, effect);
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> {
        self.files.lock().unwrap().clear();
        (self.hooks.show)(None);
        Ok(())
    }
    fn Drop(&self, _: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let found = self.look(keys, at, effect);
        (self.hooks.show)(None);
        let files = std::mem::take(&mut *self.files.lock().unwrap());
        if let Some((op, to)) = found {
            if op == Op::Move {
                // We move the files ourselves. Reporting a move would ask the other program to delete them.
                unsafe { *effect = DROPEFFECT_NONE };
            }
            (self.hooks.start)(op, files, to, !dragging());
        }
        Ok(())
    }
}

/// The plain left-button drag, for systems whose shell doesn't bring its own.
#[implement(IDropSource)]
pub struct Source;

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if !keys.contains(MK_LBUTTON) {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }
    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_rules() {
        let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        let none = MODIFIERKEYS_FLAGS(0);
        let f = |p: &str| vec![PathBuf::from(p)];
        let go = |from: &str, to: &str, keys, allowed| plan(&f(from), Path::new(to), keys, allowed);
        assert!(go("C:\\a\\x.txt", "c:\\b", none, all) == Some(Op::Move));
        assert!(go("C:\\a\\x.txt", "D:\\b", none, all) == Some(Op::Copy));
        assert!(go("C:\\a\\x.txt", "C:\\b", MK_CONTROL, all) == Some(Op::Copy));
        assert!(go("C:\\a\\x.txt", "D:\\b", MK_SHIFT, all) == Some(Op::Move));
        assert!(go("C:\\a\\x.txt", "C:\\b", none, DROPEFFECT_COPY) == Some(Op::Copy));
        assert!(go("C:\\a\\x.txt", "C:\\a", none, all).is_none());
        assert!(go("C:\\a\\x.txt", "C:\\a", MK_CONTROL, all) == Some(Op::Duplicate));
        assert!(go("C:\\a", "C:\\a\\b", none, all).is_none());
        assert!(go("C:\\a", "C:\\a", MK_CONTROL, all).is_none());
        assert!(go("C:\\a\\x.txt", "", none, all).is_none());
        assert!(go("C:\\a\\x.txt", "C:\\b", MK_SHIFT, DROPEFFECT_LINK).is_none());
    }
}

//! The shelf, and dragging files onto and out of the island.

use windows::core::{implement, Ref, Result, HSTRING};
use windows::Win32::Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HWND, POINTL, S_OK};
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::*;
use windows_core::{BOOL, HRESULT};

use crate::app::{item, with, App, Kind, MenuItem, T};
use crate::island::{Peek, Tab, Zone};
use crate::sys;

#[derive(Default)]
pub struct Shelf {
    pub files: Vec<String>,
    pub note: String,
    /// Our own files are being dragged out, so don't take them back in.
    pub dragging_out: bool,
}

/// The file paths in a drag or on the clipboard.
fn paths(data: &IDataObject) -> Vec<String> {
    unsafe {
        let f = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        let Ok(mut m) = data.GetData(&f) else { return Vec::new() };
        let drop = HDROP(m.u.hGlobal.0);
        let n = DragQueryFileW(drop, u32::MAX, None);
        let mut out = Vec::new();
        for i in 0..n.min(500) {
            let mut b = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
            DragQueryFileW(drop, i, Some(&mut b));
            out.push(sys::from_wide(&b));
        }
        ReleaseStgMedium(&mut m);
        out
    }
}

fn has_files(data: &IDataObject) -> bool {
    let f = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe { data.QueryGetData(&f) == S_OK }
}

#[implement(IDropTarget)]
struct Target;

impl Target_Impl {
    fn over(&self, pt: &POINTL, effect: *mut DROPEFFECT) {
        let ok = with(|a| a.drag_over(pt.x, pt.y)).unwrap_or(false);
        unsafe { *effect = if ok { DROPEFFECT_COPY } else { DROPEFFECT_NONE } };
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let ok = data.as_ref().is_some_and(has_files);
        with(|a| a.drag_enter(ok));
        self.over(pt, effect);
        Ok(())
    }
    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.over(pt, effect);
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> {
        with(|a| a.drag_end());
        Ok(())
    }
    fn Drop(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let files = data.as_ref().map(paths).unwrap_or_default();
        self.over(pt, effect);
        with(|a| a.dropped(files));
        Ok(())
    }
}

#[implement(IDropSource)]
struct Source;
impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, esc: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if esc.as_bool() {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }
    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

pub fn accept_drops(hwnd: HWND) {
    let t: IDropTarget = Target.into();
    unsafe {
        let _ = RegisterDragDrop(hwnd, &t);
    }
}

/// What Explorer would drag for these files. They must share a folder for one object,
/// so mixed folders go one by one through a desktop-rooted list.
fn data_object(files: &[String]) -> Result<IDataObject> {
    unsafe {
        let mut ids = Vec::new();
        for f in files {
            let id = ILCreateFromPathW(&HSTRING::from(f.as_str()));
            if !id.is_null() {
                ids.push(id as *const _);
            }
        }
        let r = SHCreateShellItemArrayFromIDLists(&ids).and_then(|a| a.BindToHandler(None, &BHID_DataObject));
        for id in ids {
            ILFree(Some(id));
        }
        r
    }
}

impl App {
    /// A drag came over the island. It opens to show where things can go.
    fn drag_enter(&mut self, files: bool) {
        if files && !self.shelf.dragging_out {
            self.isl.drag = Some(Zone::Shelf);
            self.isl.peek = None;
            self.live.visible = None;
            self.cancel(T::Collapse);
            self.redraw(Kind::Island);
        }
    }

    fn drag_over(&mut self, x: i32, _y: i32) -> bool {
        if self.isl.drag.is_none() {
            return false;
        }
        let mid = self.isl.anchor.0;
        let z = if self.set.drop && x > mid { Zone::Drop } else { Zone::Shelf };
        if self.isl.drag != Some(z) {
            self.isl.drag = Some(z);
            self.redraw(Kind::Island);
        }
        true
    }

    fn drag_end(&mut self) {
        self.isl.drag = None;
        if self.isl.open && !self.isl.pinned {
            self.after(T::Collapse, 0.4);
        }
        self.redraw(Kind::Island);
    }

    fn dropped(&mut self, files: Vec<String>) {
        let Some(zone) = self.isl.drag.take() else { return };
        if files.is_empty() {
            return self.drag_end();
        }
        match zone {
            Zone::Drop => {
                self.tip_used("drop");
                self.share_stage(files);
                self.open_tab(Tab::Drop);
            }
            Zone::Shelf => {
                self.shelf_add(files);
                if !self.isl.open {
                    self.isl.inside = false;
                    self.peek(Peek::Shelf, 2.6);
                }
            }
        }
        self.redraw(Kind::Island);
    }

    pub fn shelf_add(&mut self, files: Vec<String>) {
        self.shelf.note.clear();
        for f in files {
            if !self.shelf.files.contains(&f) {
                if self.shelf.files.len() >= 30 {
                    self.shelf.note = "The shelf holds 30 items.".into();
                    break;
                }
                self.shelf.files.push(f);
            }
        }
        if self.set.clear_shelf {
            self.after(T::ClearShelf, 3600.0);
        }
        self.redraw(Kind::Island);
    }

    pub fn shelf_clear(&mut self) {
        self.shelf.files.clear();
        self.shelf.note.clear();
        self.cancel(T::ClearShelf);
        self.redraw(Kind::Island);
    }

    pub fn shelf_drag_out(&mut self, files: Vec<String>) {
        if self.shelf.dragging_out {
            return;
        }
        if !files.iter().all(|f| std::path::Path::new(f).exists()) {
            self.shelf.note = "That file has moved or was deleted.".into();
            return self.redraw(Kind::Island);
        }
        self.shelf.dragging_out = true;
        self.later(move || {
            with(|a| {
                if let Some(p) = a.panes.get_mut(&Kind::Island) {
                    p.ui.release();
                }
                a.set_modal(true);
            });
            unsafe {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                if let Ok(data) = data_object(&files) {
                    let src: IDropSource = Source.into();
                    let mut done = DROPEFFECT_NONE;
                    // Copy and link only, so the original always stays where it is.
                    let _ = DoDragDrop(&data, &src, DROPEFFECT_COPY | DROPEFFECT_LINK, &mut done);
                }
            }
            with(|a| {
                a.shelf.dragging_out = false;
                a.set_modal(false);
                a.pointer_check();
                a.redraw(Kind::Island);
            });
        });
    }

    pub fn shelf_menu(&mut self, f: String) {
        let (a, b, c, d) = (f.clone(), f.clone(), f.clone(), f);
        let mut m = vec![
            item("Open", move |_| {
                sys::open(&a);
            }),
            item("Show in folder", move |_| sys::reveal(&b)),
        ];
        if self.set.drop {
            m.push(item("Send…", move |app| {
                app.share_stage(vec![c]);
                app.select(Tab::Drop);
            }));
        }
        m.push(MenuItem::Line);
        m.push(item("Remove from shelf", move |app| {
            app.shelf.files.retain(|x| *x != d);
            app.redraw(Kind::Island);
        }));
        self.menu(m);
    }
}

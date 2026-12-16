//! OLE callbacks run on the window STA. Never borrow a UI store across COM calls.
use super::{push, Item, Row};
#[cfg(test)]
use super::ROWS;
use crate::{clipboard::{Allocation, GlobalSize, Locked}, frame, interaction, warn, CONFIG};
use std::{cell::{Cell, RefCell}, ffi::{c_void, OsString}, mem::size_of, os::windows::ffi::OsStringExt,
    path::PathBuf, ptr, rc::Rc};
use windows::{core::{imp::RefCount, Interface, IUnknown, IUnknown_Vtbl, GUID, HRESULT}, Win32::{
    Foundation::{BOOL, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
        DV_E_FORMATETC, E_NOINTERFACE, E_NOTIMPL, E_OUTOFMEMORY, E_POINTER, HWND,
        OLE_E_ADVISENOTSUPPORTED, POINTL, S_OK},
    System::{Com::{IDataObject, IDataObject_Vtbl, DATADIR_GET, DVASPECT_CONTENT, FORMATETC,
        STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL}, Ole::{DoDragDrop, IDropSource, IDropSource_Vtbl,
        IDropTarget, IDropTarget_Vtbl, ReleaseStgMedium, CF_HDROP, CF_UNICODETEXT, DROPEFFECT,
        DROPEFFECT_COPY, DROPEFFECT_NONE}, SystemServices::{MK_CONTROL, MK_LBUTTON, MODIFIERKEYS_FLAGS}},
    UI::Shell::{DragQueryFileW, SHCreateStdEnumFmtEtc, DROPFILES, HDROP},
}};

type Raw = *mut c_void;
const GLOBAL: u32 = TYMED_HGLOBAL.0 as u32;
thread_local! {
    pub(crate) static REGISTERED: Cell<Option<HWND>> = const { Cell::new(None) };
    pub(crate) static OUTGOING: Cell<bool> = const { Cell::new(false) };
}

// One interface per allocation. The generated vtables keep the ABI checked
// without the implement macro's direct windows_core dependency.
#[repr(C)]
struct Object<I: Interface, T> where I::Vtable: 'static {
    table: &'static I::Vtable,
    refs: RefCount,
    state: T,
}

impl<I: Interface, T> Object<I, T> where I::Vtable: 'static {
    const BASE: IUnknown_Vtbl = IUnknown_Vtbl {
        QueryInterface: Self::query, AddRef: Self::add_ref, Release: Self::release,
    };

    unsafe fn create(table: &'static I::Vtable, state: T) -> I {
        let object = Box::new(Self { table, refs: RefCount::new(1), state });
        I::from_raw(Box::into_raw(object).cast())
    }

    unsafe extern "system" fn query(this: Raw, iid: *const GUID, out: *mut Raw) -> HRESULT {
        if out.is_null() { return E_POINTER; }
        out.write(ptr::null_mut());
        if iid.is_null() { return E_POINTER; }
        if *iid != IUnknown::IID && *iid != I::IID { return E_NOINTERFACE; }
        Self::add_ref(this);
        out.write(this);
        S_OK
    }

    unsafe extern "system" fn add_ref(this: Raw) -> u32 { (*this.cast::<Self>()).refs.add_ref() }
    unsafe extern "system" fn release(this: Raw) -> u32 {
        let count = (*this.cast::<Self>()).refs.release();
        if count == 0 { drop(Box::from_raw(this.cast::<Self>())); }
        count
    }
}

fn format(cf: u16) -> FORMATETC {
    FORMATETC { cfFormat: cf, dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: GLOBAL, ..Default::default() }
}

struct Target {
    hwnd: HWND,
    generation: Cell<u64>,
    data: RefCell<Option<Rc<IDataObject>>>,
}
type Receiver = Object<IDropTarget, Rc<Target>>;

pub(crate) unsafe fn target(hwnd: HWND) -> IDropTarget {
    static TABLE: IDropTarget_Vtbl = IDropTarget_Vtbl {
        base__: Receiver::BASE, DragEnter: enter, DragOver: over, DragLeave: leave, Drop: receive,
    };
    Receiver::create(&TABLE, Rc::new(Target { hwnd, generation: Cell::new(0), data: RefCell::default() }))
}

impl Target {
    fn enabled(&self) -> bool {
        REGISTERED.get() == Some(self.hwnd) && !OUTGOING.get() && !crate::FULLSCREEN_HIDDEN.get()
            && !crate::inline_edit::is_open() && !crate::runtime::switching()
            && CONFIG.with(|c| c.try_borrow().is_ok_and(|c| c.enable_shelf && !c.click_through))
    }

    // QueryGetData, GetData and ReleaseStgMedium can pump another enter/leave.
    unsafe fn update(&self, data: Option<&IDataObject>, effect: *mut DROPEFFECT, dropping: bool) -> HRESULT {
        if effect.is_null() { return E_POINTER; }
        let allowed = effect.replace(DROPEFFECT_NONE).0 & DROPEFFECT_COPY.0 != 0;
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        let mut accepted = false;
        let mut items = Vec::new();
        if let Some(data) = data.filter(|_| allowed && self.enabled()) {
            for cf in [CF_HDROP.0, CF_UNICODETEXT.0] {
                let fmt = format(cf);
                let supported = data.QueryGetData(&fmt) == S_OK;
                if generation != self.generation.get() { return S_OK; }
                if !supported { continue; }
                if !dropping { accepted = true; break; }
                if let Ok(mut medium) = data.GetData(&fmt) {
                    if generation == self.generation.get() { items = decode(&medium, cf); }
                    ReleaseStgMedium(&mut medium);
                }
                if generation != self.generation.get() { return S_OK; }
                if !items.is_empty() {
                    accepted = true;
                    break;
                }
            }
        }
        accepted = accepted && self.enabled();
        if accepted {
            effect.write(DROPEFFECT_COPY);
            if dropping {
                super::accept(items);
            }
        }
        if interaction::shelf_hover(accepted && !dropping, accepted && dropping) && REGISTERED.get() == Some(self.hwnd) {
            warn("shelf drop", frame::redraw(self.hwnd));
        }
        S_OK
    }
}

unsafe extern "system" fn enter(this: Raw, raw: Raw, _: MODIFIERKEYS_FLAGS, _: POINTL, effect: *mut DROPEFFECT) -> HRESULT {
    // RevokeDragDrop may release the registration during a nested window message.
    let target = Rc::clone(&(*this.cast::<Receiver>()).state);
    let generation = target.generation.get();
    let data = IDataObject::from_raw_borrowed(&raw).map(|d| Rc::new(d.clone()));
    if generation != target.generation.get() {
        if !effect.is_null() { effect.write(DROPEFFECT_NONE); }
        return S_OK;
    }
    let _old = target.data.replace(data.clone());
    target.update(data.as_deref(), effect, false)
}

unsafe extern "system" fn over(this: Raw, _: MODIFIERKEYS_FLAGS, _: POINTL, effect: *mut DROPEFFECT) -> HRESULT {
    let target = Rc::clone(&(*this.cast::<Receiver>()).state);
    let data = target.data.borrow().clone();
    target.update(data.as_deref(), effect, false)
}

unsafe extern "system" fn leave(this: Raw) -> HRESULT {
    let target = Rc::clone(&(*this.cast::<Receiver>()).state);
    target.generation.set(target.generation.get().wrapping_add(1));
    let _old = target.data.take();
    if interaction::shelf_hover(false, false) && REGISTERED.get() == Some(target.hwnd) {
        warn("leave shelf", frame::redraw(target.hwnd));
    }
    S_OK
}

unsafe extern "system" fn receive(this: Raw, raw: Raw, _: MODIFIERKEYS_FLAGS, _: POINTL, effect: *mut DROPEFFECT) -> HRESULT {
    let target = Rc::clone(&(*this.cast::<Receiver>()).state);
    let _old = target.data.take();
    target.update(IDataObject::from_raw_borrowed(&raw), effect, true)
}

unsafe fn decode(medium: &STGMEDIUM, cf: u16) -> Vec<Row> {
    let mut rows = Vec::new();
    if medium.tymed != GLOBAL { return rows; }
    let handle = medium.u.hGlobal;
    if handle.is_invalid() { return rows; }
    let size = GlobalSize(handle);
    let Some(lock) = Locked::acquire(handle) else { return rows };
    if cf == CF_UNICODETEXT.0 {
        let words = (0..size / 2).map(|i| *lock.ptr.add(i));
        if let Some(item) = Item::text(words) { push(&mut rows, item); }
        return rows;
    }
    if size < size_of::<DROPFILES>() || size > isize::MAX as usize { return rows; }
    let header = lock.ptr.cast::<DROPFILES>().read_unaligned();
    let offset = header.pFiles as usize;
    if offset < size_of::<DROPFILES>() || offset >= size { return rows; }
    let wide = header.fWide;
    let start = lock.ptr.cast::<u8>().add(offset);
    let len = size - offset;
    // GlobalSize can include uninitialized padding after the double NUL.
    if wide.as_bool() {
        if !offset.is_multiple_of(2) { return rows; }
        let words = start.cast::<u16>();
        let mut first = 0;
        for i in 0..len / 2 {
            if *words.add(i) != 0 { continue; }
            if first == i { return rows; }
            if i - first < 32768 {
                let name = std::slice::from_raw_parts(words.add(first), i - first);
                let path = PathBuf::from(OsString::from_wide(name));
                push(&mut rows, Item::File(path));
            }
            first = i + 1;
        }
        return Vec::new(); // No list terminator, discard the entire batch.
    } else {
        if !(1..len).any(|i| *start.add(i - 1) == 0 && *start.add(i) == 0) { return rows; }
        let files = HDROP(handle.0);
        for i in 0..DragQueryFileW(files, u32::MAX, None) {
            let n = DragQueryFileW(files, i, None);
            if !(1..32768).contains(&n) { continue; }
            let mut name = vec![0; n as usize + 1];
            if DragQueryFileW(files, i, Some(&mut name)) == n {
                let path = PathBuf::from(OsString::from_wide(&name[..n as usize]));
                push(&mut rows, Item::File(path));
            }
        }
    }
    rows
}

struct Data { cf: u16, bytes: Vec<u8> }
type Provider = Object<IDataObject, Data>;

impl Data {
    fn new(item: &Item) -> Self {
        let text = item.unicode();
        if matches!(item, Item::Text(_)) { return Self { cf: CF_UNICODETEXT.0, bytes: text }; }
        let offset = size_of::<DROPFILES>();
        let header = DROPFILES { pFiles: offset as u32, fWide: true.into(), ..Default::default() };
        let mut bytes = vec![0u8; offset];
        unsafe { bytes.as_mut_ptr().cast::<DROPFILES>().write_unaligned(header); }
        bytes.extend(text);
        bytes.extend([0, 0]);
        Self { cf: CF_HDROP.0, bytes }
    }

    unsafe fn object(self) -> IDataObject {
        static TABLE: IDataObject_Vtbl = IDataObject_Vtbl {
            base__: Provider::BASE, GetData: get, GetDataHere: here, QueryGetData: query_data,
            GetCanonicalFormatEtc: canonical, SetData: set, EnumFormatEtc: formats,
            DAdvise: advise, DUnadvise: unadvise, EnumDAdvise: advisories,
        };
        Provider::create(&TABLE, self)
    }
}

unsafe extern "system" fn query_data(this: Raw, fmt: *const FORMATETC) -> HRESULT {
    let Some(f) = fmt.as_ref() else { return E_POINTER };
    if f.cfFormat == (*this.cast::<Provider>()).state.cf && f.dwAspect == DVASPECT_CONTENT.0
        && f.lindex == -1 && f.tymed & GLOBAL != 0 { S_OK } else { DV_E_FORMATETC }
}

unsafe extern "system" fn get(this: Raw, fmt: *const FORMATETC, out: *mut STGMEDIUM) -> HRESULT {
    if out.is_null() { return E_POINTER; }
    out.write(STGMEDIUM::default());
    let hr = query_data(this, fmt);
    if hr != S_OK { return hr; }
    let Some(owned) = Allocation::copy(&(*this.cast::<Provider>()).state.bytes) else { return E_OUTOFMEMORY };
    out.write(STGMEDIUM { tymed: GLOBAL, u: STGMEDIUM_0 { hGlobal: owned.0 }, ..Default::default() });
    std::mem::forget(owned);
    S_OK
}

unsafe extern "system" fn formats(this: Raw, direction: u32, out: *mut Raw) -> HRESULT {
    if out.is_null() { return E_POINTER; }
    out.write(ptr::null_mut());
    if direction != DATADIR_GET.0 as u32 { return E_NOTIMPL; }
    match SHCreateStdEnumFmtEtc(&[format((*this.cast::<Provider>()).state.cf)]) {
        Ok(enumerator) => { out.write(enumerator.into_raw()); S_OK }
        Err(e) => e.code(),
    }
}

unsafe extern "system" fn here(_: Raw, _: *const FORMATETC, _: *mut STGMEDIUM) -> HRESULT { E_NOTIMPL }
unsafe extern "system" fn set(_: Raw, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> HRESULT { E_NOTIMPL }
unsafe extern "system" fn canonical(_: Raw, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
    if !out.is_null() { out.write(FORMATETC::default()); }
    E_NOTIMPL
}
unsafe extern "system" fn advise(_: Raw, _: *const FORMATETC, _: u32, _: Raw, _: *mut u32) -> HRESULT { OLE_E_ADVISENOTSUPPORTED }
unsafe extern "system" fn unadvise(_: Raw, _: u32) -> HRESULT { OLE_E_ADVISENOTSUPPORTED }
unsafe extern "system" fn advisories(_: Raw, out: *mut Raw) -> HRESULT {
    if !out.is_null() { out.write(ptr::null_mut()); }
    OLE_E_ADVISENOTSUPPORTED
}

type Source = Object<IDropSource, Rc<Cell<bool>>>;

unsafe extern "system" fn continue_drag(this: Raw, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
    if escape.as_bool() { return DRAGDROP_S_CANCEL; }
    if keys.0 & MK_LBUTTON.0 != 0 { return S_OK; }
    // Latch the modifier before the receiving app gets control.
    let source = &*this.cast::<Source>();
    source.state.set(keys.0 & MK_CONTROL.0 != 0);
    DRAGDROP_S_DROP
}
unsafe extern "system" fn feedback(_: Raw, _: DROPEFFECT) -> HRESULT { DRAGDROP_S_USEDEFAULTCURSORS }

static SOURCE_TABLE: IDropSource_Vtbl = IDropSource_Vtbl {
    base__: Source::BASE, QueryContinueDrag: continue_drag, GiveFeedback: feedback,
};

fn consume(status: HRESULT, effect: DROPEFFECT, keep: bool) -> bool {
    status == DRAGDROP_S_DROP && effect == DROPEFFECT_COPY && !keep
}

pub(crate) unsafe fn drag(hwnd: HWND, row: &Row) {
    if OUTGOING.replace(true) { return; }
    let data = Data::new(&row.item).object();
    let keep = Rc::new(Cell::new(false));
    let source = Source::create(&SOURCE_TABLE, keep.clone());
    let mut effect = DROPEFFECT_NONE;
    let done = frame::modal(hwnd, || {
        let status = DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect);
        consume(status, effect, keep.get())
    });
    OUTGOING.set(false);
    if done && super::remove(row.id) && interaction::MODULE.get() == crate::ActiveModule::Shelf {
        interaction::list_changed(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::E_FAIL;

    #[test]
    fn only_an_accepted_drop_without_ctrl_consumes_the_source() {
        for (hr, effect, keep, removed) in [
            (DRAGDROP_S_DROP, DROPEFFECT_COPY, false, true),
            (DRAGDROP_S_DROP, DROPEFFECT_COPY, true, false),
            (DRAGDROP_S_DROP, DROPEFFECT_NONE, false, false),
            (DRAGDROP_S_CANCEL, DROPEFFECT_COPY, false, false),
            (S_OK, DROPEFFECT_COPY, false, false),
            (E_FAIL, DROPEFFECT_COPY, false, false),
        ] { assert_eq!(consume(hr, effect, keep), removed); }
        unsafe {
            let keep = Rc::new(Cell::new(false));
            let source = Source::create(&SOURCE_TABLE, keep.clone());
            let raw = source.as_raw();
            assert_eq!(continue_drag(raw, true.into(), MK_LBUTTON), DRAGDROP_S_CANCEL);
            assert_eq!(continue_drag(raw, false.into(), MK_LBUTTON | MK_CONTROL), S_OK);
            assert!(!keep.get());
            assert_eq!(continue_drag(raw, false.into(), MK_CONTROL), DRAGDROP_S_DROP);
            assert!(!consume(DRAGDROP_S_DROP, DROPEFFECT_COPY, keep.get()));
            assert_eq!(continue_drag(raw, false.into(), Default::default()), DRAGDROP_S_DROP);
            assert!(consume(DRAGDROP_S_DROP, DROPEFFECT_COPY, keep.get()));
        }
    }

    #[test]
    fn data_object_round_trips_unicode_and_multifile_global_memory() -> windows::core::Result<()> {
        let text = Item::Text("a🎶中文\n".into());
        let data = Data::new(&text);
        assert_eq!(data.bytes, "a🎶中文\n\0".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>());
        let folder = std::env::temp_dir();
        let path = folder.join("🎶.txt");
        let file = Item::File(path.clone());
        let mut files = Data::new(&file);
        let offset = size_of::<DROPFILES>();
        assert_eq!(&files.bytes[..4], &(offset as u32).to_le_bytes());
        assert_eq!(&files.bytes[offset..files.bytes.len() - 2], file.unicode());
        assert!(files.bytes.ends_with(&[0; 4]));
        files.bytes.truncate(files.bytes.len() - 2);
        files.bytes.extend(Item::File(folder.clone()).unicode());
        files.bytes.extend([0, 0]);
        unsafe {
            for data in [files, data] {
                let cf = data.cf;
                let object = data.object();
                let fmt = format(cf);
                let cloned = object.cast::<IUnknown>()?.cast::<IDataObject>()?;
                assert_eq!(cloned.as_raw(), object.as_raw());
                assert!(object.cast::<IDropTarget>().is_err());
                assert_eq!(object.QueryGetData(&fmt), S_OK);
                for bad in [FORMATETC { tymed: 0, ..fmt }, FORMATETC { lindex: 0, ..fmt },
                    FORMATETC { dwAspect: 0, ..fmt }, FORMATETC { cfFormat: 0, ..fmt }] {
                    assert_eq!(object.QueryGetData(&bad), DV_E_FORMATETC);
                    assert!(object.GetData(&bad).is_err());
                }
                let mut medium = cloned.GetData(&fmt)?;
                let rows = decode(&medium, cf);
                ReleaseStgMedium(&mut medium);
                if cf == CF_HDROP.0 {
                    assert_eq!(rows.len(), 2);
                    assert!(matches!(&rows[0].item, Item::File(path) if path == &folder));
                    assert!(matches!(&rows[1].item, Item::File(p) if p == &path));
                } else {
                    assert_eq!(rows.len(), 1);
                    assert!(matches!(&rows[0].item, Item::Text(t) if t == "a🎶中文\n"));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn malformed_file_medium_never_yields_a_partial_path() -> windows::core::Result<()> {
        let file = Item::File(r"C:\test.txt".into());
        for offset in [0u32, 21, u32::MAX] {
            let mut data = Data::new(&file);
            data.bytes[..4].copy_from_slice(&offset.to_le_bytes());
            unsafe {
                let mut medium = data.object().GetData(&format(CF_HDROP.0))?;
                let rows = decode(&medium, CF_HDROP.0);
                ReleaseStgMedium(&mut medium);
                assert!(rows.is_empty());
            }
        }
        Ok(())
    }

    #[test]
    fn target_rechecks_permission_and_format_and_commits_only_on_drop() -> windows::core::Result<()> {
        use crate::render::ActiveModule;
        use windows::{core::w, Win32::{Foundation::HINSTANCE, System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_EX_TOOLWINDOW, WS_POPUP}}};
        unsafe {
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP,
                -30000, -30000, 320, 120, None, None, HINSTANCE::from(GetModuleHandleW(None)?), None)?;
            REGISTERED.set(Some(hwnd));
            CONFIG.set(Default::default());
            let target = target(hwnd);
            let data = Data::new(&Item::Text("shelf".into())).object();
            let other = Data { cf: 8, bytes: Vec::new() }.object();
            let keys = MODIFIERKEYS_FLAGS::default();
            let pt = POINTL::default();
            let mut effect = DROPEFFECT_COPY;
            target.DragEnter(&other, keys, pt, &mut effect)?;
            assert_eq!(effect, DROPEFFECT_NONE);
            assert!(!interaction::DROP_HOVER.get());
            target.DragLeave()?;
            effect = DROPEFFECT_NONE;
            target.DragEnter(&data, keys, pt, &mut effect)?;
            assert_eq!(effect, DROPEFFECT_NONE);
            effect = DROPEFFECT_COPY;
            target.DragOver(keys, pt, &mut effect)?;
            assert_eq!(effect, DROPEFFECT_COPY);
            assert!(interaction::DROP_HOVER.get());
            assert!(ROWS.with(|s| s.borrow().is_empty()));
            CONFIG.with(|c| c.borrow_mut().enable_shelf = false);
            target.DragOver(keys, pt, &mut effect)?;
            assert_eq!(effect, DROPEFFECT_NONE);
            assert!(!interaction::DROP_HOVER.get());
            target.DragLeave()?;
            CONFIG.with(|c| c.borrow_mut().enable_shelf = true);
            effect = DROPEFFECT_COPY;
            target.DragEnter(&data, keys, pt, &mut effect)?;
            target.Drop(&data, keys, pt, &mut effect)?;
            assert_eq!(effect, DROPEFFECT_COPY);
            assert_eq!(interaction::shown_page(), (ActiveModule::Shelf, false));
            assert!(!interaction::DROP_HOVER.get());
            assert_eq!(ROWS.take().len(), 1);
            // Paths do not have to exist or be inspected to go on the Shelf.
            let path = std::env::temp_dir().join("shelf-path-only");
            let files = Data::new(&Item::File(path.clone())).object();
            target.DragEnter(&files, keys, pt, &mut effect)?;
            target.Drop(&files, keys, pt, &mut effect)?;
            assert!(matches!(&ROWS.take()[0].item, Item::File(saved) if saved == &path));

            let large = Data::new(&Item::Text("x".repeat(super::super::MAX_BYTES + 1))).object();
            effect = DROPEFFECT_COPY;
            target.DragEnter(&large, keys, pt, &mut effect)?;
            target.Drop(&large, keys, pt, &mut effect)?;
            assert_eq!(effect, DROPEFFECT_NONE);
            assert!(ROWS.with(|slot| slot.borrow().is_empty()));
            REGISTERED.take();
            DestroyWindow(hwnd)?;
        }
        Ok(())
    }
}

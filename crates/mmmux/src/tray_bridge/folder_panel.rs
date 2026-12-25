//! The packaged bridge opens NSOpenPanel on its main thread and returns only the selected path.

use std::ffi::{CStr, c_char, c_void};
use std::path::PathBuf;

type Object = *mut c_void;
type Selector = *const c_void;

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Object;
    fn sel_registerName(name: *const c_char) -> Selector;
    fn objc_msgSend();
}

unsafe fn send_object(receiver: Object, selector: &CStr) -> Object {
    // SAFETY: these selectors have Objective-C object return types and no arguments.
    let method: unsafe extern "C" fn(Object, Selector) -> Object =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    unsafe { method(receiver, sel_registerName(selector.as_ptr())) }
}

unsafe fn set_bool(receiver: Object, selector: &CStr, value: bool) {
    // SAFETY: these AppKit selectors take one BOOL and return void.
    let method: unsafe extern "C" fn(Object, Selector, bool) =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    unsafe { method(receiver, sel_registerName(selector.as_ptr()), value) };
}

struct Pool(Object);

impl Drop for Pool {
    fn drop(&mut self) {
        // SAFETY: pool was created on this thread and owns the panel's autoreleased objects.
        let drain: unsafe extern "C" fn(Object, Selector) =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { drain(self.0, sel_registerName(c"drain".as_ptr())) };
    }
}

pub(super) fn pick() -> Result<Option<PathBuf>, String> {
    // SAFETY: this mode runs in the CLI's main thread. Objective-C instances stay in this pool.
    unsafe {
        let _pool = Pool(send_object(
            objc_getClass(c"NSAutoreleasePool".as_ptr()),
            c"new",
        ));
        let app = send_object(
            objc_getClass(c"NSApplication".as_ptr()),
            c"sharedApplication",
        );
        let panel = send_object(objc_getClass(c"NSOpenPanel".as_ptr()), c"openPanel");
        if app.is_null() || panel.is_null() {
            return Err("folder_picker_unavailable".into());
        }
        set_bool(app, c"activateIgnoringOtherApps:", true);
        set_bool(panel, c"setCanChooseDirectories:", true);
        set_bool(panel, c"setCanChooseFiles:", false);
        set_bool(panel, c"setAllowsMultipleSelection:", false);
        let run: unsafe extern "C" fn(Object, Selector) -> isize =
            std::mem::transmute(objc_msgSend as *const ());
        if run(panel, sel_registerName(c"runModal".as_ptr())) != 1 {
            return Ok(None);
        }
        let url = send_object(panel, c"URL");
        let path = send_object(url, c"path");
        let bytes: unsafe extern "C" fn(Object, Selector) -> *const c_char =
            std::mem::transmute(objc_msgSend as *const ());
        let ptr = bytes(path, sel_registerName(c"fileSystemRepresentation".as_ptr()));
        if ptr.is_null() {
            return Err("folder_picker_unavailable".into());
        }
        let path = CStr::from_ptr(ptr)
            .to_str()
            .map_err(|_| "folder_name_unsupported".to_owned())?;
        Ok(Some(PathBuf::from(path)))
    }
}

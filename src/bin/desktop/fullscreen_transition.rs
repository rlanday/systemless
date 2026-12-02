//! Enter and leave macOS full screen without AppKit's snapshot animation.
//!
//! AppKit animates a full-screen transition from a still image of the window,
//! so the guest's frames stop updating until the transition ends, and the
//! live window then replaces the image. A window delegate that supplies the
//! custom-transition methods moves the real window instead
//! (`customWindowsToEnterFullScreenForWindow:` and
//! `window:startCustomAnimationToEnterFullScreenWithDuration:`, with their
//! exit counterparts). Here the window takes its new frame at once, and the
//! presenter keeps drawing live frames into it while the Space transition
//! runs. `SYSTEMLESS_SYSTEM_FULLSCREEN_ANIMATION=1` keeps AppKit's own
//! animation, for comparison.

use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::NSRect;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_char;
use winit::window::Window;

thread_local! {
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
    /// Each window's frame before it entered full screen, to return to.
    static WINDOWED_FRAMES: RefCell<HashMap<usize, NSRect>> = RefCell::new(HashMap::new());
}

#[link(name = "objc")]
extern "C" {
    fn class_addMethod(
        class: *const AnyClass,
        selector: Sel,
        imp: Imp,
        types: *const c_char,
    ) -> Bool;
}

/// `customWindowsToEnterFullScreenForWindow:` (@@:@): the window itself.
unsafe extern "C" fn windows_to_enter(_: &AnyObject, _: Sel, window: &AnyObject) -> *mut AnyObject {
    msg_send![class!(NSArray), arrayWithObject: window]
}

/// `window:startCustomAnimationToEnterFullScreenWithDuration:` (v@:@d).
unsafe extern "C" fn start_enter(_: &AnyObject, _: Sel, window: &AnyObject, _duration: f64) {
    let windowed: NSRect = msg_send![window, frame];
    WINDOWED_FRAMES.with(|frames| {
        frames
            .borrow_mut()
            .insert(window as *const AnyObject as usize, windowed)
    });
    let screen: *mut AnyObject = msg_send![window, screen];
    if let Some(screen) = screen.as_ref() {
        let full: NSRect = msg_send![screen, frame];
        let _: () = msg_send![window, setFrame: full, display: Bool::YES];
    }
}

/// `customWindowsToExitFullScreenForWindow:` (@@:@): the window, when its
/// windowed frame is known; otherwise nil, so AppKit animates as usual (a
/// window that started in full screen has no frame to return to).
unsafe extern "C" fn windows_to_exit(_: &AnyObject, _: Sel, window: &AnyObject) -> *mut AnyObject {
    let known = WINDOWED_FRAMES
        .with(|frames| frames.borrow().contains_key(&(window as *const AnyObject as usize)));
    if known {
        msg_send![class!(NSArray), arrayWithObject: window]
    } else {
        std::ptr::null_mut()
    }
}

/// `window:startCustomAnimationToExitFullScreenWithDuration:` (v@:@d).
unsafe extern "C" fn start_exit(_: &AnyObject, _: Sel, window: &AnyObject, _duration: f64) {
    let windowed = WINDOWED_FRAMES
        .with(|frames| frames.borrow_mut().remove(&(window as *const AnyObject as usize)));
    if let Some(windowed) = windowed {
        let _: () = msg_send![window, setFrame: windowed, display: Bool::YES];
    }
}

/// Give `window`'s delegate the custom-transition methods. Does nothing when
/// the delegate already implements any of them, so a future winit transition
/// is never replaced.
pub(crate) fn install(window: &Window) {
    if INSTALLED.with(Cell::get)
        || std::env::var_os("SYSTEMLESS_SYSTEM_FULLSCREEN_ANIMATION").is_some()
    {
        return;
    }
    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    // SAFETY: winit owns the NSView, its NSWindow and the window's delegate
    // for the application's lifetime; this runs on AppKit's main thread. The
    // function ABIs match the encodings passed to `class_addMethod`, and the
    // static functions outlive the class they are added to.
    unsafe {
        let view: &AnyObject = handle.ns_view.cast().as_ref();
        let native_window: *mut AnyObject = msg_send![view, window];
        let Some(native_window) = native_window.as_ref() else {
            return;
        };
        let delegate: *mut AnyObject = msg_send![native_window, delegate];
        let Some(delegate) = delegate.as_ref() else {
            return;
        };
        let class = delegate.class();
        let selectors = [
            sel!(customWindowsToEnterFullScreenForWindow:),
            sel!(window:startCustomAnimationToEnterFullScreenWithDuration:),
            sel!(customWindowsToExitFullScreenForWindow:),
            sel!(window:startCustomAnimationToExitFullScreenWithDuration:),
        ];
        if selectors.iter().any(|&selector| class.instance_method(selector).is_some()) {
            return;
        }
        type Windows = unsafe extern "C" fn(&AnyObject, Sel, &AnyObject) -> *mut AnyObject;
        type Start = unsafe extern "C" fn(&AnyObject, Sel, &AnyObject, f64);
        let methods: [(Sel, Imp, &[u8]); 4] = [
            (selectors[0], std::mem::transmute::<Windows, Imp>(windows_to_enter), b"@@:@\0"),
            (selectors[1], std::mem::transmute::<Start, Imp>(start_enter), b"v@:@d\0"),
            (selectors[2], std::mem::transmute::<Windows, Imp>(windows_to_exit), b"@@:@\0"),
            (selectors[3], std::mem::transmute::<Start, Imp>(start_exit), b"v@:@d\0"),
        ];
        for (selector, imp, types) in methods {
            if !class_addMethod(class, selector, imp, types.as_ptr().cast()).as_bool() {
                eprintln!("[SYSTEMLESS] could not install the live full-screen transition");
                return;
            }
        }
    }
    INSTALLED.with(|installed| installed.set(true));
}

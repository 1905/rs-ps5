//! Boundaries with macOS frameworks and command-line tools.
pub use crate::media::ffmpeg;
use anyhow::{Result, bail};
use std::path::Path;

#[cfg(target_os = "macos")]
pub use mac::*;
#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::{
        ffi::{CStr, CString, c_char, c_void},
        os::unix::ffi::OsStrExt,
    };

    unsafe extern "C" {
        fn ps5_legacy(interactive: bool, data: *mut *mut u8, len: *mut usize) -> i32;
        fn ps5_login(callback: extern "C" fn(*mut c_void, *const c_char), state: *mut c_void);
        fn ps5_close_window();
        fn ps5_drag(path: *const c_char);
        fn ps5_preview(path: *const c_char, dest: *const c_char, video: bool) -> f64;
        fn ps5_remux(src: *const c_char, dest: *const c_char) -> bool;
    }
    fn path(p: &Path) -> Result<CString> {
        Ok(CString::new(p.as_os_str().as_bytes())?)
    }

    pub fn legacy_session(interactive: bool) -> Result<Option<Vec<u8>>> {
        let mut bytes = std::ptr::null_mut();
        let mut len = 0;
        // SAFETY: ps5_legacy gives us a malloc'ed copy only on status 0.
        match unsafe { ps5_legacy(interactive, &mut bytes, &mut len) } {
            -25300 => Ok(None),
            0 if !bytes.is_null() => unsafe {
                let data = std::slice::from_raw_parts(bytes, len).to_vec();
                libc::free(bytes.cast());
                Ok(Some(data))
            },
            code => bail!(
                "Cannot migrate Keychain sign-in ({code}). Open PS5 Captures and allow access."
            ),
        }
    }

    pub fn login<F: FnOnce(Option<String>) + Send + 'static>(done: F) {
        extern "C" fn finish<F: FnOnce(Option<String>)>(state: *mut c_void, raw: *const c_char) {
            // SAFETY: the panel completes exactly once, with a borrowed string or null on cancel.
            let callback = unsafe { Box::from_raw(state.cast::<F>()) };
            let value = if raw.is_null() {
                None
            } else {
                Some(
                    unsafe { CStr::from_ptr(raw) }
                        .to_string_lossy()
                        .into_owned(),
                )
            };
            callback(value);
        }
        // SAFETY: the callback owns the box until finish is called.
        unsafe { ps5_login(finish::<F>, Box::into_raw(Box::new(done)).cast()) }
    }
    pub fn close_window() {
        // SAFETY: the bridge dispatches to AppKit's main queue.
        unsafe { ps5_close_window() }
    }
    pub fn drag(file: &Path) {
        if let Ok(p) = path(file) {
            // SAFETY: AppKit copies the path before returning.
            unsafe { ps5_drag(p.as_ptr()) }
        }
    }
    pub fn preview(src: &Path, dest: &Path, video: bool) -> Result<f64> {
        // SAFETY: both path buffers outlive the synchronous operation.
        Ok(unsafe { ps5_preview(path(src)?.as_ptr(), path(dest)?.as_ptr(), video) })
    }
    pub fn remux(src: &Path, dest: &Path) -> Result<()> {
        // SAFETY: both path buffers outlive the synchronous operation.
        if unsafe { ps5_remux(path(src)?.as_ptr(), path(dest)?.as_ptr()) } {
            Ok(())
        } else {
            bail!("AVFoundation could not convert this clip. Install ffmpeg and retry.")
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn legacy_session(_: bool) -> Result<Option<Vec<u8>>> {
    Ok(None)
}
#[cfg(not(target_os = "macos"))]
pub fn remux(_: &Path, _: &Path) -> Result<()> {
    bail!("Install ffmpeg to convert clips")
}
#[cfg(not(target_os = "macos"))]
pub fn drag(_: &Path) {}

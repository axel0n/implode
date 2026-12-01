//! Minimal raw-WASM bridge for browser-side `.vdx` decompression.
//!
//! No wasm-bindgen: the page allocates a buffer, copies the container bytes into
//! it, calls `decompress`, and reads the returned pointer/length. The JS glue is
//! deliberately tiny so the browser package stays dependency-free.

use std::slice;
use std::sync::Mutex;

static OUTPUT: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static ERROR: Mutex<Vec<u8>> = Mutex::new(Vec::new());

#[no_mangle]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    let mut buffer = Vec::<u8>::with_capacity(len);
    let pointer = buffer.as_mut_ptr();
    std::mem::forget(buffer);
    pointer
}

/// # Safety
/// `pointer` and `len` must describe a buffer previously returned by [`alloc`].
#[no_mangle]
pub unsafe extern "C" fn dealloc(pointer: *mut u8, len: usize) {
    if !pointer.is_null() {
        drop(Vec::from_raw_parts(pointer, len, len));
    }
}

/// Decode a `.vdx` buffer. Returns the output length, or 0 on failure.
///
/// # Safety
/// `pointer` and `len` must describe readable memory.
#[no_mangle]
pub unsafe extern "C" fn decompress(pointer: *const u8, len: usize) -> usize {
    let bytes = slice::from_raw_parts(pointer, len);
    let options = implode_core::parallel::DecompressOptions {
        threads: 1,
        verify_checksum: true,
        // The browser decodes web assets and user-supplied containers. A crafted
        // header must not be able to allocate the tab away.
        max_output_bytes: 64 << 20,
        ..Default::default()
    };
    match implode_core::parallel::decompress(bytes, &options) {
        Ok((data, _)) => {
            let mut output = OUTPUT.lock().unwrap();
            *output = data;
            output.len()
        }
        Err(error) => {
            let mut message = ERROR.lock().unwrap();
            *message = error.to_string().into_bytes();
            0
        }
    }
}

#[no_mangle]
pub extern "C" fn output_ptr() -> *const u8 {
    OUTPUT.lock().unwrap().as_ptr()
}

#[no_mangle]
pub extern "C" fn output_len() -> usize {
    OUTPUT.lock().unwrap().len()
}

#[no_mangle]
pub extern "C" fn error_ptr() -> *const u8 {
    ERROR.lock().unwrap().as_ptr()
}

#[no_mangle]
pub extern "C" fn error_len() -> usize {
    ERROR.lock().unwrap().len()
}

/// Decode a `photon-web` context-mixing pack.
///
/// # Safety
/// `pointer` and `len` must describe readable memory.
#[no_mangle]
pub unsafe extern "C" fn cm_decompress(pointer: *const u8, len: usize) -> usize {
    let bytes = slice::from_raw_parts(pointer, len);
    match photon_web::decompress(bytes) {
        Ok(data) => {
            let mut output = OUTPUT.lock().unwrap();
            *output = data;
            output.len()
        }
        Err(error) => {
            let mut message = ERROR.lock().unwrap();
            *message = format!("{error:?}").into_bytes();
            0
        }
    }
}

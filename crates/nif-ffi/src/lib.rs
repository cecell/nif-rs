//! C ABI over `nif-header` for the C++ plugin editor. The contract is
//! `include/nif_api.h` plus the exports below; JSON schema in `README.md`.
//!
//! Every exported function wraps its body in `catch_unwind`, keeps no global
//! mutable state, and is safe to call from several threads at once.

pub mod inspect;

use std::alloc::{Layout, alloc, dealloc};
use std::os::raw::c_char;
use std::panic::{AssertUnwindSafe, catch_unwind};

use inspect::{InspectError, code};

/// Version string returned by `nif_version` (NUL-terminated).
pub const VERSION_STR: &str = concat!("nif-ffi ", env!("CARGO_PKG_VERSION"));
static VERSION_C: &str = concat!("nif-ffi ", env!("CARGO_PKG_VERSION"), "\0");

/// Library allocations carry a 16-byte prefix holding the total size so that
/// `nif_free(void*)` needs no length (and Batch C byte buffers share it).
const PREFIX: usize = 16;
const ALIGN: usize = 16;

/// Allocate `bytes` + a trailing NUL (so text is a valid C string) behind the
/// size prefix. Returns the user pointer, or null on allocation failure.
fn lib_alloc(bytes: &[u8]) -> *mut u8 {
    let total = match bytes.len().checked_add(PREFIX + 1) {
        Some(t) => t,
        None => return std::ptr::null_mut(),
    };
    let Ok(layout) = Layout::from_size_align(total, ALIGN) else {
        return std::ptr::null_mut();
    };
    // SAFETY: layout has non-zero size; we write only within [0, total).
    unsafe {
        let base = alloc(layout);
        if base.is_null() {
            return base;
        }
        (base as *mut usize).write(total);
        let user = base.add(PREFIX);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), user, bytes.len());
        user.add(bytes.len()).write(0);
        user
    }
}

fn set_err(err: *mut *mut c_char, msg: &str) {
    if !err.is_null() {
        // SAFETY: caller passed a valid `char**` (or null, handled above).
        unsafe { *err = lib_alloc(msg.as_bytes()) as *mut c_char };
    }
}

/// Inspect a NIF held in memory.
///
/// # Safety
/// `buf` must be NULL or point to `len` readable bytes; `out_json` and `err`
/// must each be NULL or point to a writable `char*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nif_inspect(
    buf: *const u8,
    len: usize,
    what_flags: u32,
    out_json: *mut *mut c_char,
    err: *mut *mut c_char,
) -> i32 {
    // SAFETY: out-params are valid-or-null per the contract above.
    unsafe {
        if !out_json.is_null() {
            *out_json = std::ptr::null_mut();
        }
        if !err.is_null() {
            *err = std::ptr::null_mut();
        }
    }
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<String, InspectError> {
        if out_json.is_null() {
            return Err(InspectError {
                code: code::INVALID_ARG,
                message: "out_json is NULL".into(),
            });
        }
        if buf.is_null() || len == 0 {
            return Err(InspectError {
                code: code::INVALID_ARG,
                message: "buf is NULL or len is 0".into(),
            });
        }
        // Size limit BEFORE forming the slice: a slice longer than isize::MAX
        // is undefined behaviour even if never read.
        inspect::check_len(len)?;
        // SAFETY: non-null, `len` readable bytes per the contract, len <= 1 GiB.
        let slice = unsafe { std::slice::from_raw_parts(buf, len) };
        let value = inspect::inspect(slice, what_flags)?;
        serde_json::to_string(&value).map_err(|e| InspectError {
            code: code::PANIC,
            message: format!("json serialisation failed: {e}"),
        })
    }));
    match result {
        Ok(Ok(json)) => {
            let p = lib_alloc(json.as_bytes());
            if p.is_null() {
                set_err(err, "out of memory");
                return code::PANIC;
            }
            // SAFETY: out_json was checked non-null inside the closure on this path.
            unsafe { *out_json = p as *mut c_char };
            code::OK
        }
        Ok(Err(e)) => {
            set_err(err, &e.message);
            e.code
        }
        Err(_) => {
            set_err(err, "internal panic caught at the FFI boundary");
            code::PANIC
        }
    }
}

/// Free memory returned by this library. `nif_free(NULL)` is a no-op.
///
/// # Safety
/// `p` must be NULL or a pointer previously returned by this library and not
/// yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nif_free(p: *mut std::ffi::c_void) {
    if p.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `p` came from `lib_alloc`, which put the total size 16 bytes before it.
        unsafe {
            let base = (p as *mut u8).sub(PREFIX);
            let total = (base as *const usize).read();
            dealloc(base, Layout::from_size_align_unchecked(total, ALIGN));
        }
    }));
}

/// Static NUL-terminated version string, e.g. `"nif-ffi 1.0.0"`.
#[unsafe(no_mangle)]
pub extern "C" fn nif_version() -> *const c_char {
    VERSION_C.as_ptr() as *const c_char
}

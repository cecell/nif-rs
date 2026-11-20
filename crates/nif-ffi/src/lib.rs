//! C ABI over `nif-header` for the C++ plugin editor. The contract is
//! `include/nif_api.h` plus the exports below; JSON schema in `README.md`.
//!
//! Every exported function wraps its body in `catch_unwind`, keeps no global
//! mutable state, and is safe to call from several threads at once.

mod geom;
pub mod inspect;
pub mod intersect;
pub mod replace;
pub mod vbo;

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

/// Replace whole strings in a NIF held in memory. See `README.md`.
///
/// # Safety
/// `buf` must be NULL or point to `len` readable bytes; `map_json` must be
/// NULL or a NUL-terminated string; `out_buf`, `out_len`, `out_report_json`
/// and `err` must each be NULL or point to a writable object of their type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nif_replace_strings(
    buf: *const u8,
    len: usize,
    map_json: *const c_char,
    out_buf: *mut *mut u8,
    out_len: *mut usize,
    out_report_json: *mut *mut c_char,
    err: *mut *mut c_char,
) -> i32 {
    // SAFETY: out-params are valid-or-null per the contract above.
    unsafe {
        if !out_buf.is_null() {
            *out_buf = std::ptr::null_mut();
        }
        if !out_len.is_null() {
            *out_len = 0;
        }
        if !out_report_json.is_null() {
            *out_report_json = std::ptr::null_mut();
        }
        if !err.is_null() {
            *err = std::ptr::null_mut();
        }
    }
    let result = catch_unwind(AssertUnwindSafe(
        || -> Result<replace::Replaced, InspectError> {
            let invalid = |m: &str| InspectError {
                code: code::INVALID_ARG,
                message: m.into(),
            };
            if out_buf.is_null() || out_len.is_null() {
                return Err(invalid("out_buf or out_len is NULL"));
            }
            if buf.is_null() || len == 0 {
                return Err(invalid("buf is NULL or len is 0"));
            }
            if map_json.is_null() {
                return Err(invalid("map_json is NULL"));
            }
            inspect::check_len(len)?;
            // SAFETY: NUL-terminated per the contract.
            let map = unsafe { std::ffi::CStr::from_ptr(map_json) };
            let map = map.to_str().map_err(|_| InspectError {
                code: code::INVALID_MAP,
                message: "map_json is not valid UTF-8".into(),
            })?;
            // SAFETY: non-null, `len` readable bytes per the contract, len <= 1 GiB.
            let slice = unsafe { std::slice::from_raw_parts(buf, len) };
            replace::replace_strings(slice, map)
        },
    ));
    match result {
        Ok(Ok(r)) => {
            let report = serde_json::to_string(&r.report).unwrap_or_default();
            let b = lib_alloc(&r.bytes);
            let j = lib_alloc(report.as_bytes());
            if b.is_null() || j.is_null() {
                // SAFETY: pointers are null or fresh lib_alloc results.
                unsafe {
                    nif_free(b as *mut std::ffi::c_void);
                    nif_free(j as *mut std::ffi::c_void);
                }
                set_err(err, "out of memory");
                return code::PANIC;
            }
            // SAFETY: out_buf / out_len were checked non-null inside the closure.
            unsafe {
                *out_buf = b;
                *out_len = r.bytes.len();
                if out_report_json.is_null() {
                    nif_free(j as *mut std::ffi::c_void);
                } else {
                    *out_report_json = j as *mut c_char;
                }
            }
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

/// A placed reference (`NifPlacement` in `nif_api.h`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NifPlacement {
    pub pos: [f32; 3],
    /// Radians x / y / z as stored in a plugin REFR `DATA`.
    pub rot: [f32; 3],
    /// `0` means `1.0`.
    pub scale: f32,
}

/// Do two placed meshes intersect, and how much of each lies inside the other?
/// See `README.md`.
///
/// # Safety
/// `a` / `b` must be NULL or point to `a_len` / `b_len` readable bytes; `pa` /
/// `pb` must be NULL (identity) or point to a `NifPlacement`; `options_json`
/// must be NULL or NUL-terminated; `out_json` and `err` must each be NULL or
/// point to a writable `char*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nif_intersect(
    a: *const u8,
    a_len: usize,
    pa: *const NifPlacement,
    b: *const u8,
    b_len: usize,
    pb: *const NifPlacement,
    options_json: *const c_char,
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
        let invalid = |m: &str| InspectError {
            code: code::INVALID_ARG,
            message: m.into(),
        };
        if out_json.is_null() {
            return Err(invalid("out_json is NULL"));
        }
        if a.is_null() || a_len == 0 || b.is_null() || b_len == 0 {
            return Err(invalid("a or b is NULL or has length 0"));
        }
        inspect::check_len(a_len)?;
        inspect::check_len(b_len)?;
        let opts = if options_json.is_null() {
            ""
        } else {
            // SAFETY: NUL-terminated per the contract.
            unsafe { std::ffi::CStr::from_ptr(options_json) }
                .to_str()
                .map_err(|_| InspectError {
                    code: code::INVALID_OPTIONS,
                    message: "options_json is not valid UTF-8".into(),
                })?
        };
        let ident = intersect::Placement {
            pos: [0.0; 3],
            rot: [0.0; 3],
            scale: 0.0,
        };
        let conv = |p: *const NifPlacement| {
            if p.is_null() {
                ident
            } else {
                // SAFETY: non-null, points to a NifPlacement per the contract.
                let p = unsafe { *p };
                intersect::Placement {
                    pos: p.pos,
                    rot: p.rot,
                    scale: p.scale,
                }
            }
        };
        // SAFETY: non-null, lengths <= 1 GiB, readable per the contract.
        let (sa, sb) = unsafe {
            (
                std::slice::from_raw_parts(a, a_len),
                std::slice::from_raw_parts(b, b_len),
            )
        };
        let v = intersect::intersect(sa, &conv(pa), sb, &conv(pb), opts)?;
        serde_json::to_string(&v).map_err(|e| InspectError {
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

/// GPU vertex / index buffers for every shape. See `README.md`.
///
/// # Safety
/// `buf` must be NULL or point to `len` readable bytes; `out_buf`, `out_len`,
/// `out_layout_json` and `err` must each be NULL or point to a writable object
/// of their type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nif_vbo(
    buf: *const u8,
    len: usize,
    flags: u32,
    out_buf: *mut *mut u8,
    out_len: *mut usize,
    out_layout_json: *mut *mut c_char,
    err: *mut *mut c_char,
) -> i32 {
    // SAFETY: out-params are valid-or-null per the contract above.
    unsafe {
        if !out_buf.is_null() {
            *out_buf = std::ptr::null_mut();
        }
        if !out_len.is_null() {
            *out_len = 0;
        }
        if !out_layout_json.is_null() {
            *out_layout_json = std::ptr::null_mut();
        }
        if !err.is_null() {
            *err = std::ptr::null_mut();
        }
    }
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<vbo::Vbo, InspectError> {
        let invalid = |m: &str| InspectError {
            code: code::INVALID_ARG,
            message: m.into(),
        };
        if out_buf.is_null() || out_len.is_null() || out_layout_json.is_null() {
            return Err(invalid("out_buf, out_len or out_layout_json is NULL"));
        }
        if buf.is_null() || len == 0 {
            return Err(invalid("buf is NULL or len is 0"));
        }
        inspect::check_len(len)?;
        // SAFETY: non-null, `len` readable bytes per the contract, len <= 1 GiB.
        let slice = unsafe { std::slice::from_raw_parts(buf, len) };
        vbo::vbo(slice, flags)
    }));
    match result {
        Ok(Ok(r)) => {
            let layout = serde_json::to_string(&r.layout).unwrap_or_default();
            let b = lib_alloc(&r.blob);
            let j = lib_alloc(layout.as_bytes());
            if b.is_null() || j.is_null() {
                // SAFETY: pointers are null or fresh lib_alloc results.
                unsafe {
                    nif_free(b as *mut std::ffi::c_void);
                    nif_free(j as *mut std::ffi::c_void);
                }
                set_err(err, "out of memory");
                return code::PANIC;
            }
            // SAFETY: all three out-params were checked non-null inside the closure.
            unsafe {
                *out_buf = b;
                *out_len = r.blob.len();
                *out_layout_json = j as *mut c_char;
            }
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

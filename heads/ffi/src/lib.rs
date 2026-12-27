//! C ABI over the engine. `include/bundle_fairy.h` is the contract; keep both
//! in step and bump `BF_ABI_VERSION` on any breaking change.
//!
//! This is the only crate allowed to use `unsafe`.

use std::{
    ffi::{CStr, c_char},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr, slice,
};

use engine::{Error, Limits, TargetProfile};

pub const BF_ABI_VERSION: u32 = 1;

pub const BF_OK: i32 = 0;
pub const BF_INVALID_ARGUMENT: i32 = 1;
pub const BF_MALFORMED: i32 = 2;
pub const BF_UNSUPPORTED: i32 = 3;
pub const BF_LIMIT_EXCEEDED: i32 = 4;
pub const BF_INTERNAL: i32 = 5;

/// Opaque to callers.
pub struct BfResult {
    status: i32,
    data: Vec<u8>,
    /// JSON on success, a plain message on failure. Always UTF-8.
    text: String,
}

type Outcome = Result<(Vec<u8>, String), (i32, String)>;

#[unsafe(no_mangle)]
pub extern "C" fn bf_abi_version() -> u32 {
    BF_ABI_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_translator_revision() -> u32 {
    engine::TRANSLATOR_REVISION
}

/// # Safety
/// `input` must be readable for `input_len` bytes, or null with length zero.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_inspect(input: *const u8, input_len: usize) -> *mut BfResult {
    guard(|| {
        // SAFETY: guaranteed by the caller.
        let input = unsafe { bytes(input, input_len) }?;
        let inspection = engine::inspect(input, &Limits::default()).map_err(failure)?;
        Ok((Vec::new(), json(&inspection)?))
    })
}

/// # Safety
/// As [`bf_inspect`]; `target` must also be a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_convert(
    input: *const u8,
    input_len: usize,
    target: *const c_char,
) -> *mut BfResult {
    guard(|| {
        // SAFETY: guaranteed by the caller.
        let input = unsafe { bytes(input, input_len) }?;
        // SAFETY: guaranteed by the caller.
        let target = unsafe { profile(target) }?;
        let output = engine::convert(input, target, &Limits::default()).map_err(failure)?;
        let report = json(&output.report)?;
        Ok((output.bytes, report))
    })
}

/// Describes a PC Custom Avatars bundle. The data is its cover picture as PNG,
/// empty if it has none.
///
/// # Safety
/// As [`bf_inspect`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_describe_avatar(input: *const u8, input_len: usize) -> *mut BfResult {
    guard(|| {
        // SAFETY: guaranteed by the caller.
        let input = unsafe { bytes(input, input_len) }?;
        let avatar = engine::describe_avatar(input, &Limits::default()).map_err(failure)?;
        let cover = avatar.cover_png.unwrap_or_default();
        Ok((cover, json(&avatar.description)?))
    })
}

/// The text is the key itself, not JSON.
///
/// # Safety
/// As [`bf_convert`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_cache_key(
    input: *const u8,
    input_len: usize,
    target: *const c_char,
) -> *mut BfResult {
    guard(|| {
        // SAFETY: guaranteed by the caller.
        let input = unsafe { bytes(input, input_len) }?;
        // SAFETY: guaranteed by the caller.
        let target = unsafe { profile(target) }?;
        Ok((Vec::new(), engine::cache_key(input, target)))
    })
}

/// # Safety
/// `result` must be null or a live result from this library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_result_status(result: *const BfResult) -> i32 {
    // SAFETY: guaranteed by the caller.
    unsafe { result.as_ref() }.map_or(BF_INVALID_ARGUMENT, |result| result.status)
}

/// # Safety
/// As [`bf_result_status`]; `len` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_result_data(result: *const BfResult, len: *mut usize) -> *const u8 {
    // SAFETY: guaranteed by the caller.
    unsafe { view(result.as_ref().map(|result| result.data.as_slice()), len) }
}

/// # Safety
/// As [`bf_result_data`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_result_text(result: *const BfResult, len: *mut usize) -> *const u8 {
    // SAFETY: guaranteed by the caller.
    unsafe { view(result.as_ref().map(|result| result.text.as_bytes()), len) }
}

/// # Safety
/// `result` must be null or a live result, and must not be used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_result_free(result: *mut BfResult) {
    if !result.is_null() {
        // SAFETY: created by `Box::into_raw` in `guard`, freed once.
        drop(unsafe { Box::from_raw(result) });
    }
}

/// Runs `work` without letting a panic unwind into foreign code.
fn guard(work: impl FnOnce() -> Outcome) -> *mut BfResult {
    let outcome = catch_unwind(AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err((BF_INTERNAL, "internal panic".into())));
    let (status, data, text) = match outcome {
        Ok((data, text)) => (BF_OK, data, text),
        Err((status, message)) => (status, Vec::new(), message),
    };
    Box::into_raw(Box::new(BfResult { status, data, text }))
}

unsafe fn bytes<'a>(input: *const u8, len: usize) -> Result<&'a [u8], (i32, String)> {
    if len == 0 {
        return Ok(&[]);
    }
    if input.is_null() || len > isize::MAX as usize {
        return Err((BF_INVALID_ARGUMENT, "invalid input buffer".into()));
    }
    // SAFETY: non-null, in range, and readable as guaranteed by the caller.
    Ok(unsafe { slice::from_raw_parts(input, len) })
}

/// # Safety
/// `target` must be null or a NUL-terminated string.
unsafe fn profile(target: *const c_char) -> Result<&'static TargetProfile, (i32, String)> {
    if target.is_null() {
        return Err((BF_INVALID_ARGUMENT, "target is null".into()));
    }
    // SAFETY: non-null, and NUL-terminated as guaranteed by the caller.
    let target = unsafe { CStr::from_ptr(target) }.to_string_lossy();
    TargetProfile::by_id(&target).map_err(failure)
}

unsafe fn view(bytes: Option<&[u8]>, len: *mut usize) -> *const u8 {
    if !len.is_null() {
        // SAFETY: writable as guaranteed by the caller.
        unsafe { len.write(bytes.map_or(0, <[u8]>::len)) };
    }
    bytes.map_or(ptr::null(), <[u8]>::as_ptr)
}

fn json(value: &impl serde::Serialize) -> Result<String, (i32, String)> {
    serde_json::to_string(value).map_err(|error| (BF_INTERNAL, error.to_string()))
}

fn failure(error: Error) -> (i32, String) {
    let status = match &error {
        Error::Malformed(_) => BF_MALFORMED,
        Error::Unsupported(_) => BF_UNSUPPORTED,
        Error::LimitExceeded(_) => BF_LIMIT_EXCEEDED,
        Error::UnknownProfile(_) => BF_INVALID_ARGUMENT,
        _ => BF_INTERNAL,
    };
    (status, error.to_string())
}

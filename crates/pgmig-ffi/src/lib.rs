//! pgmig over a C ABI, for the Go package and other language bindings.
//!
//! One command function, [`pgmig_call`], takes a JSON request envelope --
//! `{"method": "schema_diff", "params": {...}}` -- and returns a JSON
//! response envelope: `{"result": ...}` on success, `{"error": {...}}` on
//! failure. Method names and request/response shapes are exactly those of
//! [`pgmig::api`]; errors are its [`ApiError`]s, so a failure carries the
//! same `code`, `message` and SQLSTATE the library reports.
//!
//! Ownership: every buffer [`pgmig_call`] returns is the caller's and is
//! released exactly once with [`pgmig_free`] (`pgmig_free(null)` does
//! nothing). [`pgmig_version`]'s string is borrowed and is never freed.
//! A null or non-UTF-8 request, malformed JSON, an unknown method or a
//! malformed request comes back as a `usage` error envelope, not UB, and
//! nothing panics across the boundary. See `pgmig.h` for the C surface.
//!
//! This is the one crate where `unsafe` is allowed (workspace policy): it
//! does raw pointer conversion at the boundary only, and everything past
//! that is the safe `pgmig::api` surface.

// The workspace denies `unsafe_code`; this crate is the one sanctioned
// exception (the C ABI boundary), locally allowed here and nowhere else.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::panic::{AssertUnwindSafe, catch_unwind};

use pgmig::api::{self, ApiError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, from_value};

/// A request as it crosses the ABI: the command's name and its request
/// object, exactly as [`pgmig::api`] serializes them.
#[derive(Debug, Deserialize)]
struct Request {
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

/// The success envelope.
#[derive(Debug, Serialize)]
struct OkResponse {
    result: Value,
}

/// The failure envelope: the command's [`ApiError`], with its SQLSTATE and
/// message verbatim.
#[derive(Debug, Serialize)]
struct ErrResponse {
    error: ApiError,
}

/// Used only if a response cannot even be serialized into a C string.
const FALLBACK: &str = r#"{"error":{"code":"usage","message":"internal error: could not serialize the response","sqlstate":null,"file":null,"line":null,"col":null,"apply":null}}"#;

fn error_json(error: &ApiError) -> String {
    serde_json::to_string(&ErrResponse { error: error.clone() }).unwrap_or_else(|_| FALLBACK.to_owned())
}

/// Deserialize `params` as a command's request, run the command, and
/// serialize its response. A request that does not fit the command's shape
/// is a `usage` error, as the CLI reports it.
fn call<T, R>(params: Value, run: impl FnOnce(&T) -> Result<R, ApiError>) -> Result<Value, ApiError>
where
    T: serde::de::DeserializeOwned,
    R: Serialize,
{
    let request: T = from_value(params).map_err(|e| ApiError::usage(format!("invalid request: {e}")))?;
    let response = run(&request)?;
    serde_json::to_value(response).map_err(|e| ApiError::usage(format!("could not serialize the response: {e}")))
}

/// Run one named command on its request object. The method names are the
/// `pgmig::api` functions' names,snake_cased as their callers name them.
fn dispatch(method: &str, params: Value) -> Result<Value, ApiError> {
    match method {
        "schema_diff" => call(params, api::schema_diff),
        "schema_inspect" => call(params, api::schema_inspect),
        "schema_fingerprint" => call(params, api::schema_fingerprint),
        "schema_validate" => call(params, api::schema_validate),
        "schema_test" => call(params, api::schema_test),
        "schema_fmt" => call(params, api::schema_fmt),
        "schema_stats" => call(params, api::schema_stats),
        "schema_diagram" => call(params, api::schema_diagram),
        "schema_plan_apply" => call(params, api::schema_plan_apply),
        "schema_plan_clean" => call(params, api::schema_plan_clean),
        "edit_plan" => call(params, api::edit_plan),
        "schema_plan" => call(params, api::schema_plan),
        "schema_check_saved" => call(params, api::schema_check_saved),
        "schema_verify" => call(params, api::schema_verify),
        "check_policy" => call(params, api::check_policy),
        "apply" => call(params, api::apply),
        "apply_saved" => call(params, api::apply_saved),
        "migrate_hash" => call(params, api::migrate_hash),
        "migrate_validate" => call(params, api::migrate_validate),
        "migrate_test" => call(params, api::migrate_test),
        "migrate_diff" => call(params, api::migrate_diff),
        "migrate_new" => call(params, api::migrate_new),
        "migrate_apply" => call(params, api::migrate_apply),
        "migrate_rollout" => call(params, api::migrate_rollout),
        "migrate_ls" => call(params, api::migrate_ls),
        "migrate_show" => call(params, api::migrate_show),
        "migrate_edit" => call(params, api::migrate_edit),
        "migrate_rm" => call(params, api::migrate_rm),
        "migrate_rebase" => call(params, api::migrate_rebase),
        "migrate_baseline" => call(params, api::migrate_baseline),
        "migrate_checkpoint" => call(params, api::migrate_checkpoint),
        "migrate_status" => call(params, api::migrate_status),
        "migrate_set" => call(params, api::migrate_set),
        "migrate_down" => call(params, api::migrate_down),
        "drift_check" => call(params, api::drift_check),
        "config_validate" => call(params, api::config_validate),
        _ => Err(ApiError::usage(format!("unknown method {method:?}"))),
    }
}

/// One request in, one response out, as plain strings: parse the envelope,
/// dispatch, and wrap the outcome. Never fails to produce a document.
fn handle_request(input: &str) -> String {
    let request: Request = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(&ApiError::usage(format!("invalid request JSON: {e}"))),
    };
    match dispatch(&request.method, request.params.unwrap_or(Value::Null)) {
        Ok(result) => serde_json::to_string(&OkResponse { result }).unwrap_or_else(|_| FALLBACK.to_owned()),
        Err(e) => error_json(&e),
    }
}

fn request_string(ptr: *const c_char) -> Result<String, ApiError> {
    if ptr.is_null() {
        return Err(ApiError::usage("pgmig_call: request is null"));
    }
    // SAFETY: the caller promises a NUL-terminated string (or null, handled
    // above); it is only read here, and only borrowed for this call.
    let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
    std::str::from_utf8(bytes).map(str::to_owned).map_err(|_| ApiError::usage("pgmig_call: request is not valid UTF-8"))
}

fn string_to_c(s: String) -> *mut c_char {
    match CString::new(s) {
        Ok(s) => s.into_raw(),
        // JSON escapes interior NULs, so this is unreachable in practice;
        // answer with a fixed error document rather than null.
        Err(_) => CString::new(FALLBACK).map_or(std::ptr::null_mut(), CString::into_raw),
    }
}

const VERSION: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();

/// The pgmig version this library was built from (e.g. `"0.1.0"`).
///
/// Borrowed: the string belongs to the library, is valid for the life of
/// the process, and must never be passed to [`pgmig_free`].
#[unsafe(no_mangle)]
pub extern "C" fn pgmig_version() -> *const c_char {
    VERSION.as_ptr().cast()
}

/// Run one pgmig command.
///
/// `request` is a NUL-terminated UTF-8 JSON envelope,
/// `{"method": <name>, "params": <request object>}`, with the method names
/// and shapes of [`pgmig::api`]. It is borrowed for the call only.
///
/// Returns a NUL-terminated UTF-8 JSON envelope owned by the caller --
/// `{"result": ...}` or `{"error": <ApiError>}` -- to be released exactly
/// once with [`pgmig_free`]. A null or non-UTF-8 `request`, malformed
/// JSON, an unknown method, or a bad request shape comes back as a
/// `usage` error envelope. Returns null only if the response itself
/// cannot be allocated.
#[unsafe(no_mangle)]
pub extern "C" fn pgmig_call(request: *const c_char) -> *mut c_char {
    let json = catch_unwind(AssertUnwindSafe(|| match request_string(request) {
        Ok(s) => handle_request(&s),
        Err(e) => error_json(&e),
    }))
    .unwrap_or_else(|_| error_json(&ApiError::usage("internal error: pgmig panicked")));
    string_to_c(json)
}

/// Release a buffer returned by [`pgmig_call`]. `null` does nothing.
///
/// Only buffers from `pgmig_call` may be freed here, and each exactly
/// once; the string from [`pgmig_version`] is borrowed and must not be.
///
/// # Safety
///
/// `ptr` must be null or a buffer returned by [`pgmig_call`] that has not
/// been freed yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgmig_free(ptr: *mut c_char) {
    if ptr.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller promises `ptr` is a buffer `pgmig_call`
        // returned and has not been freed; reclaiming it as a CString is
        // the exact inverse of `into_raw` there.
        drop(unsafe { CString::from_raw(ptr) });
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A directory under the system temp dir with `from.sql` and `to.sql`
    /// (cleaned up by the caller via the returned path's low-level remove).
    fn sql_dir(name: &str, from: &str, to: &str) -> (PathBuf, String, String) {
        let dir = std::env::temp_dir().join(format!("pgmig-ffi-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let from_path = dir.join("from.sql");
        let to_path = dir.join("to.sql");
        std::fs::write(&from_path, from).expect("from.sql");
        std::fs::write(&to_path, to).expect("to.sql");
        (dir, from_path.display().to_string(), to_path.display().to_string())
    }

    fn diff_request(from: &str, to: &str) -> String {
        format!(
            r#"{{"method":"schema_diff","params":{{"from":{{"kind":"sql","data":"{from}"}},"to":{{"kind":"sql","data":"{to}"}},"shadow":{{"kind":"pgmem"}}}}}}"#
        )
    }

    fn envelope(json: &str) -> Value {
        serde_json::from_str(json).expect("response envelope")
    }

    /// Call the FFI entry point in-process and hand the buffer back the
    /// only way a C caller may: `pgmig_free`.
    fn call_ffi(request: *const c_char) -> String {
        let ptr = pgmig_call(request);
        assert!(!ptr.is_null(), "pgmig_call returned null");
        // SAFETY: pgmig_call promises a NUL-terminated string until freed.
        let text = unsafe { CStr::from_ptr(ptr) }.to_str().expect("response is UTF-8").to_owned();
        // SAFETY: `ptr` is a fresh `pgmig_call` buffer, freed here once.
        unsafe { pgmig_free(ptr) };
        text
    }

    fn call_str(request: &str) -> String {
        let c = CString::new(request).expect("request has no interior NUL");
        call_ffi(c.as_ptr())
    }

    #[test]
    fn version_is_the_crate_version() {
        // SAFETY: pgmig_version promises a borrowed NUL-terminated string.
        let v = unsafe { CStr::from_ptr(pgmig_version()) }.to_str().expect("UTF-8");
        assert_eq!(v, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn diff_through_handle_request() {
        let (dir, from, to) = sql_dir("diff", "-- empty\n", "CREATE TABLE t (id bigint);\n");
        let out = envelope(&handle_request(&diff_request(&from, &to)));
        let _ = std::fs::remove_dir_all(&dir);
        let sql = out["result"]["sql"].as_str().expect("result.sql");
        assert!(sql.contains("CREATE TABLE"), "{sql}");
        assert!(out.get("error").is_none(), "{out}");
    }

    #[test]
    fn diff_through_the_ffi_entry_and_free() {
        let (dir, from, to) = sql_dir("ffi", "-- empty\n", "CREATE TABLE widgets (id bigint);\n");
        let out = envelope(&call_str(&diff_request(&from, &to)));
        let _ = std::fs::remove_dir_all(&dir);
        let sql = out["result"]["sql"].as_str().expect("result.sql");
        assert!(sql.contains("widgets"), "{sql}");
    }

    #[test]
    fn errors_keep_their_code_and_sqlstate() {
        let (dir, from, to) = sql_dir("err", "-- empty\n", "CREATE TABLE t (x nosuchtype);\n");
        let out = envelope(&call_str(&diff_request(&from, &to)));
        let _ = std::fs::remove_dir_all(&dir);
        let err = &out["error"];
        assert_eq!(err["code"], "load", "{out}");
        assert_eq!(err["sqlstate"], "42704", "{out}");
        assert!(err["message"].as_str().expect("message").contains("nosuchtype"), "{out}");
    }

    #[test]
    fn null_request_is_a_usage_error_not_ub() {
        let out = envelope(&call_ffi(std::ptr::null()));
        assert_eq!(out["error"]["code"], "usage", "{out}");
        assert!(out["error"]["message"].as_str().expect("message").contains("null"), "{out}");
    }

    #[test]
    fn invalid_utf8_is_a_usage_error_not_ub() {
        let bytes = [0xff_u8, 0xfe, 0];
        let out = envelope(&call_ffi(bytes.as_ptr().cast()));
        assert_eq!(out["error"]["code"], "usage", "{out}");
        assert!(out["error"]["message"].as_str().expect("message").contains("UTF-8"), "{out}");
    }

    #[test]
    fn malformed_inputs_are_usage_errors() {
        for bad in ["not json", "{}", r#"{"method":1}"#, r#"{"method":"nope","params":{}}"#, r#"{"method":"schema_diff"}"#] {
            let out = envelope(&call_str(bad));
            assert_eq!(out["error"]["code"], "usage", "{bad}: {out}");
        }
    }

    #[test]
    fn free_null_does_nothing() {
        // SAFETY: null is the one pointer pgmig_free promises to accept.
        unsafe { pgmig_free(std::ptr::null_mut()) };
    }

    #[test]
    fn every_method_is_in_the_dispatch_table() {
        // The header documents the methods; keep this list, the match in
        // `dispatch`, and pgmig.h in step. An unknown method is rejected
        // above, so only names the table knows reach a command.
        for method in [
            "schema_diff",
            "schema_inspect",
            "schema_fingerprint",
            "schema_validate",
            "schema_test",
            "schema_fmt",
            "schema_stats",
            "schema_diagram",
            "schema_plan_apply",
            "schema_plan_clean",
            "edit_plan",
            "schema_plan",
            "schema_check_saved",
            "schema_verify",
            "apply",
            "apply_saved",
            "migrate_hash",
            "migrate_validate",
            "migrate_test",
            "migrate_diff",
            "migrate_new",
            "migrate_apply",
            "migrate_rollout",
            "migrate_ls",
            "migrate_show",
            "migrate_edit",
            "migrate_rm",
            "migrate_rebase",
            "migrate_baseline",
            "migrate_checkpoint",
            "migrate_status",
            "migrate_set",
            "migrate_down",
            "drift_check",
            "config_validate",
            "check_policy",
        ] {
            let out = envelope(&handle_request(&format!(r#"{{"method":"{method}","params":{{}}}}"#)));
            let message = out["error"]["message"].as_str().unwrap_or_default().to_owned();
            assert!(!message.contains("unknown method"), "{method} is not dispatched: {out}");
            let listed = include_str!("../pgmig.h").split_whitespace().any(|w| w == method);
            assert!(listed, "pgmig.h does not list {method}");
        }
    }

    /// A function added here without a header declaration fails this test:
    /// every `pgmig_*` exported below must be declared in the checked-in
    /// `pgmig.h` (the header is hand-maintained, this keeps it honest).
    #[test]
    fn header_declares_every_exported_function() {
        let header = include_str!("../pgmig.h");
        let source = include_str!("lib.rs");
        let mut found = 0;
        for line in source.lines() {
            let Some(rest) = line.split("extern \"C\" fn ").nth(1) else { continue };
            let name = rest.split('(').next().expect("signature").trim();
            assert!(name.starts_with("pgmig_"), "unexpected export {name}");
            assert!(header.contains(&format!("{name}(")), "pgmig.h does not declare {name}");
            found += 1;
        }
        assert_eq!(found, 3, "expected pgmig_version, pgmig_call and pgmig_free in lib.rs");
    }
}

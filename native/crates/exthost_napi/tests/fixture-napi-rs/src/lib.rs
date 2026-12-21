//! napi-rs fixture addon for the rust-exthost SC-010 vertical slice.
//!
//! Built at test time by `tests/fixture_napi_rs.rs` and loaded through the production
//! `load_addon` dlopen path. `answer`/`add`/`async_answer` stay inside the supported N-API
//! subset; `probe_out_of_subset` deliberately calls a DEFERRED symbol so the test can assert
//! the FR-006 named error surfaces from a real napi-rs artifact.

#[napi_derive::napi]
pub fn answer() -> i32 {
    42
}

#[napi_derive::napi]
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

#[napi_derive::napi]
pub async fn async_answer() -> napi::Result<i32> {
    Ok(42)
}

/// Call the DEFERRED `napi_run_script` through napi-sys's dyn-symbols table and return its
/// status. The shim's stub must answer `napi_generic_failure` (9) and record
/// `NapiSymbolNotImplemented("napi_run_script")` as the env's extended error.
#[napi_derive::napi]
pub fn probe_out_of_subset(env: napi::Env) -> i32 {
    // SAFETY: `env` is the live env napi-rs passed in; both value arguments may be null because
    // the deferred stub never touches them — it only reports the named FR-006 gap.
    unsafe { napi::sys::napi_run_script(env.raw(), std::ptr::null_mut(), std::ptr::null_mut()) }
}

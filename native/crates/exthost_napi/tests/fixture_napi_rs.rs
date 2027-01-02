//! SC-010 vertical slice, addon half (rust-exthost task 26): a real napi-rs 3.x cdylib built at
//! test time, loaded through the production `load_addon` dlopen path on the shared env. In-subset
//! calls must return correct values; a deliberate out-of-subset call must surface the FR-006
//! `NapiSymbolNotImplemented("<name>")` extended error, proving the DEFERRED stubs reach the
//! host image's global symbol table (build.rs force-references both tables).
//!
//! The fixture crate lives in `tests/fixture-napi-rs/` with its own workspace and lockfile; the
//! prebuilt `.node` is never committed (platform-specific artifact).

// Windows addons use R4's forwarding-DLL design, not this direct dlopen path.
#![cfg(not(windows))]

use std::ffi::CStr;
use std::path::PathBuf;
use std::process::Command;
use std::ptr::null;

use rquickjs::{Context, Function, Object, Runtime, Value};

use exthost_napi::shim::napi_get_last_error_info;
use exthost_napi::{
    load_addon, napi_env, napi_extended_error_info, napi_generic_failure, napi_ok, NapiEnv,
};

/// Build the fixture crate in release mode with its committed lockfile, into its own target
/// directory so it never locks against the outer build.
fn build_fixture() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fixture = manifest_dir.join("tests/fixture-napi-rs");
    let target = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("crate is two levels below native/")
        .join("target/fixture-napi-rs");
    let output = Command::new("cargo")
        .args(["build", "--release", "--locked"])
        .arg("--manifest-path")
        .arg(fixture.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", &target)
        .output()
        .expect("spawn cargo for the napi-rs fixture build");
    assert!(
        output.status.success(),
        "napi-rs fixture build failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    target.join("release").join(format!("{}napi_rs_fixture{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX))
}

/// Fetch the env's last-error message as an owned string.
fn last_error_message(env: napi_env) -> String {
    let mut info: *const napi_extended_error_info = null();
    assert_eq!(napi_get_last_error_info(env, &mut info), napi_ok);
    // SAFETY: napi_get_last_error_info returned napi_ok, so info points at the env's stored
    // extended error info; error_message is NUL-terminated and owned by the live env.
    unsafe {
        if info.is_null() || (*info).error_message.is_null() {
            return String::new();
        }
        CStr::from_ptr((*info).error_message)
            .to_string_lossy()
            .into_owned()
    }
}

#[test]
fn napi_rs_prebuild_loads_in_subset_and_names_out_of_subset() {
    let path = build_fixture();
    assert!(path.exists(), "fixture cdylib missing at {}", path.display());

    let runtime = Runtime::new().expect("QuickJS runtime");
    let context = Context::full(&runtime).expect("QuickJS context");
    let env = Box::into_raw(Box::new(NapiEnv::new(runtime, context))) as napi_env;

    // SAFETY: `path` is the freshly built napi-rs cdylib and `env` is the live shared env.
    let addon = unsafe { load_addon(&path, env) }.expect("load napi-rs fixture addon");
    let exports = addon.exports;
    assert!(!exports.is_null(), "register returned a null exports object");

    // SAFETY: env is the live boxed env created above.
    let env_ref = unsafe { exthost_napi::state::env_from_raw(env) }.expect("env_from_raw");
    // SAFETY: env is live for the call.
    let status = unsafe {
        (*env_ref).with_ctx(|env, ctx| {
            let exports_v = env.restore(ctx, exports)?;
            let obj = Object::from_value(exports_v).map_err(|_| napi_generic_failure)?;

            // In-subset calls return correct values.
            let answer: Value = obj.get("answer").map_err(|_| napi_generic_failure)?;
            let out = Function::from_value(answer)
                .map_err(|_| napi_generic_failure)?
                .call::<_, Value>(())
                .map_err(|_| napi_generic_failure)?;
            assert_eq!(out.as_int(), Some(42), "answer() should be 42");

            let add: Value = obj.get("add").map_err(|_| napi_generic_failure)?;
            let out = Function::from_value(add)
                .map_err(|_| napi_generic_failure)?
                .call::<_, Value>((20, 22))
                .map_err(|_| napi_generic_failure)?;
            assert_eq!(out.as_int(), Some(42), "add(20, 22) should be 42");

            // The async entry point registers as a plain function (task 25's C fixture covers
            // the async-work round-trip itself).
            let async_answer: Value = obj.get("asyncAnswer").map_err(|_| napi_generic_failure)?;
            assert!(
                Function::from_value(async_answer).is_ok(),
                "asyncAnswer must be callable"
            );

            // Out-of-subset call: the DEFERRED stub must answer napi_generic_failure…
            let probe: Value = obj
                .get("probeOutOfSubset")
                .map_err(|_| napi_generic_failure)?;
            let out = Function::from_value(probe)
                .map_err(|_| napi_generic_failure)?
                .call::<_, Value>(())
                .map_err(|_| napi_generic_failure)?;
            assert_eq!(
                out.as_int(),
                Some(napi_generic_failure),
                "probe_out_of_subset() should return the deferred status"
            );
            Ok(napi_ok)
        })
    };
    assert_eq!(status, napi_ok, "with_ctx body failed");

    // …and the env's extended error names the missing symbol (FR-006).
    assert_eq!(
        last_error_message(env),
        "N-API symbol napi_run_script is not implemented"
    );
}

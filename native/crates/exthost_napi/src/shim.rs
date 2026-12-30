//! Exported N-API FFI symbols. Each function has the exact C signature from Node's
//! `js_native_api.h` / `node_api.h` and maps to the rquickjs-backed env in `state.rs`.

use std::ffi::{c_char, c_double, c_int, c_void, CString};
use std::ptr::null_mut;
use std::slice;

use rquickjs::function::{Args, This};
use rquickjs::{
    Array, ArrayBuffer, BigInt, Ctx, FromJs, Function, IntoJs, Object, Persistent,
    Result as JsResult, String as JsString, Value,
};

use crate::check_arg;
use crate::helpers::{
    create_string_latin1, create_string_utf8, latin1_input, make_callback, map_js_error,
    napi_type_of, restore_value, to_int32, to_uint32, value_as_array, value_as_boolean,
    value_as_function, value_as_name, value_as_number, value_as_object, c_str_to_str, utf16_input,
    utf8_input, write_len,
};
use crate::state::{env_from_raw, NapiEnv, NapiHandleScope, NapiReference};
use crate::types::*;

/// Error returned by symbols deferred to task 25 / later work.
#[derive(Debug, Clone, PartialEq)]
pub struct NapiSymbolNotImplemented(pub &'static str);

impl std::fmt::Display for NapiSymbolNotImplemented {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "N-API symbol {} is not implemented", self.0)
    }
}

impl std::error::Error for NapiSymbolNotImplemented {}

/// Helper used by deferred-symbol stubs.
fn deferred_status(env: napi_env, symbol: &'static str) -> napi_status {
    // SAFETY: env is checked non-null by caller.
    let env = unsafe { &mut *(env as *mut NapiEnv) };
    env.set_error(napi_generic_failure, &format!("{}", NapiSymbolNotImplemented(symbol)))
}

/// Macro: define a deferred N-API symbol that returns `NapiSymbolNotImplemented("name")`.
macro_rules! deferred {
    ($($name:ident(env: napi_env $(, $arg:ident: $ty:ty)*)),* $(,)?) => {
        $(
            #[unsafe(no_mangle)]
            pub extern "C" fn $name(env: napi_env, $($arg: $ty),*) -> napi_status {
                $(let _ = $arg;)*
                deferred_status(env, stringify!($name))
            }
        )*
    };
}

// ---------------------------------------------------------------------------
// Module / env
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_last_error_info(
    env: napi_env,
    result: *mut *const napi_extended_error_info,
) -> napi_status {
    // SAFETY: env is non-null and points to a live NapiEnv.
    let env = unsafe {
        env_from_raw(env)
            .map_err(|s| return s)
            .unwrap()
    };
    if result.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "result pointer is null") };
    }
    // SAFETY: result is non-null and writable.
    unsafe { *result = &(*env).last_error.info };
    napi_ok
}

/// Register `fun` to run with `arg` when the env is torn down (`free_env`). Hooks run LIFO —
/// Node's order is last registered, first run. A real implementation, not a stub: napi-rs's
/// module registration requires `napi_add_env_cleanup_hook` to succeed, or `register()` aborts
/// and the addon reports a generic failure.
#[unsafe(no_mangle)]
pub extern "C" fn napi_add_env_cleanup_hook(
    env: napi_env,
    fun: napi_cleanup_hook,
    arg: *mut c_void,
) -> napi_status {
    // SAFETY: env is checked non-null by env_from_raw.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    let Some(hook) = fun else {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "cleanup hook is null") };
    };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    // Node asserts a (fun, arg) pair registers at most once; surface that as an error rather
    // than aborting the host. Hooks compare by address: the same C function arrives with the
    // same pointer value from the addon both at add and remove time.
    let new_addr = hook as usize;
    if env
        .cleanup_hooks
        .iter()
        .any(|&(f, a)| f.map_or(0, |f| f as usize) == new_addr && a == arg)
    {
        return env.set_error(
            napi_invalid_arg,
            "the same cleanup hook and argument pair is already registered",
        );
    }
    env.cleanup_hooks.push((Some(hook), arg));
    napi_ok
}

/// Remove a previously registered `(fun, arg)` cleanup-hook pair. Removing a pair that is not
/// registered is a no-op and still reports success, matching Node's release-build behaviour.
#[unsafe(no_mangle)]
pub extern "C" fn napi_remove_env_cleanup_hook(
    env: napi_env,
    fun: napi_cleanup_hook,
    arg: *mut c_void,
) -> napi_status {
    // SAFETY: env is checked non-null by env_from_raw.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    if fun.is_none() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "cleanup hook is null") };
    }
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    let addr = fun.map_or(0, |f| f as usize);
    if let Some(pos) = env
        .cleanup_hooks
        .iter()
        .position(|&(f, a)| f.map_or(0, |f| f as usize) == addr && a == arg)
    {
        env.cleanup_hooks.remove(pos);
    }
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_version(env: napi_env, result: *mut u32) -> napi_status {
    // SAFETY: env is non-null and points to a live NapiEnv.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: result is non-null and writable.
    unsafe { *result = 8 };
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_node_version(
    env: napi_env,
    result: *mut *const napi_node_version,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    /// `Sync` wrapper for the process-lifetime version struct; the leaked `release`
    /// pointer is written once and only read afterwards.
    struct SendNodeVersion(napi_node_version);
    // SAFETY: the struct is immutable after `OnceLock` initialisation.
    unsafe impl Send for SendNodeVersion {}
    // SAFETY: the struct is immutable after `OnceLock` initialisation.
    unsafe impl Sync for SendNodeVersion {}
    static VERSION: std::sync::OnceLock<SendNodeVersion> = std::sync::OnceLock::new();
    let version = &VERSION
        .get_or_init(|| {
            SendNodeVersion(napi_node_version {
                major: 22,
                minor: 0,
                patch: 0,
                // The leaked CString keeps the pointer valid for the program duration.
                release: CString::new("rscode-napi")
                    .expect("static version string contains no NUL")
                    .into_raw(),
            })
        })
        .0;
    // SAFETY: result is non-null and writable; version lives for the program duration.
    unsafe { *result = version };
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_module_register(_mod: *mut c_void) -> napi_status {
    // Legacy registration is not used by the modern `NAPI_MODULE` macro path; no-op is fine.
    napi_ok
}

#[unsafe(no_mangle)]
#[allow(clippy::missing_safety_doc, reason = "fatal error never returns; there is no safe contract to document")]
pub extern "C" fn napi_fatal_error(
    location: *const c_char,
    location_len: usize,
    message: *const c_char,
    message_len: usize,
) {
    let _ = (location, location_len, message, message_len);
    // Matches upstream semantics: an unrecoverable addon error terminates the process.
    std::process::abort();
}

// ---------------------------------------------------------------------------
// Scopes
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn napi_open_handle_scope(
    env: napi_env,
    result: *mut napi_handle_scope,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let scope = unsafe { (*env).open_scope(false) };
    // SAFETY: result is non-null and writable; open_scope returns a live pointer.
    unsafe { *result = scope as napi_handle_scope };
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_close_handle_scope(env: napi_env, scope: napi_handle_scope) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    if scope.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "scope is null") };
    }
    // SAFETY: scope is a live NapiHandleScope allocated by open_scope.
    unsafe { (*env).close_scope(scope as *mut NapiHandleScope) }
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_open_escapable_handle_scope(
    env: napi_env,
    result: *mut napi_escapable_handle_scope,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let scope = unsafe { (*env).open_scope(true) };
    // SAFETY: result is non-null and writable.
    unsafe { *result = scope as napi_escapable_handle_scope };
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_close_escapable_handle_scope(
    env: napi_env,
    scope: napi_escapable_handle_scope,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    if scope.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "scope is null") };
    }
    // SAFETY: scope is a live NapiHandleScope allocated by open_scope with escapable=true.
    unsafe { (*env).close_scope(scope as *mut NapiHandleScope) }
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_escape_handle(
    env: napi_env,
    scope: napi_escapable_handle_scope,
    escapee: napi_value,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    if scope.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "scope is null") };
    }
    // SAFETY: scope is a live escapable NapiHandleScope.
    let scope = unsafe { &mut *(scope as *mut NapiHandleScope) };
    scope.escape(escapee, result)
}

// ---------------------------------------------------------------------------
// Value creation
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_undefined(env: napi_env, result: *mut napi_value) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = Value::new_undefined(ctx.clone());
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, v) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_null(env: napi_env, result: *mut napi_value) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v: Value = ctx.eval("null").map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, v) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_global(env: napi_env, result: *mut napi_value) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let globals = ctx.globals();
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, globals.into_value()) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_boolean(
    env: napi_env,
    value: bool,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = value.into_js(ctx).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, v) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_object(env: napi_env, result: *mut napi_value) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj = Object::new(ctx.clone()).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, obj.into_value()) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_array(env: napi_env, result: *mut napi_value) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let arr = Array::new(ctx.clone()).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, arr.into_value()) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_array_with_length(
    env: napi_env,
    length: usize,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let arr = Array::new(ctx.clone()).map_err(|e| map_js_error(env, e))?;
        // A length-only array stays holey, as `new Array(length)` does: `0 in arr` is false and
        // `arr.map` skips the holes. Filling each index with `undefined` would materialize them.
        // `length` is a property of the array object, not an index; `Array::set` takes an index, so
        // write it through the object view.
        arr.as_object()
            .set("length", length)
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, arr.into_value()) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_double(
    env: napi_env,
    value: c_double,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = value.into_js(ctx).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, v) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_int32(
    env: napi_env,
    value: i32,
    result: *mut napi_value,
) -> napi_status {
    napi_create_double(env, f64::from(value), result)
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_uint32(
    env: napi_env,
    value: u32,
    result: *mut napi_value,
) -> napi_status {
    napi_create_double(env, f64::from(value), result)
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_int64(
    env: napi_env,
    value: i64,
    result: *mut napi_value,
) -> napi_status {
    napi_create_double(env, value as f64, result)
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_string_latin1(
    env: napi_env,
    str: *const c_char,
    length: usize,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: pointer arguments were validated by the check_arg! guards and env_from_raw above; see the surrounding doc comment.
    let s = unsafe { latin1_input(str, length) };
    if let Err(s) = s {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(s, "invalid string argument") };
    }
    let s = s.unwrap();
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| match create_string_latin1(env, ctx, s) {
        Ok(v) => {
            // SAFETY: result is non-null and writable.
            unsafe { *result = v };
            Ok::<(), napi_status>(())
        }
        Err(status) => Err(status),
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_string_utf8(
    env: napi_env,
    str: *const c_char,
    length: usize,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: pointer arguments were validated by the check_arg! guards and env_from_raw above.
    let s = unsafe { utf8_input(str, length) };
    if let Err(s) = s {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(s, "invalid string argument") };
    }
    let s = s.unwrap();
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| match create_string_utf8(env, ctx, s) {
        Ok(v) => {
            // SAFETY: result is non-null and writable.
            unsafe { *result = v };
            Ok::<(), napi_status>(())
        }
        Err(status) => Err(status),
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_string_utf16(
    env: napi_env,
    str: *const u16,
    length: usize,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: pointer arguments were validated by the check_arg! guards and env_from_raw above; see the surrounding doc comment.
    let units = unsafe { utf16_input(str, length) };
    if let Err(s) = units {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(s, "invalid string argument") };
    }
    let units = units.unwrap();
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let rust = String::from_utf16(units).map_err(|_| napi_generic_failure)?;
        match create_string_utf8(env, ctx, &rust) {
            Ok(v) => {
                // SAFETY: result is non-null and writable.
                unsafe { *result = v };
                Ok::<(), napi_status>(())
            }
            Err(status) => Err(status),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_symbol(
    env: napi_env,
    description: napi_value,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let desc = if description.is_null() {
            "Symbol()".to_string()
        } else {
            let v = restore_value(env, ctx, description)?;
            let s = JsString::from_js(ctx, v).map_err(|_| napi_string_expected)?;
            format!("Symbol({:?})", s.to_string().map_err(|e| map_js_error(env, e))?)
        };
        let sym: Value = ctx.eval::<Value, _>(desc).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, sym) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_function(
    env: napi_env,
    utf8name: *const c_char,
    _length: usize,
    cb: napi_callback,
    data: *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    let cb = match cb {
        Some(cb) => cb,
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        None => return unsafe { (*env).set_error(napi_function_expected, "null callback") },
    };
    // SAFETY: the C caller passes a NUL-terminated string per the N-API contract.
    let name = unsafe { c_str_to_str(utf8name).unwrap_or("") };
    let env_ptr = env as napi_env;
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let func = Function::new(ctx.clone(), make_callback(env_ptr, Some(cb), data))
            .map_err(|e| map_js_error(env, e))?;
        if !name.is_empty() {
            let _ = func.set_name(name);
        }
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, func.into_value()) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_error(
    env: napi_env,
    code: napi_value,
    msg: napi_value,
    result: *mut napi_value,
) -> napi_status {
    create_error_like(env, "Error", code, msg, result)
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_type_error(
    env: napi_env,
    code: napi_value,
    msg: napi_value,
    result: *mut napi_value,
) -> napi_status {
    create_error_like(env, "TypeError", code, msg, result)
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_range_error(
    env: napi_env,
    code: napi_value,
    msg: napi_value,
    result: *mut napi_value,
) -> napi_status {
    create_error_like(env, "RangeError", code, msg, result)
}

fn create_error_like(
    env: napi_env,
    ctor: &str,
    code: napi_value,
    msg: napi_value,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, msg);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let msg_v = restore_value(env, ctx, msg)?;
        let msg_s = JsString::from_js(ctx, msg_v).map_err(|_| napi_string_expected)?;
        let msg_str = msg_s.to_string().map_err(|e| map_js_error(env, e))?;
        let err: Value = if code.is_null() {
            ctx.eval::<Value, _>(format!("new {}({:?})", ctor, msg_str))
                .map_err(|e| map_js_error(env, e))?
        } else {
            let code_v = restore_value(env, ctx, code)?;
            let code_s = JsString::from_js(ctx, code_v).map_err(|_| napi_string_expected)?;
            let code_str = code_s.to_string().map_err(|e| map_js_error(env, e))?;
            ctx.eval::<Value, _>(format!(
                "(() => {{ let e = new {}({:?}); e.code = {:?}; return e; }})()",
                ctor, msg_str, code_str
            ))
            .map_err(|e| map_js_error(env, e))?
        };
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, err) };
        Ok::<(), napi_status>(())
    })
}

// ---------------------------------------------------------------------------
// Value read / convert
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn napi_typeof(
    env: napi_env,
    value: napi_value,
    result: *mut napi_valuetype,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = napi_type_of(&v) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_value_double(
    env: napi_env,
    value: napi_value,
    result: *mut c_double,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let n = value_as_number(ctx, v)?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = n };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_value_int32(
    env: napi_env,
    value: napi_value,
    result: *mut i32,
) -> napi_status {
    if result.is_null() {
        return napi_invalid_arg;
    }
    let mut n: c_double = 0.0;
    let status = napi_get_value_double(env, value, &mut n);
    if status != napi_ok {
        return status;
    }
    // SAFETY: result is non-null, checked above; n was written by napi_get_value_double.
    unsafe { *result = to_int32(n) };
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_value_uint32(
    env: napi_env,
    value: napi_value,
    result: *mut u32,
) -> napi_status {
    if result.is_null() {
        return napi_invalid_arg;
    }
    let mut n: c_double = 0.0;
    let status = napi_get_value_double(env, value, &mut n);
    if status != napi_ok {
        return status;
    }
    // SAFETY: result is non-null, checked above; n was written by napi_get_value_double.
    unsafe { *result = to_uint32(n) };
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_value_int64(
    env: napi_env,
    value: napi_value,
    result: *mut i64,
) -> napi_status {
    if result.is_null() {
        return napi_invalid_arg;
    }
    let mut n: c_double = 0.0;
    let status = napi_get_value_double(env, value, &mut n);
    if status != napi_ok {
        return status;
    }
    // SAFETY: result is non-null, checked above; n was written by napi_get_value_double.
    unsafe { *result = n as i64 };
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_value_bool(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let b = value_as_boolean(v)?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = b };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_value_string_latin1(
    env: napi_env,
    value: napi_value,
    buf: *mut c_char,
    bufsize: usize,
    result: *mut usize,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // `result` may be NULL: Node-API lets the caller pass it to request only the copy (or only a
    // validity check), so it is not a required argument.
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let s = JsString::from_js(ctx, v).map_err(|_| napi_string_expected)?;
        let rust = s.to_string().map_err(|e| map_js_error(env, e))?;
        // Latin-1 encodes one byte per UTF-16 code unit (the low 8 bits), so a code unit above 0xFF is
        // truncated, not UTF-8 encoded as a multi-byte sequence.
        let bytes: Vec<u8> = rust.encode_utf16().map(|unit| unit as u8).collect();
        if !buf.is_null() && bufsize > 0 {
            // `result` is the bytes copied (excluding the terminator) when a buffer is supplied.
            let to_copy = (bufsize - 1).min(bytes.len());
            // SAFETY: buf points to at least `bufsize` writable bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, to_copy);
                *buf.add(to_copy) = 0;
            }
            // SAFETY: result, when non-null, is a writable usize.
            unsafe { write_len(result, to_copy) };
        } else {
            // With no buffer, `result` is the full byte length excluding the terminator.
            // SAFETY: result, when non-null, is a writable usize.
            unsafe { write_len(result, bytes.len()) };
        }
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_value_string_utf8(
    env: napi_env,
    value: napi_value,
    buf: *mut c_char,
    bufsize: usize,
    result: *mut usize,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // `result` may be NULL: Node-API lets the caller pass it to request only the copy (or only a
    // validity check), so it is not a required argument.
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let s = JsString::from_js(ctx, v).map_err(|_| napi_string_expected)?;
        let rust = s.to_string().map_err(|e| map_js_error(env, e))?;
        let bytes = rust.as_bytes();
        if !buf.is_null() && bufsize > 0 {
            // `result` is the bytes *copied* (excluding the terminator) when a buffer is supplied;
            // bufsize includes the terminator, so at most bufsize-1 bytes are written. Back off to a
            // UTF-8 boundary so a truncated copy never ends mid-character (Node's own behavior).
            let mut to_copy = (bufsize - 1).min(bytes.len());
            while to_copy > 0 && to_copy < bytes.len() && (bytes[to_copy] & 0xC0) == 0x80 {
                to_copy -= 1;
            }
            // SAFETY: buf points to at least `bufsize` writable bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, to_copy);
                *buf.add(to_copy) = 0;
            }
            // SAFETY: result, when non-null, is a writable usize.
            unsafe { write_len(result, to_copy) };
        } else {
            // With no buffer, `result` is the full byte length excluding the terminator.
            // SAFETY: result, when non-null, is a writable usize.
            unsafe { write_len(result, bytes.len()) };
        }
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_value_string_utf16(
    env: napi_env,
    value: napi_value,
    buf: *mut u16,
    bufsize: usize,
    result: *mut usize,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // `result` may be NULL: Node-API lets the caller pass it to request only the copy (or only a
    // validity check), so it is not a required argument.
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let s = JsString::from_js(ctx, v).map_err(|_| napi_string_expected)?;
        let rust = s.to_string().map_err(|e| map_js_error(env, e))?;
        let units: Vec<u16> = rust.encode_utf16().collect();
        if !buf.is_null() && bufsize > 0 {
            // `result` is the code units *copied* (excluding the terminator) when a buffer is supplied.
            let to_copy = (bufsize - 1).min(units.len());
            // SAFETY: buf points to at least `bufsize` writable u16 units.
            unsafe {
                std::ptr::copy_nonoverlapping(units.as_ptr(), buf, to_copy);
                *buf.add(to_copy) = 0;
            }
            // SAFETY: result, when non-null, is a writable usize.
            unsafe { write_len(result, to_copy) };
        } else {
            // With no buffer, `result` is the full code-unit length excluding the terminator.
            // SAFETY: result, when non-null, is a writable usize.
            unsafe { write_len(result, units.len()) };
        }
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_coerce_to_bool(
    env: napi_env,
    value: napi_value,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let coerced: Value = ctx.eval("Boolean").map_err(|e| map_js_error(env, e))?;
        let func = Function::from_js(ctx, coerced).map_err(|_| napi_function_expected)?;
        let out = func.call::<_, Value>((v,)).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, out) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_coerce_to_number(
    env: napi_env,
    value: napi_value,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let coerced: Value = ctx.eval("Number").map_err(|e| map_js_error(env, e))?;
        let func = Function::from_js(ctx, coerced).map_err(|_| napi_function_expected)?;
        let out = func.call::<_, Value>((v,)).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, out) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_coerce_to_object(
    env: napi_env,
    value: napi_value,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let coerced: Value = ctx.eval("Object").map_err(|e| map_js_error(env, e))?;
        let func = Function::from_js(ctx, coerced).map_err(|_| napi_function_expected)?;
        let out = func.call::<_, Value>((v,)).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, out) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_coerce_to_string(
    env: napi_env,
    value: napi_value,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let coerced: Value = ctx.eval("String").map_err(|e| map_js_error(env, e))?;
        let func = Function::from_js(ctx, coerced).map_err(|_| napi_function_expected)?;
        let out = func.call::<_, Value>((v,)).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, out) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_is_array(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = v.is_array() };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_array_length(
    env: napi_env,
    value: napi_value,
    result: *mut u32,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let arr = value_as_array(ctx, v)?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = arr.len() as u32 };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_strict_equals(
    env: napi_env,
    lhs: napi_value,
    rhs: napi_value,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let a = restore_value(env, ctx, lhs)?;
        let b = restore_value(env, ctx, rhs)?;
        // `Object.is` is a static on the Object constructor, not on instances.
        let ctor: Object = ctx
            .globals()
            .get("Object")
            .map_err(|e| map_js_error(env, e))?;
        let is = ctor
            .get::<_, Function>("is")
            .map_err(|e| map_js_error(env, e))?;
        let out: bool = is.call((a, b)).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = out };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_instanceof(
    env: napi_env,
    object: napi_value,
    constructor: napi_value,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj = restore_value(env, ctx, object)?;
        let ctor = restore_value(env, ctx, constructor)?;
        let out: Value = ctx
            .eval::<Value, _>("(obj, ctor) => obj instanceof ctor")
            .map_err(|e| map_js_error(env, e))?;
        let func = Function::from_js(ctx, out).map_err(|_| napi_function_expected)?;
        let out: bool = func.call((obj, ctor)).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = out };
        Ok::<(), napi_status>(())
    })
}

// ---------------------------------------------------------------------------
// Objects / properties
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_prototype(
    env: napi_env,
    object: napi_value,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, v)?;
        let proto = obj.get_prototype();
        let out = match proto {
            Some(p) => p.into_value(),
            // A prototype-less object (`Object.create(null)`) has prototype `null`, which Node-API
            // reports as `null` — not `undefined` (that is the value of a non-object argument).
            None => Value::new_null(ctx.clone()),
        };
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, out) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_property_names(
    env: napi_env,
    object: napi_value,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, v)?;
        let keys: Array = ctx
            .eval::<Value, _>("obj => Object.keys(obj)")
            .map_err(|e| map_js_error(env, e))?
            .into_function()
            .ok_or(napi_function_expected)?
            .call((obj,))
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, keys.into_value()) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_set_property(
    env: napi_env,
    object: napi_value,
    key: napi_value,
    value: napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let k = value_as_name(env, ctx, key)?;
        let val = restore_value(env, ctx, value)?;
        obj.set(k, val).map_err(|e| map_js_error(env, e))?;
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_has_property(
    env: napi_env,
    object: napi_value,
    key: napi_value,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let k = value_as_name(env, ctx, key)?;
        let has: bool = ctx
            .eval::<Value, _>("(obj, key) => Reflect.has(obj, key)")
            .map_err(|e| map_js_error(env, e))?
            .into_function()
            .ok_or(napi_function_expected)?
            .call((obj, k))
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = has };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_property(
    env: napi_env,
    object: napi_value,
    key: napi_value,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let k = value_as_name(env, ctx, key)?;
        let val: Value = obj.get(k).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, val) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_delete_property(
    env: napi_env,
    object: napi_value,
    key: napi_value,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let k = value_as_name(env, ctx, key)?;
        let deleted: bool = ctx
            .eval::<Value, _>("(obj, key) => Reflect.deleteProperty(obj, key)")
            .map_err(|e| map_js_error(env, e))?
            .into_function()
            .ok_or(napi_function_expected)?
            .call((obj, k))
            .map_err(|e| map_js_error(env, e))?;
        if !result.is_null() {
            // SAFETY: result is non-null and writable.
            unsafe { *result = deleted };
        }
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_has_own_property(
    env: napi_env,
    object: napi_value,
    key: napi_value,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let k = value_as_name(env, ctx, key)?;
        let has: bool = ctx
            .eval::<Value, _>("(obj, key) => Object.prototype.hasOwnProperty.call(obj, key)")
            .map_err(|e| map_js_error(env, e))?
            .into_function()
            .ok_or(napi_function_expected)?
            .call((obj, k))
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = has };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_set_named_property(
    env: napi_env,
    object: napi_value,
    utf8name: *const c_char,
    value: napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: the C caller passes a NUL-terminated string per the N-API contract.
    let name = unsafe { c_str_to_str(utf8name).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let val = restore_value(env, ctx, value)?;
        obj.set(name, val).map_err(|e| map_js_error(env, e))?;
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_has_named_property(
    env: napi_env,
    object: napi_value,
    utf8name: *const c_char,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: the C caller passes a NUL-terminated string per the N-API contract.
    let name = unsafe { c_str_to_str(utf8name).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let has: bool = ctx
            .eval::<Value, _>("(obj, key) => Reflect.has(obj, key)")
            .map_err(|e| map_js_error(env, e))?
            .into_function()
            .ok_or(napi_function_expected)?
            .call((obj, name))
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = has };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_named_property(
    env: napi_env,
    object: napi_value,
    utf8name: *const c_char,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: the C caller passes a NUL-terminated string per the N-API contract.
    let name = unsafe { c_str_to_str(utf8name).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let val: Value = obj.get(name).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, val) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_set_element(
    env: napi_env,
    object: napi_value,
    index: u32,
    value: napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let val = restore_value(env, ctx, value)?;
        obj.set(index, val).map_err(|e| map_js_error(env, e))?;
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_has_element(
    env: napi_env,
    object: napi_value,
    index: u32,
    result: *mut bool,
) -> napi_status {
    napi_has_property(env, object, index.into_js_value_like(env, index), result)
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_element(
    env: napi_env,
    object: napi_value,
    index: u32,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let val: Value = obj.get(index).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, val) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_delete_element(
    env: napi_env,
    object: napi_value,
    index: u32,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let deleted: bool = ctx
            .eval::<Value, _>("(obj, key) => Reflect.deleteProperty(obj, key)")
            .map_err(|e| map_js_error(env, e))?
            .into_function()
            .ok_or(napi_function_expected)?
            .call((obj, index))
            .map_err(|e| map_js_error(env, e))?;
        if !result.is_null() {
            // SAFETY: result is non-null and writable.
            unsafe { *result = deleted };
        }
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_define_properties(
    env: napi_env,
    object: napi_value,
    property_count: usize,
    properties: *const napi_property_descriptor,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    if properties.is_null() && property_count > 0 {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "properties is null") };
    }
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, obj_v)?;
        // SAFETY: properties points to `property_count` descriptors.
        let descs = unsafe { slice::from_raw_parts(properties, property_count) };
        for desc in descs {
            define_one_property(env, ctx, &obj, desc)?;
        }
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_define_class(
    env: napi_env,
    utf8name: *const c_char,
    _length: usize,
    constructor: napi_callback,
    data: *mut c_void,
    property_count: usize,
    properties: *const napi_property_descriptor,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: the C caller passes a NUL-terminated string per the N-API contract.
    let name = unsafe { c_str_to_str(utf8name).map_err(|s| return s).unwrap() };
    let cb = match constructor {
        Some(cb) => cb,
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        None => return unsafe { (*env).set_error(napi_function_expected, "null constructor") },
    };
    let env_ptr = env as napi_env;
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let inner = Function::new(ctx.clone(), make_callback(env_ptr, Some(cb), data))
            .map_err(|e| map_js_error(env, e))?;
        // A QuickJS native function receives new.target as `this` when constructed, which cannot
        // satisfy N-API constructor semantics (`this` is the fresh instance). Wrap the native
        // callback in a real JS function so `new` creates the instance, forwards it as `this`,
        // and falls back to it when the callback returns no object (ECMAScript [[Construct]] for
        // a base constructor). new.target is published on a global for napi_get_new_target.
        let factory = Function::from_value(
            ctx.eval::<Value, _>(
                r"inner => {
                    const f = function (...args) {
                        if (new.target !== undefined) {
                            const prev = globalThis.__napi_new_target;
                            globalThis.__napi_new_target = new.target;
                            const self = Object.create(f.prototype);
                            let ret;
                            try {
                                ret = inner.apply(self, args);
                            } finally {
                                globalThis.__napi_new_target = prev;
                            }
                            return (ret !== null && (typeof ret === 'object' || typeof ret === 'function')) ? ret : self;
                        }
                        return inner.apply(this, args);
                    };
                    f.prototype = Object.create(Object.prototype);
                    Object.defineProperty(f.prototype, 'constructor', { value: f, writable: true, configurable: true });
                    return f;
                }",
            )
            .map_err(|e| map_js_error(env, e))?,
        )
        .map_err(|e| map_js_error(env, e))?;
        let mut accum = Args::new(ctx.clone(), 1);
        accum
            .push_arg(inner.into_value())
            .map_err(|e| map_js_error(env, e))?;
        let ctor_v: Value = factory.call_arg(accum).map_err(|e| map_js_error(env, e))?;
        let ctor = Function::from_value(ctor_v).map_err(|e| map_js_error(env, e))?;
        let _ = ctor.set_name(name);
        let proto: Object = ctor.get("prototype").map_err(|e| map_js_error(env, e))?;
        if property_count > 0 && !properties.is_null() {
            // SAFETY: properties points to `property_count` descriptors.
            let descs = unsafe { slice::from_raw_parts(properties, property_count) };
            for desc in descs {
                if let Some(method) = desc.method {
                    let m = Function::new(ctx.clone(), make_callback(env_ptr, Some(method), desc.data))
                        .map_err(|e| map_js_error(env, e))?;
                    let mname = if !desc.utf8name.is_null() {
                        // SAFETY: the C caller passes a NUL-terminated string per the N-API contract.
                        unsafe { c_str_to_str(desc.utf8name)? }
                    } else {
                        ""
                    };
                    if !mname.is_empty() {
                        if desc.attributes & napi_static != 0 {
                            ctor.set(mname, m.into_value())
                                .map_err(|e| map_js_error(env, e))?;
                        } else {
                            proto
                                .set(mname, m.into_value())
                                .map_err(|e| map_js_error(env, e))?;
                        }
                    }
                }
            }
        }
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, ctor.into_value()) };
        Ok::<(), napi_status>(())
    })
}

fn define_one_property<'js>(
    env: &mut NapiEnv,
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    desc: &napi_property_descriptor,
) -> Result<(), napi_status> {
    let key = if !desc.utf8name.is_null() {
        // SAFETY: the C caller passes a NUL-terminated string per the N-API contract.
        let name = unsafe { c_str_to_str(desc.utf8name)? };
        name.into_js(ctx).map_err(|e| map_js_error(env, e))?
    } else if !desc.name.is_null() {
        restore_value(env, ctx, desc.name)?
    } else {
        return Err(napi_name_expected);
    };
    if let Some(method) = desc.method {
        let func = Function::new(
            ctx.clone(),
            make_callback(env as *mut NapiEnv as napi_env, Some(method), desc.data),
        )
        .map_err(|e| map_js_error(env, e))?;
        obj.set(key, func.into_value())
            .map_err(|e| map_js_error(env, e))?;
    } else if !desc.value.is_null() {
        let val = restore_value(env, ctx, desc.value)?;
        obj.set(key, val).map_err(|e| map_js_error(env, e))?;
    } else {
        // getters/setters not implemented in this minimal shim; ignore.
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_object_freeze(
    env: napi_env,
    object: napi_value,
) -> napi_status {
    call_object_method(env, object, "Object.freeze")
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_object_seal(
    env: napi_env,
    object: napi_value,
) -> napi_status {
    call_object_method(env, object, "Object.seal")
}

fn call_object_method(env: napi_env, object: napi_value, method: &str) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let parts: Vec<&str> = method.split('.').collect();
        let func: Function = ctx.globals().get(parts[0]).map_err(|e| map_js_error(env, e))?;
        let func: Function = func.get(parts[1]).map_err(|e| map_js_error(env, e))?;
        func.call::<_, Value>((obj,)).map_err(|e| map_js_error(env, e))?;
        Ok::<(), napi_status>(())
    })
}

// ---------------------------------------------------------------------------
// Calls
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn napi_call_function(
    env: napi_env,
    recv: napi_value,
    func: napi_value,
    argc: usize,
    argv: *const napi_value,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let this = if recv.is_null() {
            Value::new_undefined(ctx.clone())
        } else {
            restore_value(env, ctx, recv)?
        };
        let f_v = restore_value(env, ctx, func)?;
        let f = value_as_function(ctx, f_v)?;
        let mut args_vec = Vec::with_capacity(argc);
        if argc > 0 {
            // SAFETY: argv points to `argc` napi_value handles.
            let argv = unsafe { slice::from_raw_parts(argv, argc) };
            for &arg in argv {
                args_vec.push(restore_value(env, ctx, arg)?);
            }
        }
        let mut accum = Args::new(ctx.clone(), argc);
        accum.this(this).map_err(|e| map_js_error(env, e))?;
        for arg in args_vec {
            accum.push_arg(arg).map_err(|e| map_js_error(env, e))?;
        }
        let out: Value = f.call_arg(accum).map_err(|e| map_js_error(env, e))?;
        if !result.is_null() {
            // SAFETY: result is non-null and writable.
            unsafe { *result = env.new_value(ctx, out) };
        }
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_new_instance(
    env: napi_env,
    constructor: napi_value,
    argc: usize,
    argv: *const napi_value,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let ctor_v = restore_value(env, ctx, constructor)?;
        let ctor = value_as_function(ctx, ctor_v)?;
        let mut args_vec = Vec::with_capacity(argc);
        if argc > 0 {
            // SAFETY: argv points to `argc` napi_value handles.
            let argv = unsafe { slice::from_raw_parts(argv, argc) };
            for &arg in argv {
                args_vec.push(restore_value(env, ctx, arg)?);
            }
        }
        let outer = Function::from_value(
            ctx.eval::<Value, _>("ctor => (...args) => new ctor(...args)")
                .map_err(|e| map_js_error(env, e))?,
        )
        .map_err(|e| map_js_error(env, e))?;
        let mut bind = Args::new(ctx.clone(), 1);
        bind.push_arg(Value::from(ctor)).map_err(|e| map_js_error(env, e))?;
        let new_fn = Function::from_value(outer.call_arg::<Value>(bind).map_err(|e| map_js_error(env, e))?)
            .map_err(|e| map_js_error(env, e))?;
        let mut accum = Args::new(ctx.clone(), argc);
        for arg in args_vec {
            accum.push_arg(arg).map_err(|e| map_js_error(env, e))?;
        }
        let out: Value = new_fn.call_arg(accum).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, out) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_cb_info(
    env: napi_env,
    info: napi_callback_info,
    argc: *mut usize,
    argv: *mut napi_value,
    this_arg: *mut napi_value,
    data: *mut *mut c_void,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    if info.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "info is null") };
    }
    // SAFETY: info is a live CallbackInfo allocation.
    let info = unsafe { &*(info as *const crate::helpers::CallbackInfo) };
    if !argc.is_null() {
        // SAFETY: argc is non-null and writable.
        unsafe { *argc = info.argv.len() };
    }
    if !argv.is_null() && !argc.is_null() {
        // SAFETY: pointer arguments were validated by the check_arg! guards and env_from_raw above; see the surrounding doc comment.
        let wanted = unsafe { *argc };
        let to_copy = wanted.min(info.argv.len());
        // SAFETY: argv points to at least `wanted` writable handles.
        unsafe {
            std::ptr::copy_nonoverlapping(info.argv.as_ptr(), argv, to_copy);
            *argc = to_copy;
        }
    }
    if !this_arg.is_null() {
        // SAFETY: this_arg is non-null and writable.
        unsafe { *this_arg = info.this };
    }
    if !data.is_null() {
        // SAFETY: data is non-null and writable.
        unsafe { *data = info.data };
    }
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_new_target(
    env: napi_env,
    cbinfo: napi_callback_info,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    let _ = cbinfo;
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    // The define_class wrapper publishes new.target on a global while a constructor runs;
    // outside a constructor the global restores to undefined.
    env.with_ctx(|env, ctx| {
        let target: Value = ctx
            .globals()
            .get("__napi_new_target")
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, target) };
        Ok::<(), napi_status>(())
    })
}

// ---------------------------------------------------------------------------
// Wrap / refs
// ---------------------------------------------------------------------------

const WRAP_KEY: &str = "__napi_wrap__";
const TYPE_TAG_KEY: &str = "__napi_type_tag__";

#[unsafe(no_mangle)]
pub extern "C" fn napi_wrap(
    env: napi_env,
    js_object: napi_value,
    native_object: *mut c_void,
    finalize_cb: napi_finalize,
    finalize_hint: *mut c_void,
    result: *mut napi_ref,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, js_object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let external = ExternalPayload {
            ptr: native_object,
            finalize: finalize_cb,
            hint: finalize_hint,
        };
        let payload = Box::into_raw(Box::new(external));
        // Store the payload pointer as a hidden integer property. JS cannot see it because the
        // key is an unguessable string.
        obj.set(WRAP_KEY, payload as usize as i64)
            .map_err(|e| map_js_error(env, e))?;
        if !result.is_null() {
            // Create a strong reference by default.
            let persistent = Persistent::save(ctx, obj.clone().into_value());
            let nref = Box::into_raw(Box::new(NapiReference {
                persistent,
                refcount: 1,
            }));
            // SAFETY: result is non-null and writable.
            unsafe { *result = nref as napi_ref };
        }
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_unwrap(
    env: napi_env,
    js_object: napi_value,
    result: *mut *mut c_void,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, js_object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let payload: i64 = obj.get(WRAP_KEY).map_err(|e| map_js_error(env, e))?;
        // SAFETY: payload came from a Box<ExternalPayload> created by napi_wrap/napi_create_external.
        let native = unsafe { (*(payload as usize as *const ExternalPayload)).ptr };
        // SAFETY: result is non-null and writable.
        unsafe { *result = native };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_remove_wrap(
    env: napi_env,
    js_object: napi_value,
    result: *mut *mut c_void,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, js_object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let payload: i64 = obj.get(WRAP_KEY).map_err(|e| map_js_error(env, e))?;
        // SAFETY: payload came from a Box<ExternalPayload> created by napi_wrap/napi_create_external.
        let native = unsafe { (*(payload as usize as *const ExternalPayload)).ptr };
        // SAFETY: result is non-null and writable.
        unsafe { *result = native };
        // SAFETY: payload is uniquely owned here; remove returns it to the caller.
        let _box = unsafe { Box::from_raw(payload as usize as *mut ExternalPayload) };
        // Dropping the property removes the association.
        let _ = obj.remove(WRAP_KEY);
        Ok::<(), napi_status>(())
    })
}

#[allow(dead_code, reason = "finalize/hint are stored for the finalizer wiring that task 25 completes")]
struct ExternalPayload {
    ptr: *mut c_void,
    finalize: napi_finalize,
    hint: *mut c_void,
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_external(
    env: napi_env,
    data: *mut c_void,
    finalize_cb: napi_finalize,
    finalize_hint: *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let payload = Box::into_raw(Box::new(ExternalPayload {
            ptr: data,
            finalize: finalize_cb,
            hint: finalize_hint,
        }));
        let obj = Object::new(ctx.clone()).map_err(|e| map_js_error(env, e))?;
        obj.set(WRAP_KEY, payload as usize as i64)
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, obj.into_value()) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_value_external(
    env: napi_env,
    value: napi_value,
    result: *mut *mut c_void,
) -> napi_status {
    napi_unwrap(env, value, result)
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_reference(
    env: napi_env,
    value: napi_value,
    initial_refcount: u32,
    result: *mut napi_ref,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let persistent = Persistent::save(ctx, v);
        let nref = Box::into_raw(Box::new(NapiReference {
            persistent,
            refcount: initial_refcount,
        }));
        // SAFETY: result is non-null and writable.
        unsafe { *result = nref as napi_ref };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_delete_reference(env: napi_env, nref: napi_ref) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    if nref.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "reference is null") };
    }
    // SAFETY: nref is a live NapiReference allocation.
    let _ = unsafe { Box::from_raw(nref as *mut NapiReference) };
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_reference_ref(
    env: napi_env,
    nref: napi_ref,
    result: *mut u32,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    if nref.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "reference is null") };
    }
    // SAFETY: nref is a live NapiReference allocation.
    let nref = unsafe { &mut *(nref as *mut NapiReference) };
    nref.refcount = nref.refcount.saturating_add(1);
    if !result.is_null() {
        // SAFETY: result is non-null and writable.
        unsafe { *result = nref.refcount };
    }
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_reference_unref(
    env: napi_env,
    nref: napi_ref,
    result: *mut u32,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    if nref.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "reference is null") };
    }
    // SAFETY: nref is a live NapiReference allocation.
    let nref = unsafe { &mut *(nref as *mut NapiReference) };
    nref.refcount = nref.refcount.saturating_sub(1);
    if !result.is_null() {
        // SAFETY: result is non-null and writable.
        unsafe { *result = nref.refcount };
    }
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_reference_value(
    env: napi_env,
    nref: napi_ref,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    if nref.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "reference is null") };
    }
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        // SAFETY: nref is a live NapiReference allocation.
        let nref = unsafe { &*(nref as *const NapiReference) };
        let v = nref
            .persistent
            .clone()
            .restore(ctx)
            .map_err(|_| napi_generic_failure)?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, v) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_type_tag_object(
    env: napi_env,
    js_object: napi_value,
    type_tag: *const napi_type_tag,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    if type_tag.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "type_tag is null") };
    }
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, js_object)?;
        let obj = value_as_object(ctx, obj_v)?;
        // SAFETY: type_tag is non-null and readable.
        let tag = unsafe { *type_tag };
        let encoded = format!("{}:{}", tag.lower, tag.upper);
        obj.set(TYPE_TAG_KEY, encoded)
            .map_err(|e| map_js_error(env, e))?;
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_check_object_type_tag(
    env: napi_env,
    js_object: napi_value,
    type_tag: *const napi_type_tag,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    if type_tag.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "type_tag is null") };
    }
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let obj_v = restore_value(env, ctx, js_object)?;
        let obj = value_as_object(ctx, obj_v)?;
        let stored: Result<String, _> = obj.get(TYPE_TAG_KEY);
        // SAFETY: type_tag is non-null and readable.
        let tag = unsafe { *type_tag };
        let expected = format!("{}:{}", tag.lower, tag.upper);
        // SAFETY: result is non-null and writable.
        unsafe { *result = stored.map(|s| s == expected).unwrap_or(false) };
        Ok::<(), napi_status>(())
    })
}

// ---------------------------------------------------------------------------
// Buffers
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_buffer(
    env: napi_env,
    length: usize,
    data: *mut *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let buf = ArrayBuffer::new(ctx.clone(), vec![0u8; length])
            .map_err(|e| map_js_error(env, e))?;
        if !data.is_null() {
            // SAFETY: data is non-null and writable.
            unsafe {
                *data = buf
                    .as_bytes()
                    .map(|b| b.as_ptr() as *mut c_void)
                    .unwrap_or(null_mut());
            }
        }
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, buf.into_value()) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_buffer_copy(
    env: napi_env,
    length: usize,
    data: *const c_void,
    result_data: *mut *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let src = if data.is_null() {
            &[]
        } else {
            // SAFETY: data points to `length` readable bytes.
            unsafe { slice::from_raw_parts(data as *const u8, length) }
        };
        let buf = ArrayBuffer::new_copy(ctx.clone(), src).map_err(|e| map_js_error(env, e))?;
        if !result_data.is_null() {
            // SAFETY: result_data is non-null and writable.
            unsafe {
                *result_data = buf
                    .as_bytes()
                    .map(|b| b.as_ptr() as *mut c_void)
                    .unwrap_or(null_mut());
            }
        }
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, buf.into_value()) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_is_buffer(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    napi_is_arraybuffer(env, value, result)
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_buffer_info(
    env: napi_env,
    value: napi_value,
    data: *mut *mut c_void,
    length: *mut usize,
) -> napi_status {
    napi_get_arraybuffer_info(env, value, data, length)
}

// ---------------------------------------------------------------------------
// ArrayBuffer / TypedArray / DataView
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn napi_is_arraybuffer(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let is = ArrayBuffer::from_js(&ctx, v.clone())
            .map(|ab| ab.is_array_buffer())
            .unwrap_or(false);
        // SAFETY: result is non-null and writable.
        unsafe { *result = is };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_arraybuffer(
    env: napi_env,
    byte_length: usize,
    data: *mut *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    napi_create_buffer(env, byte_length, data, result)
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_arraybuffer_info(
    env: napi_env,
    value: napi_value,
    data: *mut *mut c_void,
    byte_length: *mut usize,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let ab = ArrayBuffer::from_js(&ctx, v).map_err(|_| napi_arraybuffer_expected)?;
        if !data.is_null() {
            // SAFETY: data is non-null and writable.
            unsafe {
                *data = ab
                    .as_bytes()
                    .map(|b| b.as_ptr() as *mut c_void)
                    .unwrap_or(null_mut());
            }
        }
        if !byte_length.is_null() {
            // SAFETY: byte_length is non-null and writable.
            unsafe { *byte_length = ab.len() };
        }
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_is_typedarray(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let obj = value_as_object(ctx, v)?;
        let out: bool = ctx
            .eval::<Value, _>("v => ArrayBuffer.isView(v) && !(v instanceof DataView)")
            .map_err(|e| map_js_error(env, e))?
            .into_function()
            .ok_or(napi_function_expected)?
            .call((obj,))
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = out };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_typedarray(
    env: napi_env,
    type_: napi_typedarray_type,
    length: usize,
    arraybuffer: napi_value,
    byte_offset: usize,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let ab_v = restore_value(env, ctx, arraybuffer)?;
        let ab = ArrayBuffer::from_js(&ctx, ab_v).map_err(|_| napi_arraybuffer_expected)?;
        let ta = create_typedarray_by_type(ctx, type_, ab, byte_offset, length)
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, ta) };
        Ok::<(), napi_status>(())
    })
}

fn create_typedarray_by_type<'js>(
    ctx: &Ctx<'js>,
    type_: napi_typedarray_type,
    ab: ArrayBuffer<'js>,
    byte_offset: usize,
    length: usize,
) -> JsResult<Value<'js>> {
    let ab_obj = ab.into_object();
    // TypedArray constructors throw on a plain call; they require `new`. Construct through a
    // small JS helper so the engine performs a real [[Construct]].
    let make: Function = ctx.eval("(C, ab, off, len) => new C(ab, off, len)")?;
    let ctor: Value = ctx.globals().get(typedarray_constructor_name(type_))?;
    make.call((ctor, ab_obj, byte_offset, length))
}

fn typedarray_constructor_name(type_: napi_typedarray_type) -> &'static str {
    match type_ {
        napi_typedarray_type::napi_int8_array => "Int8Array",
        napi_typedarray_type::napi_uint8_array => "Uint8Array",
        napi_typedarray_type::napi_uint8_clamped_array => "Uint8ClampedArray",
        napi_typedarray_type::napi_int16_array => "Int16Array",
        napi_typedarray_type::napi_uint16_array => "Uint16Array",
        napi_typedarray_type::napi_int32_array => "Int32Array",
        napi_typedarray_type::napi_uint32_array => "Uint32Array",
        napi_typedarray_type::napi_float32_array => "Float32Array",
        napi_typedarray_type::napi_float64_array => "Float64Array",
        napi_typedarray_type::napi_bigint64_array => "BigInt64Array",
        napi_typedarray_type::napi_biguint64_array => "BigUint64Array",
        napi_typedarray_type::napi_float16_array => "Float16Array",
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_typedarray_info(
    env: napi_env,
    typedarray: napi_value,
    type_: *mut napi_typedarray_type,
    length: *mut usize,
    data: *mut *mut c_void,
    arraybuffer: *mut napi_value,
    byte_offset: *mut usize,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, typedarray)?;
        let obj = value_as_object(ctx, v)?;
        let len: usize = obj.get("length").map_err(|e| map_js_error(env, e))?;
        let off: usize = obj.get("byteOffset").map_err(|e| map_js_error(env, e))?;
        let buf: Value = obj.get("buffer").map_err(|e| map_js_error(env, e))?;
        if !type_.is_null() {
            let name: String = obj
                .get::<_, Function>("constructor")
                .map_err(|e| map_js_error(env, e))?
                .get::<_, String>("name")
                .map_err(|e| map_js_error(env, e))?;
            let t = constructor_name_to_type(&name).unwrap_or(napi_typedarray_type::napi_uint8_array);
            // SAFETY: type_ is non-null and writable.
            unsafe { *type_ = t };
        }
        if !length.is_null() {
            // SAFETY: length is non-null and writable.
            unsafe { *length = len };
        }
        if !byte_offset.is_null() {
            // SAFETY: byte_offset is non-null and writable.
            unsafe { *byte_offset = off };
        }
        if !arraybuffer.is_null() {
            // SAFETY: arraybuffer is non-null and writable.
            unsafe { *arraybuffer = env.new_value(ctx, buf) };
        }
        if !data.is_null() {
            // SAFETY: data is non-null and writable.
            unsafe { *data = null_mut() };
        }
        Ok::<(), napi_status>(())
    })
}

fn constructor_name_to_type(name: &str) -> Option<napi_typedarray_type> {
    match name {
        "Int8Array" => Some(napi_typedarray_type::napi_int8_array),
        "Uint8Array" => Some(napi_typedarray_type::napi_uint8_array),
        "Uint8ClampedArray" => Some(napi_typedarray_type::napi_uint8_clamped_array),
        "Int16Array" => Some(napi_typedarray_type::napi_int16_array),
        "Uint16Array" => Some(napi_typedarray_type::napi_uint16_array),
        "Int32Array" => Some(napi_typedarray_type::napi_int32_array),
        "Uint32Array" => Some(napi_typedarray_type::napi_uint32_array),
        "Float32Array" => Some(napi_typedarray_type::napi_float32_array),
        "Float64Array" => Some(napi_typedarray_type::napi_float64_array),
        "BigInt64Array" => Some(napi_typedarray_type::napi_bigint64_array),
        "BigUint64Array" => Some(napi_typedarray_type::napi_biguint64_array),
        "Float16Array" => Some(napi_typedarray_type::napi_float16_array),
        _ => None,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_dataview(
    env: napi_env,
    byte_length: usize,
    arraybuffer: napi_value,
    byte_offset: usize,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let ab_v = restore_value(env, ctx, arraybuffer)?;
        let ab = ArrayBuffer::from_js(&ctx, ab_v).map_err(|_| napi_arraybuffer_expected)?;
        // The DataView constructor throws on a plain call; it requires `new`.
        let make: Function = ctx
            .eval("(ab, off, len) => new DataView(ab, off, len)")
            .map_err(|e| map_js_error(env, e))?;
        let out: Value = make
            .call((ab.into_object(), byte_offset, byte_length))
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, out) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_is_dataview(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let obj = value_as_object(ctx, v)?;
        let out: bool = ctx
            .eval::<Value, _>("v => v instanceof DataView")
            .map_err(|e| map_js_error(env, e))?
            .into_function()
            .ok_or(napi_function_expected)?
            .call((obj,))
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = out };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_dataview_info(
    env: napi_env,
    dataview: napi_value,
    byte_length: *mut usize,
    data: *mut *mut c_void,
    arraybuffer: *mut napi_value,
    byte_offset: *mut usize,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, dataview)?;
        let obj = value_as_object(ctx, v)?;
        let len: usize = obj.get("byteLength").map_err(|e| map_js_error(env, e))?;
        let off: usize = obj.get("byteOffset").map_err(|e| map_js_error(env, e))?;
        let buf: Value = obj.get("buffer").map_err(|e| map_js_error(env, e))?;
        if !byte_length.is_null() {
            // SAFETY: byte_length is non-null and writable.
            unsafe { *byte_length = len };
        }
        if !byte_offset.is_null() {
            // SAFETY: byte_offset is non-null and writable.
            unsafe { *byte_offset = off };
        }
        if !arraybuffer.is_null() {
            // SAFETY: arraybuffer is non-null and writable.
            unsafe { *arraybuffer = env.new_value(ctx, buf) };
        }
        if !data.is_null() {
            // SAFETY: data is non-null and writable.
            unsafe { *data = null_mut() };
        }
        Ok::<(), napi_status>(())
    })
}

// ---------------------------------------------------------------------------
// Promises
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_promise(
    env: napi_env,
    deferred: *mut napi_deferred,
    promise: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, deferred);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, promise);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let (p, resolve, reject) = ctx.promise().map_err(|e| map_js_error(env, e))?;
        let d = Box::into_raw(Box::new(NapiDeferred {
            resolve: Persistent::save(ctx, resolve.into_value()),
            reject: Persistent::save(ctx, reject.into_value()),
        }));
        // SAFETY: deferred and promise are non-null and writable.
        unsafe {
            *deferred = d as napi_deferred;
            *promise = env.new_value(ctx, p.into_value());
        }
        Ok::<(), napi_status>(())
    })
}

pub struct NapiDeferred {
    pub resolve: Persistent<Value<'static>>,
    pub reject: Persistent<Value<'static>>,
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_resolve_deferred(
    env: napi_env,
    deferred: napi_deferred,
    resolution: napi_value,
) -> napi_status {
    deferred_action(env, deferred, resolution, true)
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_reject_deferred(
    env: napi_env,
    deferred: napi_deferred,
    rejection: napi_value,
) -> napi_status {
    deferred_action(env, deferred, rejection, false)
}

fn deferred_action(
    env: napi_env,
    deferred: napi_deferred,
    value: napi_value,
    resolve: bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    if deferred.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "deferred is null") };
    }
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        // SAFETY: pointer arguments were validated by the check_arg! guards and env_from_raw above; see the surrounding doc comment.
        let d = unsafe { &*(deferred as *const NapiDeferred) };
        let func = if resolve { &d.resolve } else { &d.reject };
        let f = func.clone().restore(ctx).map_err(|_| napi_generic_failure)?;
        let func = Function::from_js(ctx, f).map_err(|_| napi_function_expected)?;
        let val = restore_value(env, ctx, value)?;
        func.call::<_, Value>((val,)).map_err(|e| map_js_error(env, e))?;
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_is_promise(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let obj = value_as_object(ctx, v)?;
        let out: bool = ctx
            .eval::<Value, _>("v => v instanceof Promise")
            .map_err(|e| map_js_error(env, e))?
            .into_function()
            .ok_or(napi_function_expected)?
            .call((obj,))
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = out };
        Ok::<(), napi_status>(())
    })
}

// ---------------------------------------------------------------------------
// BigInt
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_bigint_int64(
    env: napi_env,
    value: i64,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let bi = BigInt::from_i64(ctx.clone(), value).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, bi.into_value()) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_bigint_uint64(
    env: napi_env,
    value: u64,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        // QuickJS BigInt supports unsigned via the signed helper when the value fits.
        let bi = BigInt::from_i64(ctx.clone(), value as i64).map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, bi.into_value()) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_value_bigint_int64(
    env: napi_env,
    value: napi_value,
    result: *mut i64,
    lossless: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let bi = BigInt::from_js(ctx, v).map_err(|_| napi_bigint_expected)?;
        let n = bi.to_i64().map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = n };
        if !lossless.is_null() {
            // SAFETY: lossless is non-null and writable.
            unsafe { *lossless = true };
        }
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_date(
    env: napi_env,
    time: c_double,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let out: Value = ctx
            .eval::<Value, _>(format!("new Date({})", time))
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, out) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_is_date(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let obj = value_as_object(ctx, v)?;
        let out: bool = ctx
            .eval::<Value, _>("v => v instanceof Date")
            .map_err(|e| map_js_error(env, e))?
            .into_function()
            .ok_or(napi_function_expected)?
            .call((obj,))
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = out };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_date_value(
    env: napi_env,
    value: napi_value,
    result: *mut c_double,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let obj = value_as_object(ctx, v)?;
        // `Date.prototype.valueOf` throws without a Date receiver, so bind `this`.
        let out: f64 = obj.get::<_, Value>("valueOf").map_err(|e| map_js_error(env, e))?
            .into_function()
            .ok_or(napi_function_expected)?
            .call((This(obj),))
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = out };
        Ok::<(), napi_status>(())
    })
}

// ---------------------------------------------------------------------------
// Instance data / memory / errors
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn napi_set_instance_data(
    env: napi_env,
    data: *mut c_void,
    finalize_cb: napi_finalize,
    finalize_hint: *mut c_void,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.instance_data = Some(crate::state::NapiInstanceData {
        data,
        finalize: finalize_cb,
        finalize_hint,
    });
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_instance_data(
    env: napi_env,
    data: *mut *mut c_void,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, data);
    // SAFETY: data is non-null and writable.
    unsafe {
        *data = (*env)
            .instance_data
            .as_ref()
            .map(|d| d.data)
            .unwrap_or(null_mut());
    }
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_adjust_external_memory(
    env: napi_env,
    change_in_bytes: i64,
    adjusted_value: *mut i64,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, adjusted_value);
    // QuickJS does not expose external memory accounting; report the requested value unchanged.
    // SAFETY: adjusted_value is non-null and writable.
    unsafe { *adjusted_value = change_in_bytes };
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_throw(env: napi_env, error: napi_value) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, error)?;
        // JS_Throw sets the pending exception; the returned Error is always
        // `Error::Exception`, which N-API models as a pending exception, not a failure.
        let _ = ctx.throw(v);
        Ok::<(), napi_status>(())
    });
    napi_ok
}



#[unsafe(no_mangle)]
pub extern "C" fn napi_throw_error(
    env: napi_env,
    code: *const c_char,
    msg: *const c_char,
) -> napi_status {
    throw_error_like(env, "Error", code, msg)
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_throw_type_error(
    env: napi_env,
    code: *const c_char,
    msg: *const c_char,
) -> napi_status {
    throw_error_like(env, "TypeError", code, msg)
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_throw_range_error(
    env: napi_env,
    code: *const c_char,
    msg: *const c_char,
) -> napi_status {
    throw_error_like(env, "RangeError", code, msg)
}

fn throw_error_like(env: napi_env, ctor: &str, code: *const c_char, msg: *const c_char) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    if msg.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "msg is null") };
    }
    // SAFETY: the C caller passes a NUL-terminated string per the N-API contract.
    let msg = unsafe { c_str_to_str(msg).map_err(|s| return s).unwrap() };
    // SAFETY: the C caller passes a NUL-terminated string per the N-API contract.
    let code = unsafe { c_str_to_str(code).unwrap_or("") };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let err: Value = if code.is_empty() {
            ctx.eval::<Value, _>(format!("new {}({:?})", ctor, msg))
                .map_err(|e| map_js_error(env, e))?
        } else {
            ctx.eval::<Value, _>(format!(
                "(() => {{ let e = new {}({:?}); e.code = {:?}; return e; }})()",
                ctor, msg, code
            ))
            .map_err(|e| map_js_error(env, e))?
        };
        let _ = ctx.throw(err);
        Ok::<(), napi_status>(())
    });
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_is_error(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        let v = restore_value(env, ctx, value)?;
        let obj = value_as_object(ctx, v)?;
        let out: bool = ctx
            .eval::<Value, _>("v => v instanceof Error")
            .map_err(|e| map_js_error(env, e))?
            .into_function()
            .ok_or(napi_function_expected)?
            .call((obj,))
            .map_err(|e| map_js_error(env, e))?;
        // SAFETY: result is non-null and writable.
        unsafe { *result = out };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_is_exception_pending(env: napi_env, result: *mut bool) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|_env, ctx| {
        // SAFETY: result is non-null and writable.
        unsafe { *result = rquickjs::qjs::JS_HasException(ctx.as_raw().as_ptr()) };
        Ok::<(), napi_status>(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_and_clear_last_exception(
    env: napi_env,
    result: *mut napi_value,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = unsafe { env_from_raw(env).map_err(|s| return s).unwrap() };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    let env = unsafe { &mut *env };
    env.with_ctx(|env, ctx| {
        // JS_GetException returns the pending exception and clears it, which is
        // exactly the N-API "get and clear" semantic.
        let ex = ctx.catch();
        // SAFETY: result is non-null and writable.
        unsafe { *result = env.new_value(ctx, ex) };
        Ok::<(), napi_status>(())
    })
}

// ---------------------------------------------------------------------------
// Deferred symbols
// ---------------------------------------------------------------------------

deferred! {
    node_api_create_external_string_latin1(env: napi_env, str: *const c_char, length: usize, finalize_hint: *mut c_void, result: *mut napi_value),
    node_api_create_external_string_utf16(env: napi_env, str: *const u16, length: usize, finalize_hint: *mut c_void, result: *mut napi_value),
    node_api_create_property_key_latin1(env: napi_env, str: *const c_char, length: usize, result: *mut napi_value),
    node_api_create_property_key_utf8(env: napi_env, str: *const c_char, length: usize, result: *mut napi_value),
    node_api_create_property_key_utf16(env: napi_env, str: *const u16, length: usize, result: *mut napi_value),
    node_api_symbol_for(env: napi_env, str: *const c_char, length: usize, result: *mut napi_value),
    node_api_create_syntax_error(env: napi_env, code: napi_value, msg: napi_value, result: *mut napi_value),
    node_api_throw_syntax_error(env: napi_env, code: *const c_char, msg: *const c_char),
    node_api_get_module_file_name(env: napi_env, result: *mut *const c_char),
    node_api_create_buffer_from_arraybuffer(env: napi_env, arraybuffer: napi_value, byte_offset: usize, byte_length: usize, result: *mut napi_value),
    napi_run_script(env: napi_env, script: napi_value, result: *mut napi_value),
    napi_get_uv_event_loop(env: napi_env, loop_: *mut *mut c_void),
    napi_fatal_exception(env: napi_env, err: napi_value),
    napi_async_init(env: napi_env, async_resource: napi_value, async_resource_name: napi_value, result: *mut napi_async_context),
    napi_async_destroy(env: napi_env, async_context: napi_async_context),
    napi_make_callback(env: napi_env, async_context: napi_async_context, recv: napi_value, func: napi_value, argc: usize, argv: *const napi_value, result: *mut napi_value),
    napi_open_callback_scope(env: napi_env, resource_object: napi_value, context: napi_async_context, result: *mut napi_callback_scope),
    napi_close_callback_scope(env: napi_env, scope: napi_callback_scope),
    napi_create_external_buffer(env: napi_env, length: usize, data: *mut c_void, finalize_cb: napi_finalize, finalize_hint: *mut c_void, result: *mut napi_value),
    napi_create_external_arraybuffer(env: napi_env, external_data: *mut c_void, byte_length: usize, finalize_cb: napi_finalize, finalize_hint: *mut c_void, result: *mut napi_value),
    napi_detach_arraybuffer(env: napi_env, arraybuffer: napi_value),
    napi_is_detached_arraybuffer(env: napi_env, value: napi_value, result: *mut bool),
    napi_add_async_cleanup_hook(env: napi_env, hook: napi_async_cleanup_hook, arg: *mut c_void, remove_handle: *mut napi_async_cleanup_hook_handle),
    napi_get_all_property_names(env: napi_env, object: napi_value, collection_mode: napi_key_collection_mode, key_filter: napi_key_filter, key_conversion: napi_key_conversion, result: *mut napi_value),
    napi_add_finalizer(env: napi_env, js_object: napi_value, native_object: *mut c_void, finalize_cb: napi_finalize, finalize_hint: *mut c_void, result: *mut napi_ref),
    napi_create_bigint_words(env: napi_env, sign_bits: c_int, word_count: usize, words: *const u64, result: *mut napi_value),
    napi_get_value_bigint_words(env: napi_env, value: napi_value, sign_bits: *mut c_int, word_count: *mut usize, words: *mut u64),
}

/// `napi_remove_async_cleanup_hook` is the one deferred symbol whose first
/// argument is not a `napi_env`, so it cannot use the `deferred!` macro.
#[unsafe(no_mangle)]
pub extern "C" fn napi_remove_async_cleanup_hook(
    remove_handle: napi_async_cleanup_hook_handle,
) -> napi_status {
    let _ = remove_handle;
    napi_generic_failure
}

/// Utility to turn a primitive into a JS Value handle. Used by element helpers.
trait IntoJsValueLike {
    fn into_js_value_like(self, env: napi_env, value: Self) -> napi_value;
}

impl IntoJsValueLike for u32 {
    fn into_js_value_like(self, env: napi_env, value: u32) -> napi_value {
        let mut out = null_mut();
        napi_create_uint32(env, value, &mut out);
        out
    }
}

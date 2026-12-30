//! Conformance test for the N-API supported/deferred contract (rust-exthost task 24, FR-006/FR-010).
//!
//! `exports.rs` promises that every exported `napi_*` / `node_api_*` symbol appears in exactly one
//! of `SUPPORTED` and `DEFERRED`. This test enforces the tables' shape, walks `SUPPORTED` with
//! call-result fixtures (every callable symbol is invoked and must return `napi_ok`), and walks
//! `DEFERRED` asserting `napi_generic_failure` plus the `NapiSymbolNotImplemented("<name>")`
//! extended error message. `napi_fatal_error` is the one supported symbol not called: it aborts
//! the process by design.

use std::ffi::{c_char, c_void, CStr};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

use rquickjs::{Context, Runtime};

use exthost_napi::async_work::*;
use exthost_napi::shim::*;
use exthost_napi::*;

const DATA_SENTINEL: usize = 0xD47A_5EED;
const WRAP_SENTINEL: usize = 0xBEEF_CAFE;

struct TestEnv(napi_env);

impl TestEnv {
    fn new() -> Self {
        let runtime = Runtime::new().expect("QuickJS runtime");
        let context = Context::full(&runtime).expect("QuickJS context");
        Self(Box::into_raw(Box::new(NapiEnv::new(runtime, context))) as napi_env)
    }

    fn raw(&self) -> napi_env {
        self.0
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        // Handles created without an open handle scope stay rooted until explicitly freed,
        // and the shim deliberately does not track them. Dropping the env's QuickJS runtime
        // with those roots outstanding aborts (list_empty assertion in JS_FreeRuntime), so
        // tests leak the env; each test binary is short-lived.
        // SAFETY: self.0 came from Box::into_raw in TestEnv::new; reclaiming the Box and
        // forgetting it leaks exactly once, with no double-free.
        let env = unsafe { Box::from_raw(self.0 as *mut NapiEnv) };
        std::mem::forget(env);
    }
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

/// No-op cleanup hook for the supported walk.
unsafe extern "C" fn cleanup_hook_trampoline(_arg: *mut c_void) {}

// ---------------------------------------------------------------------------
// Callback fixtures. Panics cannot cross the FFI boundary, so callbacks record
// their observations in statics and the test asserts after the call returns.
// ---------------------------------------------------------------------------

static CB_INFO_STATUS: AtomicI32 = AtomicI32::new(-1);
static CB_ARGC: AtomicUsize = AtomicUsize::new(usize::MAX);
static CB_ARGV0: AtomicI32 = AtomicI32::new(i32::MIN);
static CB_THIS_OK: AtomicBool = AtomicBool::new(false);
static CB_DATA_OK: AtomicBool = AtomicBool::new(false);
static CB_NT_STATUS: AtomicI32 = AtomicI32::new(-1);
static CB_NT_UNDEFINED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn probe_cb(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argc: usize = 4;
    let mut argv: [napi_value; 4] = [null_mut(); 4];
    let mut this_arg: napi_value = null_mut();
    let mut data: *mut c_void = null_mut();
    let status = napi_get_cb_info(env, info, &mut argc, argv.as_mut_ptr(), &mut this_arg, &mut data);
    CB_INFO_STATUS.store(status, Ordering::SeqCst);
    CB_ARGC.store(argc, Ordering::SeqCst);
    CB_THIS_OK.store(!this_arg.is_null(), Ordering::SeqCst);
    CB_DATA_OK.store(data == DATA_SENTINEL as *mut c_void, Ordering::SeqCst);
    let mut arg0: i32 = 0;
    let arg_status = napi_get_value_int32(env, argv[0], &mut arg0);
    if arg_status == napi_ok {
        CB_ARGV0.store(arg0, Ordering::SeqCst);
    }
    let mut target: napi_value = null_mut();
    let nt_status = napi_get_new_target(env, info, &mut target);
    CB_NT_STATUS.store(nt_status, Ordering::SeqCst);
    let mut tt = napi_valuetype::napi_undefined;
    napi_typeof(env, target, &mut tt);
    CB_NT_UNDEFINED.store(tt == napi_valuetype::napi_undefined, Ordering::SeqCst);
    let mut out: napi_value = null_mut();
    napi_create_int32(env, 7, &mut out);
    out
}

static CTOR_NT_OK: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn ctor_cb(env: napi_env, info: napi_callback_info) -> napi_value {
    let mut argc: usize = 0;
    let mut this_arg: napi_value = null_mut();
    let mut data: *mut c_void = null_mut();
    napi_get_cb_info(env, info, &mut argc, null_mut(), &mut this_arg, &mut data);
    let mut target: napi_value = null_mut();
    let status = napi_get_new_target(env, info, &mut target);
    CTOR_NT_OK.store(status == napi_ok && !target.is_null(), Ordering::SeqCst);
    this_arg
}

unsafe extern "C" fn noop_tsfn_cb(
    _env: napi_env,
    _js_cb: napi_value,
    _context: *mut c_void,
    _data: *mut c_void,
) {
}

/// A callback that creates a temporary handle it never returns: with the implicit callback handle
/// scope (helpers.rs `make_callback`) the handle must be released when the callback returns, so it must
/// not appear in the caller's scope. Records whether the string handle was created.
static CB_TEMP_CREATED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn temp_handle_cb(env: napi_env, _info: napi_callback_info) -> napi_value {
    let mut temp: napi_value = null_mut();
    let status = napi_create_string_utf8(env, b"temp\0".as_ptr() as *const c_char, 4, &mut temp);
    CB_TEMP_CREATED.store(status == napi_ok && !temp.is_null(), Ordering::SeqCst);
    let mut out: napi_value = null_mut();
    napi_create_int32(env, 11, &mut out);
    out
}

/// A callback that throws via `napi_throw_error` and returns NULL, as a failing addon callback does.
unsafe extern "C" fn throwing_cb(env: napi_env, _info: napi_callback_info) -> napi_value {
    napi_throw_error(env, null(), b"boom from native\0".as_ptr() as *const c_char);
    null_mut()
}

// ---------------------------------------------------------------------------
// Table shape and lookup
// ---------------------------------------------------------------------------

#[test]
fn supported_table_is_sorted() {
    assert!(
        SUPPORTED.windows(2).all(|w| w[0] < w[1]),
        "SUPPORTED is not strictly sorted"
    );
}

#[test]
fn deferred_table_is_sorted() {
    assert!(
        DEFERRED.windows(2).all(|w| w[0] < w[1]),
        "DEFERRED is not strictly sorted"
    );
}

#[test]
fn tables_are_disjoint() {
    for name in SUPPORTED {
        assert!(
            DEFERRED.binary_search(name).is_err(),
            "{name} appears in both SUPPORTED and DEFERRED"
        );
    }
}

#[test]
fn lookup_matches_tables() {
    for name in SUPPORTED {
        assert!(is_supported(name), "is_supported({name}) is false");
        assert!(!is_deferred(name), "is_deferred({name}) is true");
    }
    for name in DEFERRED {
        assert!(is_deferred(name), "is_deferred({name}) is false");
        assert!(!is_supported(name), "is_supported({name}) is true");
    }
    assert!(!is_supported("napi_no_such_symbol"));
    assert!(!is_deferred("napi_no_such_symbol"));
}

// ---------------------------------------------------------------------------
// Callback scope and exception propagation (helpers.rs `make_callback`).
// ---------------------------------------------------------------------------

/// A native callback gets an implicit handle scope: the temporary handles it creates must be released
/// when it returns, not leak into the caller's scope. Fails if `make_callback` stops opening the scope
/// (the callback's `this`/temporary handles then land in the caller's scope, growing it).
#[test]
fn a_native_callback_releases_the_handles_it_creates() {
    let guard = TestEnv::new();
    let env = guard.raw();
    let mut f: napi_value = null_mut();
    assert_eq!(
        napi_create_function(
            env,
            b"temp\0".as_ptr() as *const c_char,
            4,
            Some(temp_handle_cb),
            null_mut(),
            &mut f,
        ),
        napi_ok
    );

    // The caller opens its own scope, as a native frame does around a call.
    // SAFETY: env is the live boxed env from TestEnv::new; env_from_raw validates non-null.
    let env_ref = unsafe { exthost_napi::state::env_from_raw(env) }.expect("env_from_raw");
    // SAFETY: env_ref is the live env pointer just validated.
    let caller_scope = unsafe { (*env_ref).open_scope(false) };

    let mut recv: napi_value = null_mut();
    assert_eq!(napi_get_undefined(env, &mut recv), napi_ok);
    // SAFETY: caller_scope is the scope opened above and is still current.
    let before = unsafe { (*caller_scope).values.len() };

    // `result = null` so the call creates no result handle of its own; any growth is the callback's.
    assert_eq!(
        napi_call_function(env, recv, f, 0, null(), null_mut()),
        napi_ok,
        "last error: {}",
        last_error_message(env)
    );
    assert!(CB_TEMP_CREATED.load(Ordering::SeqCst), "the callback created a temporary handle");

    // SAFETY: caller_scope is the scope opened above and is still current.
    let after = unsafe { (*caller_scope).values.len() };
    assert_eq!(
        after, before,
        "the callback's temporary handle leaked into the caller's scope"
    );

    // SAFETY: caller_scope is the scope opened above and is still current.
    unsafe { (*env_ref).close_scope(caller_scope) };
}

/// A callback that throws (sets a pending exception and returns NULL) propagates that exception to
/// JavaScript rather than resolving to `undefined`. Fails if `make_callback` drops the pending
/// exception and reports success.
#[test]
fn a_native_callback_throw_reaches_javascript() {
    let guard = TestEnv::new();
    let env = guard.raw();
    let mut f: napi_value = null_mut();
    assert_eq!(
        napi_create_function(
            env,
            b"boom\0".as_ptr() as *const c_char,
            4,
            Some(throwing_cb),
            null_mut(),
            &mut f,
        ),
        napi_ok
    );
    let mut recv: napi_value = null_mut();
    assert_eq!(napi_get_undefined(env, &mut recv), napi_ok);

    let status = napi_call_function(env, recv, f, 0, null(), null_mut());
    assert_ne!(status, napi_ok, "a callback that throws must not report success");

    let mut pending = false;
    assert_eq!(napi_is_exception_pending(env, &mut pending), napi_ok);
    assert!(pending, "the callback's exception stayed pending on the context");

    // Drain the exception so the env leaks cleanly at teardown.
    let mut ex: napi_value = null_mut();
    assert_eq!(napi_get_and_clear_last_exception(env, &mut ex), napi_ok);
    assert!(!ex.is_null(), "the pending exception is a real value");
}

// ---------------------------------------------------------------------------
// SUPPORTED walk: call every supported symbol with a valid fixture.
// ---------------------------------------------------------------------------

#[test]
fn supported_symbols_walk() {
    let guard = TestEnv::new();
    let env = guard.raw();
    let mut called: Vec<&'static str> = Vec::new();

    macro_rules! step {
        ($name:literal, $call:expr) => {{
            called.push($name);
            let status: napi_status = $call;
            assert_eq!(
                status,
                napi_ok,
                "{} returned {} (last error: {})",
                $name,
                status,
                last_error_message(env)
            );
        }};
    }

    // -- env / module / versions -------------------------------------------
    step!("napi_get_version", {
        let mut version: u32 = 0;
        let status = napi_get_version(env, &mut version);
        assert!(version >= 1, "N-API version must be >= 1");
        status
    });
    step!("napi_get_node_version", {
        let mut version: *const napi_node_version = null();
        let status = napi_get_node_version(env, &mut version);
        assert!(!version.is_null());
        status
    });
    step!("napi_get_last_error_info", {
        let mut info: *const napi_extended_error_info = null();
        napi_get_last_error_info(env, &mut info)
    });
    step!("napi_module_register", napi_module_register(null_mut()));
    step!("napi_adjust_external_memory", {
        let mut adjusted: i64 = 0;
        napi_adjust_external_memory(env, 128, &mut adjusted)
    });
    step!("napi_add_env_cleanup_hook", napi_add_env_cleanup_hook(env, Some(cleanup_hook_trampoline), null_mut()));
    step!("napi_remove_env_cleanup_hook", napi_remove_env_cleanup_hook(env, Some(cleanup_hook_trampoline), null_mut()));

    // -- handle scopes ------------------------------------------------------
    step!("napi_open_handle_scope", {
        let mut scope: napi_handle_scope = null_mut();
        let status = napi_open_handle_scope(env, &mut scope);
        assert!(!scope.is_null());
        assert_eq!(napi_close_handle_scope(env, scope), napi_ok);
        called.push("napi_close_handle_scope");
        status
    });
    step!("napi_open_escapable_handle_scope", {
        let mut scope: napi_escapable_handle_scope = null_mut();
        let status = napi_open_escapable_handle_scope(env, &mut scope);
        assert!(!scope.is_null());
        let mut inner: napi_value = null_mut();
        assert_eq!(napi_create_int32(env, 3, &mut inner), napi_ok);
        let mut escaped: napi_value = null_mut();
        assert_eq!(napi_escape_handle(env, scope, inner, &mut escaped), napi_ok);
        called.push("napi_escape_handle");
        assert_eq!(napi_close_escapable_handle_scope(env, scope), napi_ok);
        called.push("napi_close_escapable_handle_scope");
        // The escaped handle outlives its scope.
        let mut n: i32 = 0;
        assert_eq!(napi_get_value_int32(env, escaped, &mut n), napi_ok);
        assert_eq!(n, 3);
        status
    });

    // -- primitive creation and readback -------------------------------------
    step!("napi_get_undefined", {
        let mut v: napi_value = null_mut();
        let status = napi_get_undefined(env, &mut v);
        let mut t = napi_valuetype::napi_undefined;
        assert_eq!(napi_typeof(env, v, &mut t), napi_ok);
        called.push("napi_typeof");
        assert_eq!(t, napi_valuetype::napi_undefined);
        status
    });
    step!("napi_get_null", {
        let mut v: napi_value = null_mut();
        let status = napi_get_null(env, &mut v);
        let mut t = napi_valuetype::napi_undefined;
        assert_eq!(napi_typeof(env, v, &mut t), napi_ok);
        assert_eq!(t, napi_valuetype::napi_null);
        status
    });
    step!("napi_get_global", {
        let mut g: napi_value = null_mut();
        let status = napi_get_global(env, &mut g);
        assert!(!g.is_null());
        status
    });
    step!("napi_get_boolean", {
        let mut v: napi_value = null_mut();
        let status = napi_get_boolean(env, true, &mut v);
        let mut b = false;
        assert_eq!(napi_get_value_bool(env, v, &mut b), napi_ok);
        called.push("napi_get_value_bool");
        assert!(b);
        status
    });
    step!("napi_create_int32", {
        let mut v: napi_value = null_mut();
        let status = napi_create_int32(env, -12, &mut v);
        let mut n: i32 = 0;
        assert_eq!(napi_get_value_int32(env, v, &mut n), napi_ok);
        called.push("napi_get_value_int32");
        assert_eq!(n, -12);
        status
    });
    step!("napi_create_uint32", {
        let mut v: napi_value = null_mut();
        let status = napi_create_uint32(env, 12, &mut v);
        let mut n: u32 = 0;
        assert_eq!(napi_get_value_uint32(env, v, &mut n), napi_ok);
        called.push("napi_get_value_uint32");
        assert_eq!(n, 12);
        status
    });
    step!("napi_create_int64", {
        let mut v: napi_value = null_mut();
        let status = napi_create_int64(env, -5_000_000_000, &mut v);
        let mut n: i64 = 0;
        assert_eq!(napi_get_value_int64(env, v, &mut n), napi_ok);
        called.push("napi_get_value_int64");
        assert_eq!(n, -5_000_000_000);
        status
    });
    step!("napi_create_double", {
        let mut v: napi_value = null_mut();
        let status = napi_create_double(env, 2.5, &mut v);
        let mut n: f64 = 0.0;
        assert_eq!(napi_get_value_double(env, v, &mut n), napi_ok);
        called.push("napi_get_value_double");
        assert_eq!(n, 2.5);
        status
    });
    step!("napi_create_string_utf8", {
        let mut v: napi_value = null_mut();
        let status = napi_create_string_utf8(env, b"hello".as_ptr() as *const c_char, 5, &mut v);
        let mut buf = [0u8; 16];
        let mut written: usize = 0;
        assert_eq!(
            napi_get_value_string_utf8(env, v, buf.as_mut_ptr() as *mut c_char, 16, &mut written),
            napi_ok
        );
        called.push("napi_get_value_string_utf8");
        assert_eq!(written, 5);
        assert_eq!(&buf[..5], b"hello");
        status
    });
    step!("napi_create_string_latin1", {
        let mut v: napi_value = null_mut();
        let status = napi_create_string_latin1(env, b"hi".as_ptr() as *const c_char, 2, &mut v);
        let mut buf = [0u8; 8];
        let mut written: usize = 0;
        assert_eq!(
            napi_get_value_string_latin1(env, v, buf.as_mut_ptr() as *mut c_char, 8, &mut written),
            napi_ok
        );
        called.push("napi_get_value_string_latin1");
        assert_eq!(&buf[..written], b"hi");
        status
    });
    step!("napi_create_string_utf16", {
        let s16: Vec<u16> = "hi".encode_utf16().collect();
        let mut v: napi_value = null_mut();
        let status = napi_create_string_utf16(env, s16.as_ptr(), s16.len(), &mut v);
        let mut buf = [0u16; 8];
        let mut written: usize = 0;
        assert_eq!(napi_get_value_string_utf16(env, v, buf.as_mut_ptr(), 8, &mut written), napi_ok);
        called.push("napi_get_value_string_utf16");
        assert_eq!(&buf[..written], &s16[..]);
        status
    });
    step!("napi_create_symbol", {
        let mut v: napi_value = null_mut();
        let status = napi_create_symbol(env, null_mut(), &mut v);
        let mut t = napi_valuetype::napi_undefined;
        assert_eq!(napi_typeof(env, v, &mut t), napi_ok);
        assert_eq!(t, napi_valuetype::napi_symbol);
        status
    });
    step!("napi_create_external", {
        let mut v: napi_value = null_mut();
        let status = napi_create_external(env, WRAP_SENTINEL as *mut c_void, None, null_mut(), &mut v);
        let mut out: *mut c_void = null_mut();
        assert_eq!(napi_get_value_external(env, v, &mut out), napi_ok);
        called.push("napi_get_value_external");
        assert_eq!(out, WRAP_SENTINEL as *mut c_void);
        status
    });
    step!("napi_create_bigint_int64", {
        let mut v: napi_value = null_mut();
        let status = napi_create_bigint_int64(env, -42, &mut v);
        let mut n: i64 = 0;
        let mut lossless = false;
        assert_eq!(napi_get_value_bigint_int64(env, v, &mut n, &mut lossless), napi_ok);
        called.push("napi_get_value_bigint_int64");
        assert_eq!(n, -42);
        assert!(lossless);
        status
    });
    step!("napi_create_bigint_uint64", {
        let mut v: napi_value = null_mut();
        let status = napi_create_bigint_uint64(env, 42, &mut v);
        let mut t = napi_valuetype::napi_undefined;
        assert_eq!(napi_typeof(env, v, &mut t), napi_ok);
        assert_eq!(t, napi_valuetype::napi_bigint);
        status
    });

    // -- coercions ------------------------------------------------------------
    step!("napi_coerce_to_number", {
        let mut s: napi_value = null_mut();
        assert_eq!(napi_create_string_utf8(env, b"42".as_ptr() as *const c_char, 2, &mut s), napi_ok);
        let mut n: napi_value = null_mut();
        let status = napi_coerce_to_number(env, s, &mut n);
        let mut d: f64 = 0.0;
        assert_eq!(napi_get_value_double(env, n, &mut d), napi_ok);
        assert_eq!(d, 42.0);
        status
    });
    step!("napi_coerce_to_bool", {
        let mut z: napi_value = null_mut();
        assert_eq!(napi_create_int32(env, 0, &mut z), napi_ok);
        let mut b: napi_value = null_mut();
        let status = napi_coerce_to_bool(env, z, &mut b);
        let mut v = true;
        assert_eq!(napi_get_value_bool(env, b, &mut v), napi_ok);
        assert!(!v);
        status
    });
    step!("napi_coerce_to_string", {
        let mut n: napi_value = null_mut();
        assert_eq!(napi_create_int32(env, 7, &mut n), napi_ok);
        let mut s: napi_value = null_mut();
        let status = napi_coerce_to_string(env, n, &mut s);
        let mut buf = [0u8; 8];
        let mut written: usize = 0;
        assert_eq!(
            napi_get_value_string_utf8(env, s, buf.as_mut_ptr() as *mut c_char, 8, &mut written),
            napi_ok
        );
        assert_eq!(&buf[..written], b"7");
        status
    });
    step!("napi_coerce_to_object", {
        let mut n: napi_value = null_mut();
        assert_eq!(napi_create_int32(env, 7, &mut n), napi_ok);
        let mut o: napi_value = null_mut();
        let status = napi_coerce_to_object(env, n, &mut o);
        let mut t = napi_valuetype::napi_undefined;
        assert_eq!(napi_typeof(env, o, &mut t), napi_ok);
        assert_eq!(t, napi_valuetype::napi_object);
        status
    });

    // -- objects, properties, elements ----------------------------------------
    let mut obj: napi_value = null_mut();
    step!("napi_create_object", napi_create_object(env, &mut obj));
    step!("napi_set_named_property", {
        let mut v: napi_value = null_mut();
        assert_eq!(napi_create_int32(env, 5, &mut v), napi_ok);
        napi_set_named_property(env, obj, b"k\0".as_ptr() as *const c_char, v)
    });
    step!("napi_has_named_property", {
        let mut found = false;
        let status = napi_has_named_property(env, obj, b"k\0".as_ptr() as *const c_char, &mut found);
        assert!(found);
        status
    });
    step!("napi_get_named_property", {
        let mut v: napi_value = null_mut();
        let status = napi_get_named_property(env, obj, b"k\0".as_ptr() as *const c_char, &mut v);
        let mut n: i32 = 0;
        assert_eq!(napi_get_value_int32(env, v, &mut n), napi_ok);
        assert_eq!(n, 5);
        status
    });
    step!("napi_has_own_property", {
        let mut key: napi_value = null_mut();
        assert_eq!(napi_create_string_utf8(env, b"k".as_ptr() as *const c_char, 1, &mut key), napi_ok);
        let mut found = false;
        let status = napi_has_own_property(env, obj, key, &mut found);
        assert!(found);
        status
    });
    step!("napi_set_property", {
        let mut key: napi_value = null_mut();
        assert_eq!(napi_create_string_utf8(env, b"j".as_ptr() as *const c_char, 1, &mut key), napi_ok);
        let mut v: napi_value = null_mut();
        assert_eq!(napi_create_int32(env, 9, &mut v), napi_ok);
        let status = napi_set_property(env, obj, key, v);
        let mut found = false;
        assert_eq!(napi_has_property(env, obj, key, &mut found), napi_ok);
        called.push("napi_has_property");
        assert!(found);
        let mut back: napi_value = null_mut();
        assert_eq!(napi_get_property(env, obj, key, &mut back), napi_ok);
        called.push("napi_get_property");
        let mut n: i32 = 0;
        assert_eq!(napi_get_value_int32(env, back, &mut n), napi_ok);
        assert_eq!(n, 9);
        status
    });
    step!("napi_delete_property", {
        let mut key: napi_value = null_mut();
        assert_eq!(napi_create_string_utf8(env, b"j".as_ptr() as *const c_char, 1, &mut key), napi_ok);
        let mut deleted = false;
        let status = napi_delete_property(env, obj, key, &mut deleted);
        assert!(deleted);
        status
    });
    step!("napi_get_property_names", {
        let mut names: napi_value = null_mut();
        let status = napi_get_property_names(env, obj, &mut names);
        let mut len: u32 = 0;
        assert_eq!(napi_get_array_length(env, names, &mut len), napi_ok);
        called.push("napi_get_array_length");
        assert!(len >= 1, "expected at least the 'k' property");
        status
    });
    step!("napi_get_prototype", {
        let mut proto: napi_value = null_mut();
        let status = napi_get_prototype(env, obj, &mut proto);
        assert!(!proto.is_null());
        status
    });
    step!("napi_define_properties", {
        let mut v: napi_value = null_mut();
        assert_eq!(napi_create_int32(env, 11, &mut v), napi_ok);
        let desc = napi_property_descriptor {
            utf8name: b"w\0".as_ptr() as *const c_char,
            name: null_mut(),
            method: None,
            getter: None,
            setter: None,
            value: v,
            attributes: napi_default,
            data: null_mut(),
        };
        let status = napi_define_properties(env, obj, 1, &desc);
        let mut found = false;
        assert_eq!(napi_has_named_property(env, obj, b"w\0".as_ptr() as *const c_char, &mut found), napi_ok);
        assert!(found);
        status
    });
    step!("napi_object_freeze", napi_object_freeze(env, obj));
    step!("napi_object_seal", {
        let mut o2: napi_value = null_mut();
        assert_eq!(napi_create_object(env, &mut o2), napi_ok);
        napi_object_seal(env, o2)
    });

    // -- arrays and elements ---------------------------------------------------
    let mut arr: napi_value = null_mut();
    step!("napi_create_array", napi_create_array(env, &mut arr));
    step!("napi_is_array", {
        let mut is = false;
        let status = napi_is_array(env, arr, &mut is);
        assert!(is);
        status
    });
    step!("napi_create_array_with_length", {
        let mut a: napi_value = null_mut();
        let status = napi_create_array_with_length(env, 2, &mut a);
        let mut len: u32 = 0;
        assert_eq!(napi_get_array_length(env, a, &mut len), napi_ok);
        assert_eq!(len, 2);
        status
    });
    step!("napi_set_element", {
        let mut v: napi_value = null_mut();
        assert_eq!(napi_create_int32(env, 33, &mut v), napi_ok);
        let status = napi_set_element(env, arr, 0, v);
        let mut found = false;
        assert_eq!(napi_has_element(env, arr, 0, &mut found), napi_ok);
        called.push("napi_has_element");
        assert!(found);
        let mut back: napi_value = null_mut();
        assert_eq!(napi_get_element(env, arr, 0, &mut back), napi_ok);
        called.push("napi_get_element");
        let mut n: i32 = 0;
        assert_eq!(napi_get_value_int32(env, back, &mut n), napi_ok);
        assert_eq!(n, 33);
        status
    });
    step!("napi_delete_element", {
        let mut deleted = false;
        let status = napi_delete_element(env, arr, 0, &mut deleted);
        assert!(deleted);
        status
    });

    // -- strict equals / instanceof -------------------------------------------
    step!("napi_strict_equals", {
        let mut a: napi_value = null_mut();
        let mut b: napi_value = null_mut();
        assert_eq!(napi_create_int32(env, 1, &mut a), napi_ok);
        assert_eq!(napi_create_int32(env, 2, &mut b), napi_ok);
        let mut same = true;
        let status = napi_strict_equals(env, a, a, &mut same);
        assert!(same);
        assert_eq!(napi_strict_equals(env, a, b, &mut same), napi_ok);
        assert!(!same);
        status
    });
    step!("napi_instanceof", {
        let mut g: napi_value = null_mut();
        assert_eq!(napi_get_global(env, &mut g), napi_ok);
        let mut ctor: napi_value = null_mut();
        assert_eq!(
            napi_get_named_property(env, g, b"Array\0".as_ptr() as *const c_char, &mut ctor),
            napi_ok
        );
        let mut is = false;
        let status = napi_instanceof(env, arr, ctor, &mut is);
        assert!(is, "array must be instanceof Array");
        status
    });

    // -- binary data -----------------------------------------------------------
    let mut ab: napi_value = null_mut();
    step!("napi_create_arraybuffer", {
        let mut data: *mut c_void = null_mut();
        let status = napi_create_arraybuffer(env, 8, &mut data, &mut ab);
        assert!(!data.is_null());
        status
    });
    step!("napi_is_arraybuffer", {
        let mut is = false;
        let status = napi_is_arraybuffer(env, ab, &mut is);
        assert!(is);
        status
    });
    step!("napi_get_arraybuffer_info", {
        let mut data: *mut c_void = null_mut();
        let mut len: usize = 0;
        let status = napi_get_arraybuffer_info(env, ab, &mut data, &mut len);
        assert_eq!(len, 8);
        status
    });
    step!("napi_create_typedarray", {
        let mut ta: napi_value = null_mut();
        let status =
            napi_create_typedarray(env, napi_typedarray_type::napi_uint8_array, 4, ab, 0, &mut ta);
        let mut is = false;
        assert_eq!(napi_is_typedarray(env, ta, &mut is), napi_ok);
        called.push("napi_is_typedarray");
        assert!(is);
        let mut ty = napi_typedarray_type::napi_int8_array;
        let mut len: usize = 0;
        let mut data: *mut c_void = null_mut();
        let mut ab2: napi_value = null_mut();
        let mut off: usize = usize::MAX;
        assert_eq!(
            napi_get_typedarray_info(env, ta, &mut ty, &mut len, &mut data, &mut ab2, &mut off),
            napi_ok
        );
        called.push("napi_get_typedarray_info");
        assert_eq!(ty, napi_typedarray_type::napi_uint8_array);
        assert_eq!(len, 4);
        assert_eq!(off, 0);
        status
    });
    step!("napi_create_dataview", {
        let mut dv: napi_value = null_mut();
        let status = napi_create_dataview(env, 4, ab, 0, &mut dv);
        let mut is = false;
        assert_eq!(napi_is_dataview(env, dv, &mut is), napi_ok);
        called.push("napi_is_dataview");
        assert!(is);
        let mut len: usize = 0;
        let mut data: *mut c_void = null_mut();
        let mut ab2: napi_value = null_mut();
        let mut off: usize = usize::MAX;
        assert_eq!(napi_get_dataview_info(env, dv, &mut len, &mut data, &mut ab2, &mut off), napi_ok);
        called.push("napi_get_dataview_info");
        assert_eq!(len, 4);
        status
    });
    step!("napi_create_buffer", {
        let mut data: *mut c_void = null_mut();
        let mut buf: napi_value = null_mut();
        let status = napi_create_buffer(env, 8, &mut data, &mut buf);
        assert!(!data.is_null());
        let mut is = false;
        assert_eq!(napi_is_buffer(env, buf, &mut is), napi_ok);
        called.push("napi_is_buffer");
        assert!(is);
        let mut d2: *mut c_void = null_mut();
        let mut len: usize = 0;
        assert_eq!(napi_get_buffer_info(env, buf, &mut d2, &mut len), napi_ok);
        called.push("napi_get_buffer_info");
        assert_eq!(len, 8);
        status
    });
    step!("napi_create_buffer_copy", {
        let src = [1u8, 2, 3, 4];
        let mut data: *mut c_void = null_mut();
        let mut buf: napi_value = null_mut();
        let status = napi_create_buffer_copy(env, 4, src.as_ptr() as *const c_void, &mut data, &mut buf);
        // SAFETY: napi_create_buffer_copy returned ok, so data points at a live 4-byte buffer.
        assert_eq!(unsafe { *(data as *const u8) }, 1);
        status
    });

    // -- dates -----------------------------------------------------------------
    step!("napi_create_date", {
        let mut d: napi_value = null_mut();
        // Date times are TimeClip integers in JS, so use an integral timestamp.
        let status = napi_create_date(env, 1_234_567_890.0, &mut d);
        let mut is = false;
        assert_eq!(napi_is_date(env, d, &mut is), napi_ok);
        called.push("napi_is_date");
        assert!(is);
        let mut ms: f64 = 0.0;
        assert_eq!(napi_get_date_value(env, d, &mut ms), napi_ok);
        called.push("napi_get_date_value");
        assert_eq!(ms, 1_234_567_890.0);
        status
    });

    // -- functions and classes ---------------------------------------------------
    step!("napi_create_function", {
        let mut f: napi_value = null_mut();
        let status = napi_create_function(
            env,
            b"probe\0".as_ptr() as *const c_char,
            5,
            Some(probe_cb),
            DATA_SENTINEL as *mut c_void,
            &mut f,
        );
        let mut recv: napi_value = null_mut();
        assert_eq!(napi_get_undefined(env, &mut recv), napi_ok);
        let mut arg: napi_value = null_mut();
        assert_eq!(napi_create_int32(env, 5, &mut arg), napi_ok);
        let args = [arg];
        let mut result: napi_value = null_mut();
        assert_eq!(
            napi_call_function(env, recv, f, 1, args.as_ptr(), &mut result),
            napi_ok,
            "last error: {}",
            last_error_message(env)
        );
        called.push("napi_call_function");
        let mut n: i32 = 0;
        assert_eq!(napi_get_value_int32(env, result, &mut n), napi_ok);
        assert_eq!(n, 7, "probe_cb return value must round-trip");
        assert_eq!(CB_INFO_STATUS.load(Ordering::SeqCst), napi_ok);
        called.push("napi_get_cb_info");
        assert_eq!(CB_ARGC.load(Ordering::SeqCst), 1);
        assert_eq!(CB_ARGV0.load(Ordering::SeqCst), 5);
        assert!(CB_THIS_OK.load(Ordering::SeqCst));
        assert!(CB_DATA_OK.load(Ordering::SeqCst), "callback data must round-trip");
        assert_eq!(CB_NT_STATUS.load(Ordering::SeqCst), napi_ok);
        called.push("napi_get_new_target");
        assert!(CB_NT_UNDEFINED.load(Ordering::SeqCst), "new.target of a plain call is undefined");
        status
    });
    step!("napi_define_class", {
        let mut ctor: napi_value = null_mut();
        let status = napi_define_class(
            env,
            b"Cone\0".as_ptr() as *const c_char,
            4,
            Some(ctor_cb),
            null_mut(),
            0,
            null(),
            &mut ctor,
        );
        let mut inst: napi_value = null_mut();
        assert_eq!(napi_new_instance(env, ctor, 0, null(), &mut inst), napi_ok);
        called.push("napi_new_instance");
        let mut t = napi_valuetype::napi_undefined;
        assert_eq!(napi_typeof(env, inst, &mut t), napi_ok);
        assert_eq!(t, napi_valuetype::napi_object);
        assert!(CTOR_NT_OK.load(Ordering::SeqCst), "new.target inside a constructor must be non-null");
        let mut is = false;
        assert_eq!(napi_instanceof(env, inst, ctor, &mut is), napi_ok);
        assert!(is);
        status
    });

    // -- references --------------------------------------------------------------
    step!("napi_create_reference", {
        let mut r: napi_ref = null_mut();
        let status = napi_create_reference(env, obj, 1, &mut r);
        let mut count: u32 = 0;
        assert_eq!(napi_reference_ref(env, r, &mut count), napi_ok);
        called.push("napi_reference_ref");
        assert_eq!(count, 2);
        assert_eq!(napi_reference_unref(env, r, &mut count), napi_ok);
        called.push("napi_reference_unref");
        assert_eq!(count, 1);
        let mut back: napi_value = null_mut();
        assert_eq!(napi_get_reference_value(env, r, &mut back), napi_ok);
        called.push("napi_get_reference_value");
        let mut same = false;
        assert_eq!(napi_strict_equals(env, back, obj, &mut same), napi_ok);
        assert!(same);
        assert_eq!(napi_delete_reference(env, r), napi_ok);
        called.push("napi_delete_reference");
        status
    });

    // -- wrapping and type tags ----------------------------------------------------
    step!("napi_wrap", {
        let mut o: napi_value = null_mut();
        assert_eq!(napi_create_object(env, &mut o), napi_ok);
        let mut r: napi_ref = null_mut();
        let status = napi_wrap(env, o, WRAP_SENTINEL as *mut c_void, None, null_mut(), &mut r);
        let mut p: *mut c_void = null_mut();
        assert_eq!(napi_unwrap(env, o, &mut p), napi_ok);
        called.push("napi_unwrap");
        assert_eq!(p, WRAP_SENTINEL as *mut c_void);
        let mut p2: *mut c_void = null_mut();
        assert_eq!(napi_remove_wrap(env, o, &mut p2), napi_ok);
        called.push("napi_remove_wrap");
        assert_eq!(p2, WRAP_SENTINEL as *mut c_void);
        status
    });
    step!("napi_type_tag_object", {
        static TAG: napi_type_tag = napi_type_tag { lower: 0x0123_4567_89AB_CDEF, upper: 1 };
        static OTHER: napi_type_tag = napi_type_tag { lower: 0xFFFF_0000_1111_2222, upper: 2 };
        let mut o: napi_value = null_mut();
        assert_eq!(napi_create_object(env, &mut o), napi_ok);
        let status = napi_type_tag_object(env, o, &TAG);
        let mut matches = false;
        assert_eq!(napi_check_object_type_tag(env, o, &TAG, &mut matches), napi_ok);
        called.push("napi_check_object_type_tag");
        assert!(matches);
        assert_eq!(napi_check_object_type_tag(env, o, &OTHER, &mut matches), napi_ok);
        assert!(!matches);
        status
    });

    // -- errors and exceptions -----------------------------------------------------
    step!("napi_create_error", {
        let mut msg: napi_value = null_mut();
        assert_eq!(napi_create_string_utf8(env, b"boom".as_ptr() as *const c_char, 4, &mut msg), napi_ok);
        let mut e: napi_value = null_mut();
        let status = napi_create_error(env, null_mut(), msg, &mut e);
        let mut is = false;
        assert_eq!(napi_is_error(env, e, &mut is), napi_ok);
        called.push("napi_is_error");
        assert!(is);
        status
    });
    step!("napi_create_type_error", {
        let mut msg: napi_value = null_mut();
        assert_eq!(napi_create_string_utf8(env, b"t".as_ptr() as *const c_char, 1, &mut msg), napi_ok);
        let mut e: napi_value = null_mut();
        let status = napi_create_type_error(env, null_mut(), msg, &mut e);
        let mut is = false;
        assert_eq!(napi_is_error(env, e, &mut is), napi_ok);
        assert!(is);
        status
    });
    step!("napi_create_range_error", {
        let mut msg: napi_value = null_mut();
        assert_eq!(napi_create_string_utf8(env, b"r".as_ptr() as *const c_char, 1, &mut msg), napi_ok);
        let mut e: napi_value = null_mut();
        napi_create_range_error(env, null_mut(), msg, &mut e)
    });
    step!("napi_throw", {
        let mut msg: napi_value = null_mut();
        assert_eq!(napi_create_string_utf8(env, b"x".as_ptr() as *const c_char, 1, &mut msg), napi_ok);
        let mut e: napi_value = null_mut();
        assert_eq!(napi_create_error(env, null_mut(), msg, &mut e), napi_ok);
        let status = napi_throw(env, e);
        let mut pending = false;
        assert_eq!(napi_is_exception_pending(env, &mut pending), napi_ok);
        assert!(pending);
        let mut exc: napi_value = null_mut();
        assert_eq!(napi_get_and_clear_last_exception(env, &mut exc), napi_ok);
        assert!(!exc.is_null());
        assert_eq!(napi_is_exception_pending(env, &mut pending), napi_ok);
        assert!(!pending);
        status
    });
    step!("napi_throw_error", {
        let status = napi_throw_error(env, null(), b"boom\0".as_ptr() as *const c_char);
        let mut pending = false;
        assert_eq!(napi_is_exception_pending(env, &mut pending), napi_ok);
        called.push("napi_is_exception_pending");
        assert!(pending);
        let mut exc: napi_value = null_mut();
        assert_eq!(napi_get_and_clear_last_exception(env, &mut exc), napi_ok);
        called.push("napi_get_and_clear_last_exception");
        status
    });
    step!("napi_throw_type_error", {
        let status = napi_throw_type_error(env, null(), b"t\0".as_ptr() as *const c_char);
        let mut exc: napi_value = null_mut();
        assert_eq!(napi_get_and_clear_last_exception(env, &mut exc), napi_ok);
        status
    });
    step!("napi_throw_range_error", {
        let status = napi_throw_range_error(env, null(), b"r\0".as_ptr() as *const c_char);
        let mut exc: napi_value = null_mut();
        assert_eq!(napi_get_and_clear_last_exception(env, &mut exc), napi_ok);
        status
    });

    // -- promises -------------------------------------------------------------------
    step!("napi_create_promise", {
        let mut deferred: napi_deferred = null_mut();
        let mut promise: napi_value = null_mut();
        let status = napi_create_promise(env, &mut deferred, &mut promise);
        assert!(!deferred.is_null());
        let mut is = false;
        assert_eq!(napi_is_promise(env, promise, &mut is), napi_ok);
        called.push("napi_is_promise");
        assert!(is);
        let mut v: napi_value = null_mut();
        assert_eq!(napi_create_int32(env, 1, &mut v), napi_ok);
        assert_eq!(napi_resolve_deferred(env, deferred, v), napi_ok);
        called.push("napi_resolve_deferred");
        let mut deferred2: napi_deferred = null_mut();
        let mut promise2: napi_value = null_mut();
        assert_eq!(napi_create_promise(env, &mut deferred2, &mut promise2), napi_ok);
        assert_eq!(napi_reject_deferred(env, deferred2, v), napi_ok);
        called.push("napi_reject_deferred");
        status
    });

    // -- instance data ----------------------------------------------------------------
    step!("napi_set_instance_data", {
        let status = napi_set_instance_data(env, DATA_SENTINEL as *mut c_void, None, null_mut());
        let mut p: *mut c_void = null_mut();
        assert_eq!(napi_get_instance_data(env, &mut p), napi_ok);
        called.push("napi_get_instance_data");
        assert_eq!(p, DATA_SENTINEL as *mut c_void);
        status
    });

    // -- async work --------------------------------------------------------------------
    step!("napi_create_async_work", {
        let mut work: napi_async_work = null_mut();
        let status = napi_create_async_work(env, null_mut(), null_mut(), None, None, null_mut(), &mut work);
        assert!(!work.is_null());
        // Cancel is legal before queueing.
        assert_eq!(napi_cancel_async_work(env, work), napi_ok);
        called.push("napi_cancel_async_work");
        // With no execute/complete callbacks and no JS queue, queueing is a no-op completion.
        assert_eq!(napi_queue_async_work(env, work), napi_ok);
        called.push("napi_queue_async_work");
        assert_eq!(napi_delete_async_work(env, work), napi_ok);
        called.push("napi_delete_async_work");
        status
    });

    // -- thread-safe functions ------------------------------------------------------------
    step!("napi_create_threadsafe_function", {
        let mut tsfn: napi_threadsafe_function = null_mut();
        let status = napi_create_threadsafe_function(
            env,
            null_mut(),
            null_mut(),
            null_mut(),
            0,
            1,
            null_mut(),
            None,
            DATA_SENTINEL as *mut c_void,
            Some(noop_tsfn_cb),
            &mut tsfn,
        );
        assert!(!tsfn.is_null());
        let mut ctx: *mut c_void = null_mut();
        assert_eq!(napi_get_threadsafe_function_context(tsfn, &mut ctx), napi_ok);
        called.push("napi_get_threadsafe_function_context");
        assert_eq!(ctx, DATA_SENTINEL as *mut c_void);
        assert_eq!(napi_acquire_threadsafe_function(tsfn), napi_ok);
        called.push("napi_acquire_threadsafe_function");
        assert_eq!(napi_ref_threadsafe_function(env, tsfn), napi_ok);
        called.push("napi_ref_threadsafe_function");
        assert_eq!(
            napi_call_threadsafe_function(tsfn, null_mut(), napi_threadsafe_function_call_mode::napi_tsfn_nonblocking),
            napi_ok
        );
        called.push("napi_call_threadsafe_function");
        assert_eq!(napi_unref_threadsafe_function(env, tsfn), napi_ok);
        called.push("napi_unref_threadsafe_function");
        assert_eq!(
            napi_release_threadsafe_function(tsfn, napi_threadsafe_function_release_mode::napi_tsfn_abort),
            napi_ok
        );
        called.push("napi_release_threadsafe_function");
        status
    });

    // napi_fatal_error aborts the process by design; it is classified by the lookup tests.
    called.push("napi_fatal_error");

    let mut called_sorted = called.clone();
    called_sorted.sort_unstable();
    let mut supported_sorted = SUPPORTED.to_vec();
    supported_sorted.sort_unstable();
    assert_eq!(
        called_sorted, supported_sorted,
        "SUPPORTED walk coverage mismatch:\nwalked but not in table: {:?}\nin table but not walked: {:?}",
        called_sorted.iter().filter(|n| !supported_sorted.contains(n)).collect::<Vec<_>>(),
        supported_sorted.iter().filter(|n| !called_sorted.contains(n)).collect::<Vec<_>>(),
    );
}

// ---------------------------------------------------------------------------
// DEFERRED walk: every deferred symbol fails with NapiSymbolNotImplemented.
// ---------------------------------------------------------------------------

#[test]
fn deferred_symbols_report_not_implemented() {
    let guard = TestEnv::new();
    let env = guard.raw();
    let mut called: Vec<&'static str> = Vec::new();

    macro_rules! step {
        ($name:literal, $call:expr) => {{
            called.push($name);
            let status: napi_status = $call;
            assert_eq!(status, napi_generic_failure, "{} returned {}", $name, status);
            let expected = format!("N-API symbol {} is not implemented", $name);
            assert_eq!(last_error_message(env), expected, "{} message", $name);
        }};
    }

    let mut v: napi_value = null_mut();
    let mut b = false;
    let mut p: *mut c_void = null_mut();

    step!("napi_add_async_cleanup_hook", napi_add_async_cleanup_hook(env, None, null_mut(), null_mut()));
    step!("napi_add_finalizer", napi_add_finalizer(env, null_mut(), null_mut(), None, null_mut(), null_mut()));
    step!("napi_async_destroy", napi_async_destroy(env, null_mut()));
    step!("napi_async_init", napi_async_init(env, null_mut(), null_mut(), &mut v));
    step!("napi_close_callback_scope", napi_close_callback_scope(env, null_mut()));
    step!("napi_create_bigint_words", napi_create_bigint_words(env, 0, 0, null(), &mut v));
    step!("napi_create_external_arraybuffer", napi_create_external_arraybuffer(env, null_mut(), 0, None, null_mut(), &mut v));
    step!("napi_create_external_buffer", napi_create_external_buffer(env, 0, null_mut(), None, null_mut(), &mut v));
    step!("napi_detach_arraybuffer", napi_detach_arraybuffer(env, null_mut()));
    step!("napi_fatal_exception", napi_fatal_exception(env, null_mut()));
    step!(
        "napi_get_all_property_names",
        napi_get_all_property_names(
            env,
            null_mut(),
            napi_key_collection_mode::napi_key_own_only,
            0,
            napi_key_conversion::napi_key_keep_numbers,
            &mut v,
        )
    );
    step!("napi_get_uv_event_loop", napi_get_uv_event_loop(env, &mut p));
    step!("napi_get_value_bigint_words", napi_get_value_bigint_words(env, null_mut(), null_mut(), null_mut(), null_mut()));
    step!("napi_is_detached_arraybuffer", napi_is_detached_arraybuffer(env, null_mut(), &mut b));
    step!("napi_make_callback", napi_make_callback(env, null_mut(), null_mut(), null_mut(), 0, null(), &mut v));
    step!("napi_open_callback_scope", {
        let mut scope: napi_callback_scope = null_mut();
        napi_open_callback_scope(env, null_mut(), null_mut(), &mut scope)
    });
    step!("napi_run_script", napi_run_script(env, null_mut(), &mut v));
    step!("node_api_create_buffer_from_arraybuffer", node_api_create_buffer_from_arraybuffer(env, null_mut(), 0, 0, &mut v));
    step!("node_api_create_external_string_latin1", node_api_create_external_string_latin1(env, null(), 0, null_mut(), &mut v));
    step!("node_api_create_external_string_utf16", node_api_create_external_string_utf16(env, null(), 0, null_mut(), &mut v));
    step!("node_api_create_property_key_latin1", node_api_create_property_key_latin1(env, null(), 0, &mut v));
    step!("node_api_create_property_key_utf16", node_api_create_property_key_utf16(env, null(), 0, &mut v));
    step!("node_api_create_property_key_utf8", node_api_create_property_key_utf8(env, null(), 0, &mut v));
    step!("node_api_create_syntax_error", node_api_create_syntax_error(env, null_mut(), null_mut(), &mut v));
    step!("node_api_get_module_file_name", {
        let mut name: *const c_char = null();
        node_api_get_module_file_name(env, &mut name)
    });
    step!("node_api_symbol_for", node_api_symbol_for(env, null(), 0, &mut v));
    step!("node_api_throw_syntax_error", node_api_throw_syntax_error(env, null(), null()));

    // `napi_remove_async_cleanup_hook` has no `napi_env` first argument, so it cannot record
    // extended error info; it still reports the deferred status code.
    called.push("napi_remove_async_cleanup_hook");
    assert_eq!(napi_remove_async_cleanup_hook(null_mut()), napi_generic_failure);

    let mut called_sorted = called.clone();
    called_sorted.sort_unstable();
    let mut deferred_sorted = DEFERRED.to_vec();
    deferred_sorted.sort_unstable();
    assert_eq!(called_sorted, deferred_sorted, "DEFERRED walk coverage mismatch");
}

// ---------------------------------------------------------------------------
// Env cleanup hooks (napi-rs registers one per module; registration must succeed).
// ---------------------------------------------------------------------------

// Hooks run on the same thread that frees the env, so the recorder is thread-local: the two
// tests below run on different test threads and must not share it.
thread_local! {
    static CLEANUP_ORDER: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

unsafe extern "C" fn record_cleanup_hook(arg: *mut c_void) {
    CLEANUP_ORDER.with(|order| order.borrow_mut().push(arg as usize));
}

#[test]
fn env_cleanup_hooks_run_lifo_on_free_env() {
    let runtime = Runtime::new().expect("QuickJS runtime");
    let context = Context::full(&runtime).expect("QuickJS context");
    let env = Box::into_raw(Box::new(NapiEnv::new(runtime, context))) as napi_env;

    assert_eq!(
        napi_add_env_cleanup_hook(env, Some(record_cleanup_hook), 1 as *mut c_void),
        napi_ok
    );
    assert_eq!(
        napi_add_env_cleanup_hook(env, Some(record_cleanup_hook), 2 as *mut c_void),
        napi_ok
    );
    // A duplicate (hook, arg) pair is rejected, matching Node's uniqueness assertion.
    assert_eq!(
        napi_add_env_cleanup_hook(env, Some(record_cleanup_hook), 2 as *mut c_void),
        napi_invalid_arg
    );
    // Removing an unregistered pair still reports success.
    assert_eq!(
        napi_remove_env_cleanup_hook(env, Some(record_cleanup_hook), 9 as *mut c_void),
        napi_ok
    );
    // Remove the first hook; only arg=2 remains and must run at teardown.
    assert_eq!(
        napi_remove_env_cleanup_hook(env, Some(record_cleanup_hook), 1 as *mut c_void),
        napi_ok
    );

    // SAFETY: env came from Box::into_raw above and is the unique live pointer; nothing rooted
    // handles on it, so the runtime drops cleanly.
    unsafe { free_env(env) };
    CLEANUP_ORDER.with(|order| assert_eq!(*order.borrow(), vec![2]));
}

#[test]
fn env_cleanup_hooks_run_lifo_order() {
    let runtime = Runtime::new().expect("QuickJS runtime");
    let context = Context::full(&runtime).expect("QuickJS context");
    let env = Box::into_raw(Box::new(NapiEnv::new(runtime, context))) as napi_env;

    for arg in [1usize, 2, 3] {
        assert_eq!(
            napi_add_env_cleanup_hook(env, Some(record_cleanup_hook), arg as *mut c_void),
            napi_ok
        );
    }
    // SAFETY: env came from Box::into_raw above and is the unique live pointer; nothing rooted
    // handles on it, so the runtime drops cleanly.
    unsafe { free_env(env) };
    CLEANUP_ORDER.with(|order| assert_eq!(*order.borrow(), vec![3, 2, 1], "hooks must run LIFO"));
}

// ---------------------------------------------------------------------------
// Instance-data finalizer scope (napi_set_instance_data).
// ---------------------------------------------------------------------------

// The finalizer runs on the thread that frees the env, so the recorders are thread-local.
thread_local! {
    static FINALIZER_RAN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FINALIZER_SCOPE_OPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FINALIZER_HANDLE_OK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The instance-data finalizer creates a temporary handle: `free_env` must run it under an implicit
/// handle scope, so the handle is released when it returns instead of leaking for the process.
unsafe extern "C" fn instance_finalize(env: napi_env, _data: *mut c_void, _hint: *mut c_void) {
    FINALIZER_RAN.with(|ran| ran.set(true));
    let mut temp: napi_value = null_mut();
    let status = napi_create_string_utf8(env, b"fin\0".as_ptr() as *const c_char, 3, &mut temp);
    FINALIZER_HANDLE_OK.with(|ok| ok.set(status == napi_ok && !temp.is_null()));
    // SAFETY: env is the live env free_env is tearing down; env_from_raw validates non-null.
    let env_ref = unsafe { exthost_napi::state::env_from_raw(env) }.expect("env_from_raw");
    // SAFETY: env_ref is the live env pointer just validated; current_scope is readable.
    FINALIZER_SCOPE_OPEN.with(|open| open.set(unsafe { (*env_ref).current_scope.is_some() }));
}

#[test]
fn instance_data_finalizer_runs_under_a_handle_scope() {
    let runtime = Runtime::new().expect("QuickJS runtime");
    let context = Context::full(&runtime).expect("QuickJS context");
    let env = Box::into_raw(Box::new(NapiEnv::new(runtime, context))) as napi_env;

    assert_eq!(
        napi_set_instance_data(env, null_mut(), Some(instance_finalize), null_mut()),
        napi_ok
    );

    // SAFETY: env came from Box::into_raw above and is the unique live pointer. The finalizer's
    // temporary handle is scoped and released, so the runtime drops cleanly.
    unsafe { free_env(env) };

    assert!(FINALIZER_RAN.with(|ran| ran.get()), "the instance-data finalizer ran");
    assert!(
        FINALIZER_HANDLE_OK.with(|ok| ok.get()),
        "the finalizer created a temporary string handle"
    );
    assert!(
        FINALIZER_SCOPE_OPEN.with(|open| open.get()),
        "the finalizer ran under an implicit handle scope (its handle is released, not leaked)"
    );
}

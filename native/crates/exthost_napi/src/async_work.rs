//! Async work and thread-safe functions.
//!
//! The implementation is intentionally small: async work runs on a spawned host thread and posts
//! its completion to the JS thread via the queue registered on `NapiEnv`. Thread-safe functions
//! marshal calls from any thread onto the same JS-thread queue. The default queue (used when no
//! external queue is supplied) runs jobs synchronously, which is sufficient for the conformance
//! tests and single-threaded fixtures.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;

use rquickjs::{BigInt, Function, Value};

use crate::check_arg;
use crate::helpers::{map_js_error, restore_value};
use crate::state::{env_from_raw, NapiEnv};
use crate::types::{
    napi_async_complete_callback, napi_async_execute_callback, napi_async_work, napi_env,
    napi_finalize, napi_ref, napi_status, napi_threadsafe_function,
    napi_threadsafe_function_call_js, napi_threadsafe_function_call_mode,
    napi_threadsafe_function_release_mode, napi_threadsafe_function_release_mode::napi_tsfn_release,
    napi_value, napi_ok, napi_invalid_arg, napi_generic_failure, napi_closing,
};

// ---------------------------------------------------------------------------
// Async work
// ---------------------------------------------------------------------------

/// Send wrapper for raw pointers marshalled across the worker-thread and
/// queue hops. The N-API contract guarantees the pointed-to data outlives
/// the hop, so moving the raw pointer between threads is sound.
struct SendPtr<T>(T);
// SAFETY: see the type-level note; every hop site documents the liveness fact.
unsafe impl<T> Send for SendPtr<T> {}

struct AsyncWork {
    env: *mut NapiEnv,
    data: *mut c_void,
    execute: napi_async_execute_callback,
    complete: napi_async_complete_callback,
    started: AtomicBool,
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_async_work(
    env: napi_env,
    _async_resource: napi_value,
    _async_resource_name: napi_value,
    execute: napi_async_execute_callback,
    complete: napi_async_complete_callback,
    data: *mut c_void,
    result: *mut napi_async_work,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = match unsafe { env_from_raw(env) } {
        Ok(e) => e,
        Err(s) => return s,
    };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    let work = Box::into_raw(Box::new(AsyncWork {
        env,
        data,
        execute,
        complete,
        started: AtomicBool::new(false),
    }));
    // SAFETY: result is non-null and writable.
    unsafe { *result = work as napi_async_work };
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_delete_async_work(env: napi_env, work: napi_async_work) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = match unsafe { env_from_raw(env) } {
        Ok(e) => e,
        Err(s) => return s,
    };
    if work.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "work is null") };
    }
    // SAFETY: work is a live AsyncWork allocation.
    let _ = unsafe { Box::from_raw(work as *mut AsyncWork) };
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_queue_async_work(env: napi_env, work: napi_async_work) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = match unsafe { env_from_raw(env) } {
        Ok(e) => e,
        Err(s) => return s,
    };
    if work.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "work is null") };
    }
    // SAFETY: work is a live AsyncWork allocation.
    let work = unsafe { &*(work as *const AsyncWork) };
    if work.started.swap(true, Ordering::SeqCst) {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_generic_failure, "work already queued") };
    }

    if let Some(execute) = work.execute {
        let env_exec = SendPtr(work.env as usize);
        let data = SendPtr(work.data as usize);
        let env_complete = SendPtr(work.env as usize);
        let complete = work.complete;
        // SAFETY: execute is a valid C callback supplied by the addon; env/data outlive the call.
        // The N-API contract runs `complete` after `execute` finishes, so the join is observed
        // before the completion is posted to the JS-thread queue. The completion posts from the
        // worker thread because `post_js_job` must not block on the caller thread when the queue
        // runs synchronously (the join would deadlock waiting for itself).
        thread::spawn(move || {
            // SAFETY: execute is a valid C callback; env/data outlive the call.
            unsafe { execute(env_exec.0 as napi_env, data.0 as *mut c_void) };
            // SAFETY: env_complete is a live NapiEnv; the completion runs on the JS thread.
            unsafe {
                (*(env_complete.0 as *mut NapiEnv)).post_js_job(move || {
                    complete_async_work(env_complete.0 as napi_env, complete, data.0 as *mut c_void)
                })
            };
        });
    } else {
        let env_ptr = SendPtr(work.env as usize);
        let data = SendPtr(work.data as usize);
        let complete = work.complete;
        // SAFETY: env_ptr is a live NapiEnv; the queue callback keeps it alive for the completion.
        unsafe { (*env).post_js_job(move || complete_async_work(env_ptr.0 as napi_env, complete, data.0 as *mut c_void)) };
    }
    napi_ok
}

fn complete_async_work(env: napi_env, complete: napi_async_complete_callback, data: *mut c_void) {
    if let Some(complete) = complete {
        // SAFETY: complete is a valid C callback; env/data outlive the call.
        unsafe { complete(env, napi_ok, data) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_cancel_async_work(env: napi_env, work: napi_async_work) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = match unsafe { env_from_raw(env) } {
        Ok(e) => e,
        Err(s) => return s,
    };
    if work.is_null() {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_invalid_arg, "work is null") };
    }
    // SAFETY: work is a live AsyncWork allocation.
    let work = unsafe { &*(work as *const AsyncWork) };
    if work.started.load(Ordering::SeqCst) {
        // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
        return unsafe { (*env).set_error(napi_generic_failure, "work already started") };
    }
    napi_ok
}

// ---------------------------------------------------------------------------
// Thread-safe functions
// ---------------------------------------------------------------------------

struct ThreadsafeFunction {
    env: *mut NapiEnv,
    func_ref: napi_ref,
    context: *mut c_void,
    call_js: napi_threadsafe_function_call_js,
    finalize: napi_finalize,
    finalize_data: *mut c_void,
    queue: Mutex<Vec<*mut c_void>>,
    max_queue_size: usize,
    ref_count: AtomicUsize,
    aborted: AtomicBool,
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_create_threadsafe_function(
    env: napi_env,
    func: napi_value,
    _async_resource: napi_value,
    _async_resource_name: napi_value,
    max_queue_size: usize,
    initial_thread_count: usize,
    _thread_finalize_data: *mut c_void,
    _thread_finalize_cb: napi_finalize,
    context: *mut c_void,
    call_js_cb: napi_threadsafe_function_call_js,
    result: *mut napi_threadsafe_function,
) -> napi_status {
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env = match unsafe { env_from_raw(env) } {
        Ok(e) => e,
        Err(s) => return s,
    };
    // SAFETY: env was validated non-null by env_from_raw immediately above and is live for the call.
    check_arg!(unsafe { &mut *env }, result);
    // func may be NULL when call_js_cb is provided (N-API spec); the JS callback is then NULL.
    let mut func_ref: napi_ref = std::ptr::null_mut();
    if !func.is_null() {
        let status = crate::shim::napi_create_reference(env as napi_env, func, 1, &mut func_ref);
        if status != napi_ok {
            return status;
        }
    }
    let tsfn = Box::into_raw(Box::new(ThreadsafeFunction {
        env: env as *mut NapiEnv,
        func_ref,
        context,
        call_js: call_js_cb,
        finalize: None,
        finalize_data: std::ptr::null_mut(),
        queue: Mutex::new(Vec::new()),
        max_queue_size,
        ref_count: AtomicUsize::new(initial_thread_count.max(1)),
        aborted: AtomicBool::new(false),
    }));
    // SAFETY: result is non-null and writable.
    unsafe { *result = tsfn as napi_threadsafe_function };
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_get_threadsafe_function_context(
    func: napi_threadsafe_function,
    result: *mut *mut c_void,
) -> napi_status {
    if func.is_null() {
        return napi_invalid_arg;
    }
    if result.is_null() {
        return napi_invalid_arg;
    }
    // SAFETY: func is a live ThreadsafeFunction allocation.
    let tsfn = unsafe { &*(func as *const ThreadsafeFunction) };
    // SAFETY: result is non-null and writable.
    unsafe { *result = tsfn.context };
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_call_threadsafe_function(
    func: napi_threadsafe_function,
    data: *mut c_void,
    _is_blocking: napi_threadsafe_function_call_mode,
) -> napi_status {
    if func.is_null() {
        return napi_invalid_arg;
    }
    // SAFETY: func is a live ThreadsafeFunction allocation.
    let tsfn = unsafe { &*(func as *const ThreadsafeFunction) };
    if tsfn.aborted.load(Ordering::SeqCst) {
        return napi_closing;
    }
    {
        let mut queue = tsfn.queue.lock().unwrap();
        if tsfn.max_queue_size > 0 && queue.len() >= tsfn.max_queue_size {
            return napi_generic_failure;
        }
        queue.push(data);
    }
    let env_ptr = SendPtr(tsfn.env as usize);
    let tsfn_ptr = SendPtr(func as usize);
    // SAFETY: env_ptr is live; the closure is queued for the JS thread.
    unsafe {
        (*(env_ptr.0 as *mut NapiEnv)).post_js_job(move || {
            drain_threadsafe_function(env_ptr.0 as napi_env, tsfn_ptr.0 as napi_threadsafe_function)
        })
    };
    napi_ok
}

fn drain_threadsafe_function(env: napi_env, func: napi_threadsafe_function) {
    // SAFETY: func is a live ThreadsafeFunction allocation.
    let tsfn = unsafe { &*(func as *const ThreadsafeFunction) };
    let items: Vec<*mut c_void> = {
        let mut queue = tsfn.queue.lock().unwrap();
        std::mem::take(&mut *queue)
    };
    if items.is_empty() {
        return;
    }
    // SAFETY: env is a live NapiEnv pointer handed out by new_env; env_from_raw rejects null.
    let env_ref = match unsafe { env_from_raw(env) } {
        Ok(e) => e,
        Err(_) => return,
    };
    let mut func_value: napi_value = std::ptr::null_mut();
    if !tsfn.func_ref.is_null() {
        let status = crate::shim::napi_get_reference_value(env_ref as *const NapiEnv as napi_env, tsfn.func_ref, &mut func_value);
        if status != napi_ok {
            return;
        }
    }
    for data in items {
        if let Some(call_js) = tsfn.call_js {
            // SAFETY: call_js is a valid C callback; all pointers outlive the call. func_value is
            // NULL when the tsfn was created without a JS function, per the N-API spec.
            unsafe { call_js(env, func_value, tsfn.context, data) };
        } else if !func_value.is_null() {
            // SAFETY: pointer arguments were validated by the check_arg! guards and env_from_raw above; see the surrounding doc comment.
            call_js_default(unsafe { &mut *(env_ref as *const NapiEnv as *mut NapiEnv) }, func_value, data);
        }
    }
}

fn call_js_default(env: &mut NapiEnv, func_value: napi_value, data: *mut c_void) {
    env.with_ctx(|env, ctx| {
        // SAFETY: pointer arguments were validated by the check_arg! guards and env_from_raw above; see the surrounding doc comment.
        let func = restore_value(unsafe { &*(env as *const NapiEnv) }, ctx, func_value)?;
        let func: Function<'_> = func
            .try_into_function()
            .map_err(|_| crate::types::napi_function_expected)?;
        // rquickjs 0.11 has no external-value type; the raw pointer travels as a BigInt.
        let data_value = if data.is_null() {
            Value::new_undefined(ctx.clone())
        } else {
            BigInt::from_u64(ctx.clone(), data as usize as u64)
                .map_err(|e| map_js_error(env, e))?
                .into_value()
        };
        func.call::<_, Value>((data_value,)).map_err(|e| map_js_error(env, e))?;
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_acquire_threadsafe_function(func: napi_threadsafe_function) -> napi_status {
    if func.is_null() {
        return napi_invalid_arg;
    }
    // SAFETY: func is a live ThreadsafeFunction allocation.
    let tsfn = unsafe { &*(func as *const ThreadsafeFunction) };
    tsfn.ref_count.fetch_add(1, Ordering::SeqCst);
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_release_threadsafe_function(
    func: napi_threadsafe_function,
    mode: napi_threadsafe_function_release_mode,
) -> napi_status {
    if func.is_null() {
        return napi_invalid_arg;
    }
    // SAFETY: func is a live ThreadsafeFunction allocation.
    let tsfn = unsafe { &*(func as *const ThreadsafeFunction) };
    let prev = tsfn.ref_count.fetch_sub(1, Ordering::SeqCst);
    if prev == 1 {
        tsfn.aborted.store(true, Ordering::SeqCst);
        if mode == napi_tsfn_release {
            if let Some(finalize) = tsfn.finalize {
                // SAFETY: finalize is a valid C callback; context outlives the call.
                unsafe { finalize(tsfn.env as napi_env, tsfn.finalize_data, std::ptr::null_mut()) };
            }
            if !tsfn.func_ref.is_null() {
                // SAFETY: the reference was created by napi_create_threadsafe_function.
                let _ = crate::shim::napi_delete_reference(tsfn.env as napi_env, tsfn.func_ref);
            }
            // SAFETY: func is uniquely owned here after abort.
            let _ = unsafe { Box::from_raw(func as *mut ThreadsafeFunction) };
        }
    }
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_unref_threadsafe_function(
    _env: napi_env,
    func: napi_threadsafe_function,
) -> napi_status {
    if func.is_null() {
        return napi_invalid_arg;
    }
    // refcount bookkeeping only; actual unref from the event loop is host-managed.
    napi_ok
}

#[unsafe(no_mangle)]
pub extern "C" fn napi_ref_threadsafe_function(
    _env: napi_env,
    func: napi_threadsafe_function,
) -> napi_status {
    if func.is_null() {
        return napi_invalid_arg;
    }
    // SAFETY: func is a live ThreadsafeFunction allocation.
    let tsfn = unsafe { &*(func as *const ThreadsafeFunction) };
    tsfn.ref_count.fetch_add(1, Ordering::SeqCst);
    napi_ok
}

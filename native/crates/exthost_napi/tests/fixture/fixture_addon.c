/*
 * Fixture N-API addon: exercises async work and a thread-safe function through the shim.
 *
 * The addon registers three exports:
 *   - `runAsyncWork()`: creates + queues async work whose execute runs on a worker thread and
 *     whose complete must run on the JS thread (observed via thread-id comparison by the test).
 *   - `runTsfn()`: creates a thread-safe function with a NULL JS callback and a C call_js
 *     callback, spawns its own worker thread that calls it, and blocks until the call is queued;
 *     the test then drains and asserts the call_js callback ran on the JS thread.
 *   - `answer()`: returns 42, proving in-subset value calls round-trip.
 *
 * All `napi_*` symbols are undefined here and resolve from the host executable's global scope at
 * dlopen time (design §7.3). Compile as a Mach-O bundle on macOS (`-bundle -undefined dynamic_lookup`).
 */

#include <stdint.h>
#include <stdlib.h>
#include <pthread.h>
#include "node_api.h"

/* ---------------------------------------------------------------------------
 * Async work: execute on a worker thread, complete on the JS thread.
 * ------------------------------------------------------------------------ */

typedef struct {
    uint64_t execute_tid;
    uint64_t complete_tid;
    napi_status complete_status;
    int completed;
} AsyncWorkState;

static uint64_t current_tid(void) {
    uint64_t tid = 0;
    pthread_threadid_np(NULL, &tid);
    return tid;
}

static void async_execute(napi_env env, void *data) {
    AsyncWorkState *state = (AsyncWorkState *)data;
    (void)env;
    state->execute_tid = current_tid();
}

static void async_complete(napi_env env, napi_status status, void *data) {
    AsyncWorkState *state = (AsyncWorkState *)data;
    (void)env;
    state->complete_tid = current_tid();
    state->complete_status = status;
    state->completed = 1;
}

static AsyncWorkState g_work_state;
static napi_async_work g_work;

static napi_value run_async_work(napi_env env, napi_callback_info info) {
    (void)info;
    g_work_state.execute_tid = 0;
    g_work_state.complete_tid = 0;
    g_work_state.complete_status = -1;
    g_work_state.completed = 0;
    napi_status status =
        napi_create_async_work(env, NULL, NULL, async_execute, async_complete, &g_work_state, &g_work);
    if (status != napi_ok) {
        return NULL;
    }
    status = napi_queue_async_work(env, g_work);
    if (status != napi_ok) {
        return NULL;
    }
    napi_value out;
    napi_create_int32(env, 0, &out);
    return out;
}

/* ---------------------------------------------------------------------------
 * Thread-safe function: call from any thread, callback on the JS thread.
 * ------------------------------------------------------------------------ */

typedef struct {
    uint64_t js_tid;        /* thread id where createTsfn ran (the JS thread) */
    uint64_t call_tid;      /* thread id where call_js ran */
    void *observed_context;
    void *observed_data;
    napi_status call_status;
    volatile int queued;    /* set by the worker once the call is queued */
    volatile int called;    /* set by call_js once drained on the JS thread */
} TsfnState;

static TsfnState g_tsfn_state;
static napi_threadsafe_function g_tsfn;

static void tsfn_call_js(napi_env env, napi_value js_callback, void *context, void *data) {
    (void)env;
    (void)js_callback;
    g_tsfn_state.call_tid = current_tid();
    g_tsfn_state.observed_context = context;
    g_tsfn_state.observed_data = data;
    g_tsfn_state.called = 1;
}

static void *tsfn_worker(void *unused) {
    (void)unused;
    g_tsfn_state.call_status =
        napi_call_threadsafe_function(g_tsfn, (void *)0xBEEF, napi_tsfn_nonblocking);
    g_tsfn_state.queued = 1;
    napi_release_threadsafe_function(g_tsfn, napi_tsfn_release);
    return NULL;
}

static napi_value run_tsfn(napi_env env, napi_callback_info info) {
    (void)info;
    g_tsfn_state.js_tid = current_tid();
    g_tsfn_state.call_tid = 0;
    g_tsfn_state.observed_context = NULL;
    g_tsfn_state.observed_data = NULL;
    g_tsfn_state.call_status = -1;
    g_tsfn_state.queued = 0;
    g_tsfn_state.called = 0;
    napi_status status = napi_create_threadsafe_function(
        env, NULL, NULL, NULL, 0, 1, NULL, NULL, (void *)0xC0FFEE, tsfn_call_js, &g_tsfn);
    if (status != napi_ok) {
        return NULL;
    }
    /* The C side spawns its own worker thread: the tsfn handle never leaves the addon, which is
     * exactly how a real napi-rs addon drives a tsfn from a Rust std::thread. */
    pthread_t worker;
    if (pthread_create(&worker, NULL, tsfn_worker, NULL) != 0) {
        return NULL;
    }
    pthread_detach(worker);
    /* Spin until the worker has queued the call so the JS test can then drain deterministically. */
    while (!g_tsfn_state.queued) {
        /* yield */
    }
    napi_value out;
    napi_create_int32(env, 0, &out);
    return out;
}

/* ---------------------------------------------------------------------------
 * Simple value call proving in-subset symbols round-trip.
 * ------------------------------------------------------------------------ */

static napi_value answer(napi_env env, napi_callback_info info) {
    (void)info;
    napi_value out;
    napi_create_int32(env, 42, &out);
    return out;
}

/* ---------------------------------------------------------------------------
 * Module registration.
 * ------------------------------------------------------------------------ */

static napi_value register_fn(napi_env env, napi_value exports, const char *name,
                              napi_value (*cb)(napi_env, napi_callback_info)) {
    napi_value fn;
    if (napi_create_function(env, name, 0, cb, NULL, &fn) != napi_ok) {
        return NULL;
    }
    napi_set_named_property(env, exports, name, fn);
    return exports;
}

napi_value napi_register_module_v1(napi_env env, napi_value exports) {
    register_fn(env, exports, "runAsyncWork", run_async_work);
    register_fn(env, exports, "runTsfn", run_tsfn);
    register_fn(env, exports, "answer", answer);
    return exports;
}

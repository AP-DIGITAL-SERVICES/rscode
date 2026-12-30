/*
 * Minimal N-API C header for the fixture addon.
 *
 * Hand-reduced to the symbols the fixture calls, with signatures matching
 * `exthost_napi/src/types.rs` (the Rust repr is the source of truth). The fixture addon links
 * with undefined `napi_*` symbols that resolve from the host executable's global scope at
 * dlopen time (design §7.3).
 */

#ifndef FIXTURE_NODE_API_H
#define FIXTURE_NODE_API_H

#include <stddef.h>

typedef void *napi_env;
typedef void *napi_value;
typedef void *napi_ref;
typedef void *napi_callback_info;
typedef void *napi_async_work;
typedef void *napi_threadsafe_function;

typedef int napi_status;
enum { napi_ok = 0 };

typedef enum {
    napi_tsfn_release = 0,
    napi_tsfn_abort = 1
} napi_threadsafe_function_release_mode;

typedef enum {
    napi_tsfn_nonblocking = 0,
    napi_tsfn_blocking = 1
} napi_threadsafe_function_call_mode;

typedef void (*napi_async_execute_callback)(napi_env env, void *data);
typedef void (*napi_async_complete_callback)(napi_env env, napi_status status, void *data);
typedef void (*napi_threadsafe_function_call_js)(napi_env env, napi_value js_callback,
                                                 void *context, void *data);

napi_status napi_create_async_work(napi_env env, napi_value async_resource,
                                   napi_value async_resource_name,
                                   napi_async_execute_callback execute,
                                   napi_async_complete_callback complete, void *data,
                                   napi_async_work *result);
napi_status napi_queue_async_work(napi_env env, napi_async_work work);
napi_status napi_delete_async_work(napi_env env, napi_async_work work);

napi_status napi_create_threadsafe_function(napi_env env, napi_value func, napi_value async_resource,
                                            napi_value async_resource_name, size_t max_queue_size,
                                            size_t initial_thread_count, void *thread_finalize_data,
                                            void *thread_finalize_cb, void *context,
                                            napi_threadsafe_function_call_js call_js_cb,
                                            napi_threadsafe_function *result);
napi_status napi_call_threadsafe_function(napi_threadsafe_function func, void *data,
                                          napi_threadsafe_function_call_mode is_blocking);
napi_status napi_release_threadsafe_function(napi_threadsafe_function func,
                                             napi_threadsafe_function_release_mode mode);
napi_status napi_acquire_threadsafe_function(napi_threadsafe_function func);

napi_status napi_create_int32(napi_env env, int32_t value, napi_value *result);
napi_status napi_set_named_property(napi_env env, napi_value object, const char *utf8_name,
                                    napi_value value);
napi_status napi_create_function(napi_env env, const char *utf8name, size_t length,
                                 napi_value (*cb)(napi_env, napi_callback_info), void *data,
                                 napi_value *result);

#endif /* FIXTURE_NODE_API_H */

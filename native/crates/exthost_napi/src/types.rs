//! C-ABI type aliases and status constants for the N-API shim.
//!
//! These mirror Node's `js_native_api_types.h` so that task 25's `dlopen` path finds the
//! expected symbol signatures without recompilation of existing `.node` prebuilds.
#![allow(non_camel_case_types, reason = "N-API type and constant names mirror node_api.h and must match the C ABI verbatim")]
#![allow(non_upper_case_globals, reason = "N-API status constants mirror node_api.h and must match the C ABI verbatim")]

use std::ffi::{c_char, c_int, c_uint, c_void};

/// Sentinel length meaning "use the NUL terminator".
pub const NAPI_AUTO_LENGTH: usize = usize::MAX;

// Opaque pointer types used by C callers. The Rust repr types are defined in `state.rs`.
/// Opaque pointer to the (engine, context) environment.
pub type napi_env = *mut c_void;
/// Opaque pointer to a rooted engine value handle.
pub type napi_value = *mut c_void;
/// Opaque pointer to a weak/strong reference.
pub type napi_ref = *mut c_void;
/// Opaque pointer to a handle scope.
pub type napi_handle_scope = *mut c_void;
/// Opaque pointer to an escapable handle scope.
pub type napi_escapable_handle_scope = *mut c_void;
/// Opaque pointer to callback info.
pub type napi_callback_info = *mut c_void;
/// Opaque pointer to a deferred promise.
pub type napi_deferred = *mut c_void;
/// Opaque pointer to an async context.
pub type napi_async_context = *mut c_void;
/// Opaque pointer to async work.
pub type napi_async_work = *mut c_void;
/// Opaque pointer to a callback scope.
pub type napi_callback_scope = *mut c_void;
/// Opaque pointer to a threadsafe function.
pub type napi_threadsafe_function = *mut c_void;
/// Opaque pointer to an async cleanup hook handle.
pub type napi_async_cleanup_hook_handle = *mut c_void;

/// N-API status codes, matching Node's `napi_status` numbering.
pub type napi_status = c_int;

pub const napi_ok: napi_status = 0;
pub const napi_invalid_arg: napi_status = 1;
pub const napi_object_expected: napi_status = 2;
pub const napi_string_expected: napi_status = 3;
pub const napi_name_expected: napi_status = 4;
pub const napi_function_expected: napi_status = 5;
pub const napi_number_expected: napi_status = 6;
pub const napi_boolean_expected: napi_status = 7;
pub const napi_array_expected: napi_status = 8;
pub const napi_generic_failure: napi_status = 9;
pub const napi_pending_exception: napi_status = 10;
pub const napi_cancelled: napi_status = 11;
pub const napi_escape_called_twice: napi_status = 12;
pub const napi_handle_scope_mismatch: napi_status = 13;
pub const napi_callback_scope_mismatch: napi_status = 14;
pub const napi_queue_full: napi_status = 15;
pub const napi_closing: napi_status = 16;
pub const napi_bigint_expected: napi_status = 17;
pub const napi_date_expected: napi_status = 18;
pub const napi_arraybuffer_expected: napi_status = 19;
pub const napi_detachable_arraybuffer_expected: napi_status = 20;
pub const napi_would_deadlock: napi_status = 21;
pub const napi_no_external_buffers_allowed: napi_status = 22;
pub const napi_cannot_run_js: napi_status = 23;

/// Value types used by `napi_typeof`, matching Node's `napi_valuetype`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum napi_valuetype {
    napi_undefined,
    napi_null,
    napi_boolean,
    napi_number,
    napi_string,
    napi_symbol,
    napi_object,
    napi_function,
    napi_external,
    napi_bigint,
}

/// TypedArray kinds, matching Node's `napi_typedarray_type`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum napi_typedarray_type {
    napi_int8_array,
    napi_uint8_array,
    napi_uint8_clamped_array,
    napi_int16_array,
    napi_uint16_array,
    napi_int32_array,
    napi_uint32_array,
    napi_float32_array,
    napi_float64_array,
    napi_bigint64_array,
    napi_biguint64_array,
    napi_float16_array,
}

/// Property descriptor attributes, matching Node's `napi_property_attributes`.
pub type napi_property_attributes = c_uint;
pub const napi_default: napi_property_attributes = 0;
pub const napi_writable: napi_property_attributes = 1 << 0;
pub const napi_enumerable: napi_property_attributes = 1 << 1;
pub const napi_configurable: napi_property_attributes = 1 << 2;
pub const napi_static: napi_property_attributes = 1 << 10;
pub const napi_default_method: napi_property_attributes = napi_writable | napi_configurable;
pub const napi_default_jsproperty: napi_property_attributes =
    napi_writable | napi_enumerable | napi_configurable;

/// Key collection modes for `napi_get_all_property_names`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum napi_key_collection_mode {
    napi_key_include_prototypes,
    napi_key_own_only,
}

/// Key filters for `napi_get_all_property_names`.
pub type napi_key_filter = c_uint;
pub const napi_key_all_properties: napi_key_filter = 0;
pub const napi_key_writable: napi_key_filter = 1 << 0;
pub const napi_key_enumerable: napi_key_filter = 1 << 1;
pub const napi_key_configurable: napi_key_filter = 1 << 2;
pub const napi_key_skip_strings: napi_key_filter = 1 << 3;
pub const napi_key_skip_symbols: napi_key_filter = 1 << 4;

/// Key conversion for `napi_get_all_property_names`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum napi_key_conversion {
    napi_key_keep_numbers,
    napi_key_numbers_to_strings,
}

/// A 128-bit type tag for wrapped objects.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct napi_type_tag {
    pub lower: u64,
    pub upper: u64,
}

/// N-API extended error info, matching Node's layout.
#[repr(C)]
pub struct napi_extended_error_info {
    pub error_message: *const c_char,
    pub engine_reserved: *mut c_void,
    pub engine_error_code: u32,
    pub error_code: napi_status,
}

/// Property descriptor used by `napi_define_properties` and `napi_define_class`.
#[repr(C)]
pub struct napi_property_descriptor {
    pub utf8name: *const c_char,
    pub name: napi_value,
    pub method: napi_callback,
    pub getter: napi_callback,
    pub setter: napi_callback,
    pub value: napi_value,
    pub attributes: napi_property_attributes,
    pub data: *mut c_void,
}

/// Node version structure returned by `napi_get_node_version`.
#[repr(C)]
pub struct napi_node_version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub release: *const c_char,
}

/// Threadsafe function release modes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum napi_threadsafe_function_release_mode {
    napi_tsfn_release,
    napi_tsfn_abort,
}

/// Threadsafe function call modes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum napi_threadsafe_function_call_mode {
    napi_tsfn_nonblocking,
    napi_tsfn_blocking,
}

/// Callback signature for `napi_create_function` and property methods.
pub type napi_callback = Option<
    unsafe extern "C" fn(env: napi_env, info: napi_callback_info) -> napi_value,
>;

/// Finalizer signature.
pub type napi_finalize = Option<unsafe extern "C" fn(env: napi_env, data: *mut c_void, hint: *mut c_void)>;

/// Cleanup hook signature.
pub type napi_cleanup_hook = Option<unsafe extern "C" fn(arg: *mut c_void)>;

/// Async execute callback.
pub type napi_async_execute_callback = Option<unsafe extern "C" fn(env: napi_env, data: *mut c_void)>;

/// Async complete callback.
pub type napi_async_complete_callback =
    Option<unsafe extern "C" fn(env: napi_env, status: napi_status, data: *mut c_void)>;

/// Threadsafe function JS callback.
pub type napi_threadsafe_function_call_js =
    Option<unsafe extern "C" fn(env: napi_env, js_callback: napi_value, context: *mut c_void, data: *mut c_void)>;

/// Async cleanup hook.
pub type napi_async_cleanup_hook =
    Option<unsafe extern "C" fn(handle: napi_async_cleanup_hook_handle, data: *mut c_void)>;

/// Addon registration function.
pub type napi_addon_register_func = Option<unsafe extern "C" fn(env: napi_env, exports: napi_value) -> napi_value>;

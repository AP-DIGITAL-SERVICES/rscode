//! Small helpers shared by the FFI shim functions.

use std::ffi::{c_char, c_void, CStr};
use std::slice;

use rquickjs::{
    function::{Rest, This},
    Array, Ctx, Error as JsError, FromJs, Function, Object,
    Result as JsResult, String as JsString, Type, Value,
};

use crate::state::NapiEnv;
use crate::types::{
    napi_callback, napi_callback_info, napi_env, napi_status, napi_value,
    napi_object_expected, napi_string_expected,
    napi_function_expected, napi_generic_failure, napi_number_expected, napi_boolean_expected,
    napi_array_expected, napi_name_expected, napi_valuetype,
};

/// Check that a required pointer argument is non-null, else set last error and return.
#[macro_export]
macro_rules! check_arg {
    ($env:expr, $ptr:expr) => {
        if $ptr.is_null() {
            return $env.set_error(napi_invalid_arg, "required argument pointer is null");
        }
    };
}

/// Decode a `napi_value` to a `Value` in the current context. The env and value must
/// belong to the same runtime/context (enforced by `NapiEnv::restore`'s own contract).
pub fn restore_value<'js>(
    env: &NapiEnv,
    ctx: &Ctx<'js>,
    value: napi_value,
) -> Result<Value<'js>, napi_status> {
    env.restore(ctx, value)
}

/// Decode a `napi_value` to a concrete JS type or fail with a descriptive status.
pub fn value_as_object<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Object<'js>, napi_status> {
    Object::from_js(ctx, value).map_err(|_| napi_object_expected)
}

pub fn value_as_string<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<JsString<'js>, napi_status> {
    JsString::from_js(ctx, value).map_err(|_| napi_string_expected)
}

pub fn value_as_function<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
) -> Result<Function<'js>, napi_status> {
    Function::from_js(ctx, value).map_err(|_| napi_function_expected)
}

pub fn value_as_number<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<f64, napi_status> {
    value
        .as_number()
        .or_else(|| {
            JsString::from_js(ctx, value.clone())
                .ok()
                .and_then(|s| s.to_string().ok())
                .and_then(|s| s.parse::<f64>().ok())
        })
        .ok_or(napi_number_expected)
}

pub fn value_as_boolean(value: Value<'_>) -> Result<bool, napi_status> {
    value.as_bool().ok_or(napi_boolean_expected)
}

pub fn value_as_array<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Array<'js>, napi_status> {
    let obj = Object::from_js(ctx, value).map_err(|_| napi_array_expected)?;
    obj.into_array().ok_or(napi_array_expected)
}

/// Decode a C string pointer into a Rust string slice. Null returns `napi_string_expected`.
pub unsafe fn c_str_to_str(ptr: *const c_char) -> Result<&'static str, napi_status> {
    if ptr.is_null() {
        return Err(napi_string_expected);
    }
    // SAFETY: caller guarantees a valid null-terminated C string.
    CStr::from_ptr(ptr)
        .to_str()
        .map_err(|_| napi_generic_failure)
}

/// Read a Rust `&str` from a UTF-8 pointer/length pair. `len == usize::MAX` means `strlen`.
pub unsafe fn utf8_input<'a>(ptr: *const c_char, len: usize) -> Result<&'a str, napi_status> {
    if ptr.is_null() {
        return Err(napi_string_expected);
    }
    let bytes = if len == usize::MAX {
        // SAFETY: caller guarantees a null-terminated string.
        unsafe { CStr::from_ptr(ptr).to_bytes() }
    } else {
        // SAFETY: caller guarantees `len` valid bytes at `ptr`.
        unsafe { slice::from_raw_parts(ptr as *const u8, len) }
    };
    std::str::from_utf8(bytes).map_err(|_| napi_generic_failure)
}

/// Read a UTF-16 slice from a pointer/length pair. `len == usize::MAX` is not supported for UTF-16.
pub unsafe fn utf16_input<'a>(ptr: *const u16, len: usize) -> Result<&'a [u16], napi_status> {
    if ptr.is_null() {
        return Err(napi_string_expected);
    }
    // SAFETY: caller guarantees `len` valid u16 units at `ptr`.
    Ok(unsafe { slice::from_raw_parts(ptr, len) })
}

/// Decode a `napi_value` used as a property name (string or symbol). Returns a JS `Value`.
pub fn value_as_name<'js>(
    env: &NapiEnv,
    ctx: &Ctx<'js>,
    value: napi_value,
) -> Result<Value<'js>, napi_status> {
    let v = restore_value(env, ctx, value)?;
    match v.type_of() {
        Type::String | Type::Symbol | Type::Int | Type::Float => Ok(v),
        _ => Err(napi_name_expected),
    }
}

/// Helper to map rquickjs errors into the env's last error slot and return a status.
pub fn map_js_error(env: &mut NapiEnv, err: JsError) -> napi_status {
    env.set_engine_error(err)
}

/// Build a JS string from a `&str` and wrap it into a `napi_value`.
pub fn create_string_utf8(
    env: &mut NapiEnv,
    ctx: &Ctx<'_>,
    s: &str,
) -> Result<napi_value, napi_status> {
    let js_string = JsString::from_str(ctx.clone(), s).map_err(|e| map_js_error(env, e))?;
    Ok(env.new_value(ctx, js_string.into_value()))
}

/// Build a JS error object.
pub fn create_error(
    env: &mut NapiEnv,
    ctx: &Ctx<'_>,
    constructor: &str,
    msg: &str,
) -> Result<napi_value, napi_status> {
    let code: Vec<u8> = format!("new {}({:?})", constructor, msg).into_bytes();
    let err: Value = ctx.eval(code).map_err(|e| map_js_error(env, e))?;
    Ok(env.new_value(ctx, err))
}

/// Type-of mapping from rquickjs `Type` to `napi_valuetype`.
pub fn napi_type_of(value: &Value<'_>) -> napi_valuetype {
    match value.type_of() {
        Type::Undefined | Type::Uninitialized => napi_valuetype::napi_undefined,
        Type::Null => napi_valuetype::napi_null,
        Type::Bool => napi_valuetype::napi_boolean,
        Type::Int | Type::Float => napi_valuetype::napi_number,
        Type::String => napi_valuetype::napi_string,
        Type::Symbol => napi_valuetype::napi_symbol,
        Type::BigInt => napi_valuetype::napi_bigint,
        Type::Function | Type::Constructor => napi_valuetype::napi_function,
        _ => {
            if value.is_function() {
                napi_valuetype::napi_function
            } else {
                napi_valuetype::napi_object
            }
        }
    }
}

/// Callback info passed to native callbacks registered with `napi_create_function`.
pub struct CallbackInfo {
    pub env: napi_env,
    pub this: napi_value,
    pub argv: Vec<napi_value>,
    pub data: *mut c_void,
}

/// N-API method callback wrapper. Bridges from rquickjs's closure ABI to the C ABI pointer the
/// addon supplied.
///
/// # Safety
/// `data` must outlive every call; we store it alongside the function so it has the same lifetime.
pub fn make_callback(
    env_ptr: napi_env,
    cb: napi_callback,
    data: *mut c_void,
) -> impl for<'a> Fn(Ctx<'a>, This<Value<'a>>, Rest<Value<'a>>) -> JsResult<Value<'a>> + 'static {
    move |ctx, this, args| {
        // SAFETY: env_ptr is a live NapiEnv pointer for the extension lifetime.
        let env = unsafe { &mut *(env_ptr as *mut NapiEnv) };
        let this_handle = env.new_value(&ctx, this.0);
        let argv: Vec<napi_value> = args
            .0
            .into_iter()
            .map(|arg| env.new_value(&ctx, arg))
            .collect();
        let info = Box::into_raw(Box::new(CallbackInfo {
            env: env_ptr,
            this: this_handle,
            argv,
            data,
        })) as napi_callback_info;
        // SAFETY: cb is a valid C function pointer supplied by the addon.
        let result = unsafe { cb.unwrap_unchecked()(env_ptr, info) };
        // SAFETY: info was allocated just above and is no longer exposed to C.
        let _ = unsafe { Box::from_raw(info as *mut CallbackInfo) };
        if result.is_null() {
            Ok(Value::new_undefined(ctx.clone()))
        } else {
            env.restore(&ctx, result).map_err(|_status| {
                match JsString::from_str(ctx.clone(), "native callback returned an invalid handle")
                {
                    Ok(m) => ctx.throw(m.into_value()),
                    Err(e) => e,
                }
            })
        }
    }
}

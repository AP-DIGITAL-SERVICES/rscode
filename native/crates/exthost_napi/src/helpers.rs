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

/// Write a string getter's `result` when a pointer was supplied. Node-API allows `result` to be NULL
/// for `napi_get_value_string_*` (the caller may want only the copy, or only validation), so an absent
/// pointer is not an error.
///
/// # Safety
/// `result`, when non-null, must be a writable `usize`.
pub unsafe fn write_len(result: *mut usize, value: usize) {
    if !result.is_null() {
        // SAFETY: caller guarantees `result`, when non-null, is a writable usize.
        unsafe { *result = value };
    }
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

/// Decode a `napi_value` as a number. Node-API's `napi_get_value_double` requires an actual number
/// (`napi_number_expected` for anything else) — it does not coerce a numeric string, so neither do we.
pub fn value_as_number(_ctx: &Ctx<'_>, value: Value<'_>) -> Result<f64, napi_status> {
    value.as_number().ok_or(napi_number_expected)
}

pub fn value_as_boolean(value: Value<'_>) -> Result<bool, napi_status> {
    value.as_bool().ok_or(napi_boolean_expected)
}

/// JavaScript `ToUint32`: a non-finite number becomes 0, and any other number is reduced modulo 2^32 to
/// its bottom 32 bits. Rust's `as u32` saturates instead (2^32 would become `u32::MAX`, not 0), so
/// `napi_get_value_uint32` cannot use a plain cast.
pub fn to_uint32(n: f64) -> u32 {
    if !n.is_finite() {
        return 0;
    }
    const TWO32: f64 = 4_294_967_296.0;
    let m = n.trunc() % TWO32;
    let m = if m < 0.0 { m + TWO32 } else { m };
    // `m` is now in [0, 2^32) and integral, so the cast is exact.
    m as u32
}

/// JavaScript `ToInt32`: [`to_uint32`] reinterpreted as a signed 32-bit value.
pub fn to_int32(n: f64) -> i32 {
    to_uint32(n) as i32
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

/// Read a raw byte slice from a Latin-1 pointer/length pair. `len == usize::MAX` is `strlen`. Latin-1
/// is not UTF-8, so the bytes are returned unvalidated and decoded one code point per byte by
/// [`create_string_latin1`].
pub unsafe fn latin1_input<'a>(ptr: *const c_char, len: usize) -> Result<&'a [u8], napi_status> {
    if ptr.is_null() {
        return Err(napi_string_expected);
    }
    if len == usize::MAX {
        // SAFETY: caller guarantees a null-terminated string.
        return Ok(unsafe { CStr::from_ptr(ptr).to_bytes() });
    }
    // SAFETY: caller guarantees `len` valid bytes at `ptr`.
    Ok(unsafe { slice::from_raw_parts(ptr as *const u8, len) })
}

/// Read a UTF-16 slice from a pointer/length pair. `len == usize::MAX` is `NAPI_AUTO_LENGTH`: the
/// input is null-terminated, so the slice runs to the first 0 code unit.
pub unsafe fn utf16_input<'a>(ptr: *const u16, len: usize) -> Result<&'a [u16], napi_status> {
    if ptr.is_null() {
        return Err(napi_string_expected);
    }
    if len == usize::MAX {
        // Scanning is the only correct read for AUTO_LENGTH: building the slice with
        // `from_raw_parts(ptr, usize::MAX)` would overflow its size hint and abort the host.
        let mut units = 0usize;
        // SAFETY: caller guarantees a null-terminated u16 buffer at `ptr`.
        while unsafe { *ptr.add(units) } != 0 {
            units += 1;
        }
        // SAFETY: caller guarantees `units` valid u16 units precede the terminator at `ptr`.
        return Ok(unsafe { slice::from_raw_parts(ptr, units) });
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

/// Build a JS string from Latin-1 (ISO-8859-1) bytes: each byte is one code point in `U+0000..=U+00FF`.
/// Treating the bytes as UTF-8 (as a delegation to [`create_string_utf8`] would) mis-decodes every byte
/// above 0x7F — `0xE9` is `é`, not an ill-formed UTF-8 lead byte.
pub fn create_string_latin1(
    env: &mut NapiEnv,
    ctx: &Ctx<'_>,
    bytes: &[u8],
) -> Result<napi_value, napi_status> {
    let decoded: std::string::String = bytes.iter().map(|&byte| byte as char).collect();
    create_string_utf8(env, ctx, &decoded)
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
        // Node-API gives every native callback an implicit handle scope: handles the callback creates
        // are released when it returns, unless the addon escapes them from its own escapable scope.
        // Without a current scope, `napi_close_handle_scope` from the addon would fail and every
        // callback-created handle would leak for the process lifetime.
        let scope = env.open_scope(false);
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
        let outcome = if result.is_null() {
            // rquickjs 0.11 has no `Ctx::has_exception`; probe the engine's pending exception directly,
            // as `napi_is_exception_pending` does.
            // SAFETY: ctx is a live engine context for the duration of the call.
            let pending = unsafe { rquickjs::qjs::JS_HasException(ctx.as_raw().as_ptr()) };
            if pending {
                // The callback set a pending exception and returned NULL: Node-API propagates that
                // exception, it does not resolve the call to `undefined` and lose the error.
                Err(JsError::Exception)
            } else {
                Ok(Value::new_undefined(ctx.clone()))
            }
        } else {
            env.restore(&ctx, result).map_err(|_status| {
                match JsString::from_str(ctx.clone(), "native callback returned an invalid handle")
                {
                    Ok(m) => ctx.throw(m.into_value()),
                    Err(e) => e,
                }
            })
        };
        // SAFETY: `scope` is the scope opened just above and is the current one (the callback's own
        // open/close pairs balanced before returning). Closing it frees the callback's handles.
        unsafe { env.close_scope(scope) };
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::{to_int32, to_uint32};

    #[test]
    fn to_uint32_wraps_like_java_script_not_saturates() {
        assert_eq!(to_uint32(1.9), 1, "truncates toward zero");
        assert_eq!(to_uint32(4_294_967_296.0), 0, "2^32 wraps to 0, does not saturate to u32::MAX");
        assert_eq!(to_uint32(4_294_967_297.0), 1);
        assert_eq!(to_uint32(-1.0), 4_294_967_295, "-1 is 0xFFFFFFFF");
        assert_eq!(to_uint32(f64::NAN), 0, "NaN is 0");
        assert_eq!(to_uint32(f64::INFINITY), 0, "Infinity is 0");
    }

    #[test]
    fn to_int32_reinterprets_the_bottom_32_bits() {
        assert_eq!(to_int32(2_147_483_648.0), i32::MIN, "2^31 becomes i32::MIN");
        assert_eq!(to_int32(-1.0), -1);
        assert_eq!(to_int32(f64::NAN), 0);
    }
}

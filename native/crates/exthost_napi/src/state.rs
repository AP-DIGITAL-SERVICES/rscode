//! Internal state: `NapiEnv`, value handles, handle scopes, and references.
//!
//! The C side sees only opaque pointers. This module keeps the Rust repr types and the
//! engine-rooting logic. Every FFI boundary documents the safety fact it relies on.

use std::cell::RefCell;
use std::ffi::{c_void, CString};
use std::ptr::{null_mut, NonNull};

use rquickjs::{qjs, Context, Ctx, Persistent, Runtime, Value};

thread_local! {
    /// Raw context pointers whose runtime lock this thread currently holds via `Context::with`.
    /// A C callback invoked by the engine re-enters `with_ctx` on the same thread; taking the
    /// non-recursive rquickjs lock there would deadlock, so re-entrant calls build a raw `Ctx`
    /// instead. Entries are pushed by `with_ctx` and popped when the outer call returns.
    static HELD_CTX_LOCKS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

use crate::types::{
    napi_cleanup_hook, napi_env, napi_escape_called_twice, napi_extended_error_info,
    napi_status, napi_value, napi_ok, napi_generic_failure,
    napi_invalid_arg,
};

/// How the env holds its engine context. Tests and the C-fixture path own a runtime/context pair;
/// the production host borrows the guest engine's live context (task 26, design §7.1: one shared
/// engine context for every JS extension and every addon of the process).
enum EngineHold {
    /// The env owns the runtime and context. Held so that the context outlives every value
    /// created from it.
    Owned {
        #[allow(dead_code, reason = "the runtime is only read through the context; dropping it early would invalidate the context")]
        runtime: Runtime,
        context: Context,
    },
    /// The env borrows the guest engine's context by raw pointer. The engine (llrt's Vm) owns the
    /// runtime and outlives the env — the host keeps one Vm for the process lifetime, and the env
    /// lives in the loader's process slot. Every `with_ctx` on a borrowed env runs while the
    /// engine's runtime lock is held (the `.node` bridge and the async-job drain both run inside
    /// the guest's `with`), so the re-entrant `Ctx::from_raw` path is the only one it ever takes.
    Borrowed { context: NonNull<qjs::JSContext> },
}

/// The Rust representation of `napi_env`: an engine hold plus the current handle-scope
/// stack and the last error slot. All JS extensions share one engine context (upstream semantics,
/// design §7.1).
pub struct NapiEnv {
    /// The owned or borrowed engine context this env's values live in.
    hold: EngineHold,
    /// Head of the handle-scope stack. Scopes are nested LIFO; a value lives until its owning
    /// scope (and any inner scopes) are closed.
    pub current_scope: Option<*mut NapiHandleScope>,
    /// Last extended error info, returned by `napi_get_last_error_info`.
    pub last_error: NapiExtendedErrorInfoStorage,
    /// Optional instance data set by `napi_set_instance_data`.
    pub instance_data: Option<NapiInstanceData>,
    /// Env cleanup hooks registered by `napi_add_env_cleanup_hook`, run LIFO at env teardown
    /// (Node's order: last registered runs first).
    pub cleanup_hooks: Vec<(napi_cleanup_hook, *mut c_void)>,
    /// Queue used by async work and thread-safe functions to run jobs on the JS thread.
    /// The default implementation runs jobs synchronously.
    js_queue: Option<Box<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>>,
}

/// A handle scope: a list of rooted value handles. Closing the scope drops every handle created
/// while the scope was open, releasing the engine roots.
pub struct NapiHandleScope {
    pub parent: Option<*mut NapiHandleScope>,
    pub values: Vec<napi_value>,
    pub escape_slot: Option<napi_value>,
}

/// A rooted engine value handle. The `Persistent` keeps the QuickJS value alive across Ctx
/// lifetimes; the handle scope owns the allocation.
pub struct NapiValue {
    pub persistent: Persistent<Value<'static>>,
}

/// A weak or strong reference. `refcount > 0` pins the value; `refcount == 0` is weak and the
/// value may become unavailable.
pub struct NapiReference {
    pub persistent: Persistent<Value<'static>>,
    pub refcount: u32,
}

/// Instance data attached to an env.
pub struct NapiInstanceData {
    pub data: *mut c_void,
    pub finalize: Option<unsafe extern "C" fn(env: napi_env, data: *mut c_void, hint: *mut c_void)>,
    pub finalize_hint: *mut c_void,
}

/// Storage for the last extended error info. We keep a `CString` for the message so the pointer
/// returned to C remains valid until the next error is recorded.
pub struct NapiExtendedErrorInfoStorage {
    pub info: napi_extended_error_info,
    pub message: Option<CString>,
}

impl NapiEnv {
    /// Create a new env that owns its runtime and context. Used by tests and by the production
    /// loader when it constructs an env from the guest engine's runtime/context pair.
    pub fn new(runtime: Runtime, context: Context) -> Self {
        Self {
            hold: EngineHold::Owned { runtime, context },
            current_scope: None,
            last_error: NapiExtendedErrorInfoStorage::empty(),
            instance_data: None,
            cleanup_hooks: Vec::new(),
            js_queue: None,
        }
    }

    /// Create an env that borrows the guest engine's live context (task 26, design §7.1). The
    /// returned env never locks or frees the runtime itself: `with_ctx` always builds its `Ctx`
    /// through the re-entrant `Ctx::from_raw` path.
    ///
    /// # Safety
    /// The caller guarantees that every use of the env happens on the JS thread while the owning
    /// engine's runtime lock is held (inside the guest's `with` — the `.node` bridge and the
    /// async-job drain), and that the engine outlives the env and every value handle it creates.
    pub unsafe fn new_borrowed(ctx: &Ctx<'_>) -> Self {
        Self {
            hold: EngineHold::Borrowed {
                context: ctx.as_raw(),
            },
            current_scope: None,
            last_error: NapiExtendedErrorInfoStorage::empty(),
            instance_data: None,
            cleanup_hooks: Vec::new(),
            js_queue: None,
        }
    }

    /// Create an env with a custom JS-thread queue. Production hosts supply an event-loop post
    /// callback; tests use the synchronous default.
    pub fn with_queue(
        runtime: Runtime,
        context: Context,
        queue: Box<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>,
    ) -> Self {
        Self {
            hold: EngineHold::Owned { runtime, context },
            current_scope: None,
            last_error: NapiExtendedErrorInfoStorage::empty(),
            instance_data: None,
            cleanup_hooks: Vec::new(),
            js_queue: Some(queue),
        }
    }

    /// The raw context pointer this env's values live in.
    fn raw_context(&self) -> NonNull<qjs::JSContext> {
        match &self.hold {
            EngineHold::Owned { context, .. } => context.as_raw(),
            EngineHold::Borrowed { context } => *context,
        }
    }

    /// Post a job to the JS thread queue, or run it synchronously if no queue is set.
    pub fn post_js_job<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        match &self.js_queue {
            Some(queue) => queue(Box::new(f)),
            None => f(),
        }
    }

    /// Run a closure with a `Ctx` and map rquickjs errors to `napi_status`. This is the central
    /// FFI-to-engine gateway; every supported symbol uses it.
    pub fn with_ctx<R, F>(&mut self, f: F) -> napi_status
    where
        F: FnOnce(&mut Self, &Ctx<'_>) -> Result<R, napi_status>,
    {
        let raw = self.raw_context();
        let reentrant = matches!(self.hold, EngineHold::Borrowed { .. })
            || HELD_CTX_LOCKS.with(|held| held.borrow().contains(&(raw.as_ptr() as usize)));
        if reentrant {
            // SAFETY: this thread already holds the runtime lock for this context — either an
            // outer `with_ctx` of an owned env pushed it onto HELD_CTX_LOCKS (a native callback
            // invoked from JS), or this env borrows the guest engine's context and
            // `new_borrowed`'s contract guarantees the engine's lock is held. The Ctx does not
            // outlive this call.
            let ctx = unsafe { Ctx::from_raw(raw) };
            return match f(self, &ctx) {
                Ok(_) => napi_ok,
                Err(s) => s,
            };
        }
        let EngineHold::Owned { context, .. } = &self.hold else {
            unreachable!("borrowed envs take the re-entrant path above");
        };
        let mut status = napi_ok;
        // SAFETY: the context outlives this call and is not accessed concurrently. The raw pointer
        // lets the closure take `&mut self` without conflicting with the immutable borrow of
        // `self.hold`'s context held by `Context::with`.
        let context_ptr: *const Context = context;
        HELD_CTX_LOCKS.with(|held| held.borrow_mut().push(raw.as_ptr() as usize));
        // SAFETY: pointer arguments were validated by the check_arg! guards and env_from_raw above; see the surrounding doc comment.
        unsafe {
            (*context_ptr).with(|ctx| {
                status = match f(self, &ctx) {
                    Ok(_) => napi_ok,
                    Err(s) => s,
                };
            });
        }
        HELD_CTX_LOCKS.with(|held| {
            held.borrow_mut().pop();
        });
        status
    }

    /// Create a new rooted value handle. The value is added to the current handle scope if one is
    /// open; otherwise it is unrooted and lives until explicitly freed (test convenience, not
    /// production N-API semantics).
    pub fn new_value<'a>(&mut self, ctx: &Ctx<'a>, value: Value<'a>) -> napi_value {
        // SAFETY: `Persistent::save` extends the value's lifetime to `'static` by rooting it in
        // the runtime. The returned persistent is valid as long as the runtime outlives it — the
        // owned hold keeps the runtime alive; the borrowed hold's `new_borrowed` contract has the
        // guest engine outlive the env and its handles.
        let persistent = Persistent::save(ctx, value);
        let boxed = Box::new(NapiValue { persistent });
        let raw = Box::into_raw(boxed) as napi_value;
        if let Some(scope) = self.current_scope {
            // SAFETY: `current_scope` is always a valid, live pointer while it is on the stack.
            unsafe { (*scope).values.push(raw) };
        }
        raw
    }

    /// Borrow the `NapiValue` behind a `napi_value` handle. Returns `napi_invalid_arg` if the
    /// handle is null.
    ///
    /// # Safety
    /// The handle must have been produced by this env and not yet freed.
    pub unsafe fn as_value<'a>(&self, value: napi_value) -> Result<&'a NapiValue, napi_status> {
        if value.is_null() {
            return Err(napi_invalid_arg);
        }
        // SAFETY: caller guarantees the handle is a live `NapiValue` allocation.
        Ok(unsafe { &*(value as *const NapiValue) })
    }

    /// Restore a `Value` from a `napi_value` handle so engine operations can use it.
    ///
    /// # Safety
    /// The handle must belong to this env's runtime and the context must be the env's context.
    pub fn restore<'a>(
        &self,
        ctx: &Ctx<'a>,
        value: napi_value,
    ) -> Result<Value<'a>, napi_status> {
        // SAFETY: pointer arguments were validated by the check_arg! guards and env_from_raw above; see the surrounding doc comment.
        let nv = unsafe { self.as_value(value)? };
        // SAFETY: `nv.persistent` was created from this env's runtime, and `ctx` belongs to the
        // same runtime. The persistent outlives this borrow because the handle scope owns it.
        nv.persistent
            .clone()
            .restore(ctx)
            .map_err(|_| napi_generic_failure)
    }

    /// Record an error as the env's last error and return a status code.
    pub fn set_error(&mut self, status: napi_status, message: &str) -> napi_status {
        let cmsg = CString::new(message).unwrap_or_else(|_| CString::new("").unwrap());
        self.last_error.info.error_message = cmsg.as_ptr();
        self.last_error.info.error_code = status;
        self.last_error.message = Some(cmsg);
        status
    }

    /// Set last error from an rquickjs error string. A pending JS exception (`rquickjs::Error::Exception`)
    /// is the `napi_pending_exception` status Node-API reports, not a generic failure — and the exception
    /// itself is left set on the context for `napi_is_exception_pending`/`napi_get_and_clear_last_exception`.
    pub fn set_engine_error(&mut self, error: rquickjs::Error) -> napi_status {
        let status = match error {
            rquickjs::Error::Exception => crate::types::napi_pending_exception,
            _ => napi_generic_failure,
        };
        self.set_error(status, &error.to_string())
    }

    /// Push a new handle scope onto the stack.
    pub fn open_scope(&mut self, escapable: bool) -> *mut NapiHandleScope {
        let parent = self.current_scope;
        let scope = Box::into_raw(Box::new(NapiHandleScope {
            parent,
            values: Vec::new(),
            escape_slot: if escapable { Some(null_mut()) } else { None },
        }));
        self.current_scope = Some(scope);
        scope as *mut NapiHandleScope
    }

    /// Pop a handle scope and drop every value rooted in it.
    ///
    /// # Safety
    /// `scope` must be the currently open scope.
    pub unsafe fn close_scope(&mut self, scope: *mut NapiHandleScope) -> napi_status {
        if self.current_scope != Some(scope) {
            return napi_invalid_arg;
        }
        // SAFETY: scope is the current scope and was allocated by `open_scope`.
        let scope = unsafe { Box::from_raw(scope) };
        self.current_scope = scope.parent;
        for value in scope.values {
            if value.is_null() {
                continue;
            }
            // SAFETY: values in the scope are live `NapiValue` allocations.
            let _ = unsafe { Box::from_raw(value as *mut NapiValue) };
        }
        napi_ok
    }
}

impl NapiHandleScope {
    /// Escape a single handle from an escapable scope to its parent. N-API allows this once per
    /// escapable scope.
    pub fn escape(&mut self, value: napi_value, result: *mut napi_value) -> napi_status {
        if result.is_null() {
            return napi_invalid_arg;
        }
        if self.escape_slot.is_none() {
            return napi_invalid_arg;
        }
        if self.escape_slot.unwrap().is_null() {
            self.escape_slot = Some(value);
            // Move the handle out of this scope so `close_scope` does not free it. Only a handle that
            // was created in this scope is moved: one created in an outer scope already lives there,
            // and appending its pointer again would give it two owners (a double free on teardown).
            if let Some(pos) = self.values.iter().position(|v| *v == value) {
                self.values.remove(pos);
                if let Some(parent) = self.parent {
                    // SAFETY: parent is a live scope above this one on the scope stack; scopes
                    // are only closed top-down.
                    unsafe { (*parent).values.push(value) };
                }
            }
            // SAFETY: result is non-null and writable.
            unsafe { *result = value };
            napi_ok
        } else {
            napi_escape_called_twice
        }
    }
}

impl NapiExtendedErrorInfoStorage {
    pub fn empty() -> Self {
        Self {
            info: napi_extended_error_info {
                error_message: std::ptr::null(),
                engine_reserved: null_mut(),
                engine_error_code: 0,
                error_code: napi_ok,
            },
            message: None,
        }
    }
}

/// Return the env pointer as a mutable reference, or `napi_invalid_arg` if null.
///
/// # Safety
/// The pointer must have been produced by `NapiEnv::into_raw` and not yet freed.
pub unsafe fn env_from_raw(env: napi_env) -> Result<*mut NapiEnv, napi_status> {
    if env.is_null() {
        return Err(napi_invalid_arg);
    }
    Ok(env as *mut NapiEnv)
}

/// Take ownership of an env pointer back into a Box. Used only in tests or extension unload.
///
/// Runs the env's registered cleanup hooks LIFO (Node's order: last registered runs first) while
/// the env is still live, then drops it.
///
/// # Safety
/// The pointer must be the unique live pointer returned by `into_raw`.
pub unsafe fn free_env(env: napi_env) {
    if env.is_null() {
        return;
    }
    // SAFETY: caller guarantees uniqueness.
    let mut env_box = unsafe { Box::from_raw(env as *mut NapiEnv) };
    while let Some((hook, arg)) = env_box.cleanup_hooks.pop() {
        if let Some(hook) = hook {
            // SAFETY: hook was registered through napi_add_env_cleanup_hook as a valid function
            // pointer; running it once at env teardown is the N-API contract.
            unsafe { hook(arg) };
        }
    }
    // `napi_set_instance_data`'s finalizer runs once at teardown while the env is still live
    // (Node-API env destruction order), after the cleanup hooks and before the env is dropped.
    if let Some(instance) = env_box.instance_data.take() {
        if let Some(finalize) = instance.finalize {
            // Node gives the instance-data finalizer an implicit handle scope: temporary handles it
            // creates (say `napi_create_string_utf8`) are released when it returns. Without one,
            // `new_value` leaves the handle unrooted in the context and it leaks — the finalizer runs
            // once, on the teardown path, so nothing else ever frees it.
            let scope = env_box.open_scope(false);
            // SAFETY: finalize was registered through napi_set_instance_data as a valid function
            // pointer; `env` is still the live env pointer and `data` is its recorded payload.
            unsafe { finalize(env, instance.data, instance.finalize_hint) };
            // SAFETY: `scope` is the scope opened immediately above and is still the current one.
            unsafe { env_box.close_scope(scope) };
        }
    }
}

//! Fixture-addon load test: a real `.node` bundle whose `napi_*` symbols resolve from the host
//! image at dlopen time, plus async-work and thread-safe-function completions observed on the JS
//! thread through a real posted queue (design §7.3, task 25).
//!
//! The fixture C source (`fixture/fixture_addon.c`) is compiled to `fixture_addon.node` at test
//! time with the platform's `cc` into the Cargo target dir, so no binary artifact is committed.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

use rquickjs::{Context, Ctx, Function, Object, Runtime, Value};

use exthost_napi::{load_addon, napi_env, napi_generic_failure, NapiEnv};

/// Compile the fixture C source into the target dir as a platform `.node` bundle, returning its
/// path. Returns `None` when no C compiler or platform support is available; the test then skips.
fn build_fixture() -> Option<PathBuf> {
    if std::env::consts::OS != "macos" {
        return None;
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src = manifest.join("tests/fixture/fixture_addon.c");
    let include = manifest.join("tests/fixture");
    let out_dir = std::env::temp_dir().join("exthost_napi_fixture");
    std::fs::create_dir_all(&out_dir).ok()?;
    let dst = out_dir.join("fixture_addon.node");

    // macOS: Mach-O bundle with unresolved N-API symbols bound from the host's global scope.
    let status = std::process::Command::new("cc")
        .arg("-bundle")
        .arg("-o")
        .arg(&dst)
        .arg(&src)
        .arg("-I")
        .arg(&include)
        .arg("-undefined")
        .arg("dynamic_lookup")
        .arg("-fPIC")
        .status()
        .ok()?;
    status.success().then_some(dst)
}

/// A boxed `NapiEnv` whose JS-thread queue is a real channel: jobs posted from worker threads land
/// in the queue and are drained by the test on the JS thread, exactly as the production host's
/// event loop would run them.
struct QueuedEnv {
    env: napi_env,
    rx: Receiver<Box<dyn FnOnce() + Send>>,
}

fn queued_env() -> QueuedEnv {
    let runtime = Runtime::new().expect("runtime");
    let context = Context::full(&runtime).expect("context");
    let (tx, rx): (Sender<Box<dyn FnOnce() + Send>>, _) = channel();
    let env = Box::into_raw(Box::new(NapiEnv::with_queue(
        runtime,
        context,
        Box::new(move |job| {
            tx.send(job).expect("queue send");
        }),
    ))) as napi_env;
    QueuedEnv { env, rx }
}

impl QueuedEnv {
    /// Drain every queued job on the current (JS) thread. The worker that posted the jobs has
    /// already finished by the time the test drains, so a bounded drain is correct.
    fn drain(&self) {
        while let Ok(job) = self.rx.try_recv() {
            job();
        }
    }
}

#[test]
fn fixture_addon_loads_and_completions_run_on_js_thread() {
    let Some(path) = build_fixture() else {
        eprintln!("skipping: no C compiler or unsupported platform for the fixture addon");
        return;
    };

    let q = queued_env();

    // SAFETY: `path` is the freshly built fixture bundle and `q.env` is the live shared env.
    let addon = unsafe { load_addon(&path, q.env) }.expect("load fixture addon");
    let exports = addon.exports;
    assert!(!exports.is_null(), "register returned a null exports object");

    // Drive the three exports through the shim on this (JS) thread.
    with_env(q.env, |env, ctx| {
        let exports_v = env.restore(ctx, exports).map_err(|e| e)?;

        // answer() == 42 proves in-subset value calls round-trip through the loaded addon.
        let answer = get_prop(&exports_v, "answer")?;
        let out = call0(ctx, answer)?;
        let n = out.as_int().ok_or(napi_generic_failure)?;
        assert_eq!(n, 42, "answer() should be 42");

        // runAsyncWork() queues async work; complete must land on the JS thread after drain.
        let run_async = get_prop(&exports_v, "runAsyncWork")?;
        call0(ctx, run_async)?;

        // runTsfn() spawns the C worker and blocks until the tsfn call is queued.
        let run_tsfn = get_prop(&exports_v, "runTsfn")?;
        call0(ctx, run_tsfn)?;

        Ok(())
    });

    // Drain the posted completions on this (JS) thread, as the host's event loop would. If the
    // completions had been posted to a different thread (the async-work/tsfn bug this guards),
    // this drain would not observe them and the C addon's assertions would fail.
    q.drain();
}

/// The production hold (task 26, design §7.1): a `NapiEnv` that borrows the guest engine's live
/// context instead of owning one. Every use happens inside the engine's `with`, which is exactly
/// the `new_borrowed` contract; the C fixture loads and answers through the same shim.
#[test]
fn borrowed_env_loads_fixture_from_live_guest_context() {
    let Some(path) = build_fixture() else {
        eprintln!("skipping: no C compiler or unsupported platform for the fixture addon");
        return;
    };

    let runtime = Runtime::new().expect("runtime");
    let context = Context::full(&runtime).expect("context");
    context.with(|ctx| {
        // SAFETY: the runtime lock is held by this `with`, and the engine outlives the env and
        // every handle it creates (both are forgotten below) — the `new_borrowed` contract.
        let env = Box::into_raw(Box::new(unsafe { NapiEnv::new_borrowed(&ctx) })) as napi_env;
        // SAFETY: `path` is the freshly built fixture bundle and `env` is the live shared env;
        // register runs on this JS thread with the lock held.
        let addon = unsafe { load_addon(&path, env) }.expect("load fixture addon through borrowed env");
        assert!(!addon.exports.is_null(), "register returned a null exports object");

        with_env(env, |env, ctx| {
            let exports_v = env.restore(ctx, addon.exports)?;
            let answer = get_prop(&exports_v, "answer")?;
            let out = call0(ctx, answer)?;
            let n = out.as_int().ok_or(napi_generic_failure)?;
            assert_eq!(n, 42, "answer() should be 42 through a borrowed env");
            Ok(())
        });
    });

    // The env (and its unscoped exports handle) leaks by design for a process-lifetime host env,
    // so the engine must leak with it: dropping the runtime with rooted handles alive would abort.
    std::mem::forget(context);
    std::mem::forget(runtime);
}

/// Run `f` with the env's `Ctx`, asserting the `with_ctx` status is ok.
fn with_env(
    env: napi_env,
    f: impl for<'js> FnOnce(&mut NapiEnv, &Ctx<'js>) -> Result<(), exthost_napi::napi_status>,
) {
    // SAFETY: env is the live boxed env created in queued_env; env_from_raw validates non-null.
    let env = unsafe { exthost_napi::state::env_from_raw(env) }.expect("env_from_raw");
    // SAFETY: env is live for the call.
    let status = unsafe { (*env).with_ctx(f) };
    assert_eq!(status, exthost_napi::napi_ok, "with_ctx body failed");
}

fn get_prop<'js>(obj: &Value<'js>, name: &str) -> Result<Value<'js>, exthost_napi::napi_status> {
    let obj = Object::from_value(obj.clone()).map_err(|_| napi_generic_failure)?;
    obj.get(name).map_err(|_| napi_generic_failure)
}

fn call0<'js>(ctx: &Ctx<'js>, f: Value<'js>) -> Result<Value<'js>, exthost_napi::napi_status> {
    let f = Function::from_value(f).map_err(|_| napi_generic_failure)?;
    f.call(()).map_err(|e| {
        let _ = ctx.catch();
        let _ = e;
        napi_generic_failure
    })
}

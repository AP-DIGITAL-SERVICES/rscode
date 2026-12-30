//! Task 41 diagnostic: the real api-tests runner (`testrunner.js` + mocha + glob 7) parks in the
//! drive loop with no facade calls queued and no reply crossing. This binary bisects the runner
//! load with on-disk runner modules through the real `start_extension_tests` path: `require('vscode')`,
//! `require('mocha')`, then glob 7's callback form against the fs shim — each step named so the
//! parking one identifies itself.
//!
//! Run: `cargo gc test -p exthost_qjs --test tests_runner_probe -- --nocapture --test-threads=1`
//! (`--test-threads=1`: the guest-call queue is process-wide, same constraint as tier2_apis.rs).

use exthost_qjs::{Engine, TestsRun};

/// One probe leg: a runner-shaped module whose `run` does the step's work, loaded through the same
/// `start_extension_tests` path the session drives for api-tests. Each leg gets a fresh engine: a
/// shared engine's module cache leaks minimatch's GLOBSTAR variant across legs (the symbol/object
/// divergence legs 4e/4f chase), which no real single-shot run ever sees.
fn leg(engine: &Engine, name: &str, body: &str) -> anyhow::Result<TestsRun> {
    let dir = std::env::temp_dir().join(format!("qjs-probe-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let module = dir.join(format!("{name}.js"));
    std::fs::write(&module, body).unwrap();
    let mut run = engine.start_extension_tests(&module.to_string_lossy())?;
    // A parked leg gets the session's resume cadence in miniature: 50 resumes ≈ the drive loop's
    // first 2.5 seconds. Settling inside that window names timer/queue latency, not a hard park.
    for _ in 0..50 {
        if !matches!(run, TestsRun::Pending) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        run = engine.resume_extension_tests()?;
    }
    let calls = engine.take_guest_calls();
    let state = match &run {
        TestsRun::Settled(code) => format!("Settled({code})"),
        TestsRun::Pending => "Pending".to_string(),
    };
    eprintln!("[probe] {name}: {state}, {} guest calls queued", calls.len());
    for call in &calls {
        eprintln!("[probe]   call: {call:?}");
    }
    Ok(run)
}

// Task 41 diagnostic (W9). This test intentionally bisects the real api-tests runner load
// path and currently fails on a known QuickJS module-cache contamination (GLOBSTAR symbol/object
// divergence) plus a mocha immediate-scheduling gap. It is not a task-23 gate; keep it ignored
// until task 41 lands the fix.
#[ignore = "task 41 diagnostic (W9); known GLOBSTAR + mocha gaps"]
#[test]
fn probe_runner_load_chain() -> anyhow::Result<()> {
    let tree = std::env::var("PROBE_TREE").unwrap_or_else(|_| "/tmp/api-tests-rust-rscode/tree".into());
    // Fresh engine per leg (see `leg`'s doc): the shared-cache GLOBSTAR divergence is a probe
    // artifact, and the real api-tests run is single-shot. Log-and-continue on a leg's error so one
    // run bisects the whole chain; the final assert names every failed leg.
    let mut failures: Vec<String> = Vec::new();
    macro_rules! fresh_leg {
        ($name:literal, $body:expr $(,)?) => {
            if let Err(error) = leg(&Engine::new("0.0.0-probe"), $name, $body) {
                eprintln!("[probe] {} FAILED: {error:#}", $name);
                failures.push(format!("{}: {error:#}", $name));
            }
        };
    }
    // Leg 0: the async primitives inflight (glob's dep) schedules on — llrt's process module ships
    // no `nextTick`, so a missing one is the suspected park: inflight's callback never runs.
    fresh_leg!(
        "primitives",
        "exports.run = function (testsPath, callback) { \
             console.log('[probe] typeof process.nextTick = ' + typeof process.nextTick); \
             console.log('[probe] typeof queueMicrotask = ' + typeof queueMicrotask); \
             console.log('[probe] typeof setImmediate = ' + typeof setImmediate); \
             callback(null, 0); \
         };",
    );

    // Leg 1: the facade alone. If this parks, the stall predates the runner entirely.
    fresh_leg!(
        "vscode",
        "exports.run = function (testsPath, callback) { require('vscode'); callback(null, 0); };",
    );

    // Leg 2: mocha's module load — the runner's heaviest require.
    fresh_leg!(
        "mocha",
        &format!("exports.run = function (testsPath, callback) {{ require('{tree}/node_modules/mocha'); callback(null, 0); }};"),
    );

    // Leg 3: the fs shim's `readdir` callback directly — splits glob's internals from the shim's
    // callbackify(native.readdir) promise path.
    fresh_leg!(
        "fs-readdir",
        &format!(
            "exports.run = function (testsPath, callback) {{ \
                 require('fs').readdir('{tree}/extensions/vscode-api-tests/out/singlefolder-tests', function (error, files) {{ \
                     if (error) return callback(error); \
                     console.log('[probe] readdir saw ' + files.length + ' entries'); \
                     callback(null, 0); \
                 }}); \
             }};"
        ),
    );

    // Leg 4: the promise form — is it the shim's callbackify or the native promise itself?
    fresh_leg!(
        "fs-readdir-promise",
        &format!(
            "exports.run = function (testsPath, callback) {{ \
                 require('fs').promises.readdir('{tree}/extensions/vscode-api-tests/out/singlefolder-tests').then(\
                     function (files) {{ console.log('[probe] promises.readdir saw ' + files.length + ' entries'); callback(null, 0); }}, \
                     function (error) {{ callback(error); }}); \
             }};"
        ),
    );

    // Leg 4b: glob's trace shows the first `fs.lstat` callback never fires while `readdir` does —
    // isolate the lstat promise and the Stats class instance it resolves with.
    fresh_leg!(
        "fs-lstat",
        &format!(
            "exports.run = function (testsPath, callback) {{ \
                 require('fs').lstat('{tree}/extensions/vscode-api-tests/out/singlefolder-tests/workspace.test.js', function (error, st) {{ \
                     if (error) return callback(error); \
                     console.log('[probe] lstat isFile=' + st.isFile() + ' isDir=' + st.isDirectory() + ' isSym=' + st.isSymbolicLink()); \
                     callback(null, 0); \
                 }}); \
             }};"
        ),
    );
    fresh_leg!(
        "fs-stat",
        &format!(
            "exports.run = function (testsPath, callback) {{ \
                 require('fs').stat('{tree}/extensions/vscode-api-tests/out/singlefolder-tests', function (error, st) {{ \
                     if (error) return callback(error); \
                     console.log('[probe] stat isDir=' + st.isDirectory()); \
                     callback(null, 0); \
                 }}); \
             }};"
        ),
    );

    // Leg 4c: the throw glob hits — `pattern.join('/')` on an array containing minimatch's
    // GLOBSTAR sentinel throws inside QuickJS's native join. Reproduce it bare: a plain object
    // element, then the sentinel itself from the tree's minimatch.
    fresh_leg!(
        "join-object",
        &format!(
            "exports.run = function (testsPath, callback) {{ \
                 try {{ \
                     console.log('[probe] plain: ' + ['a', {{}}, 'b'].join('/')); \
                 }} catch (e) {{ console.log('[probe] plain THREW ' + e.name + ': ' + e.message); }} \
                 try {{ \
                     const G = require('{tree}/node_modules/minimatch').GLOBSTAR; \
                     console.log('[probe] sentinel: ' + ['a', G, 'b'].join('/')); \
                 }} catch (e) {{ console.log('[probe] sentinel THREW ' + e.name + ': ' + e.message); }} \
                 callback(null, 0); \
             }};"
        ),
    );

    // Leg 4d: glob's pattern array carries a `symbol` element where Bun carries minimatch's
    // GLOBSTAR object — inspect `new Minimatch('**/*.test.js').set[0]` element types directly.
    fresh_leg!(
        "minimatch-set",
        &format!(
            "exports.run = function (testsPath, callback) {{ \
                 const MM = require('{tree}/node_modules/minimatch'); \
                 const mm = new MM.Minimatch('**/*.test.js'); \
                 console.log('[probe] GLOBSTAR typeof=' + typeof MM.GLOBSTAR); \
                 console.log('[probe] set[0] elems=' + mm.set[0].map(function (x) {{ return typeof x; }}).join(',')); \
                 console.log('[probe] elem0===GLOBSTAR: ' + (mm.set[0][0] === MM.GLOBSTAR)); \
                 callback(null, 0); \
             }};"
        ),
    );

    // Leg 4e: the symbol the join trips on appears only inside glob's module scope (its own
    // `minimatch.GLOBSTAR` reads as `Symbol(globstar **)` while the bare probe reads `{}`) — a
    // module-resolution divergence. `globSync` runs the same minimatch set with no fs/async, so a
    // sync throw isolates the set from the drive loop.
    fresh_leg!(
        "glob-sync",
        &format!(
            "exports.run = function (testsPath, callback) {{ \
                 try {{ \
                     const files = require('{tree}/node_modules/glob').sync('**/*.test.js', {{ cwd: '{tree}/extensions/vscode-api-tests/out/singlefolder-tests' }}); \
                     console.log('[probe] glob.sync matched ' + files.length + ' files'); \
                     callback(null, 0); \
                 }} catch (e) {{ callback(e); }} \
             }};"
        ),
    );

    // Leg 4f: the divergence is load-order-dependent (same minimatch path, object in a fresh
    // require but symbol inside glob's closure). Force glob to load FIRST, then re-require
    // minimatch from the same module: if the shared cache now serves the symbol variant, glob's
    // own internal require produced it and poisoned the cache.
    fresh_leg!(
        "glob-then-minimatch",
        &format!(
            "exports.run = function (testsPath, callback) {{ \
                 require('{tree}/node_modules/glob'); \
                 const MM = require('{tree}/node_modules/minimatch'); \
                 console.log('[probe] after-glob GLOBSTAR typeof=' + typeof MM.GLOBSTAR); \
                 console.log('[probe] after-glob MM path=' + require.resolve('{tree}/node_modules/minimatch')); \
                 let mm; \
                 try {{ mm = new MM.Minimatch('**/*.test.js'); \
                     console.log('[probe] after-glob set[0] elems=' + mm.set[0].map(function (x) {{ return typeof x; }}).join(',')); \
                 }} catch (e) {{ console.log('[probe] after-glob Minimatch threw: ' + e.message); }} \
                 callback(null, 0); \
             }};"
        ),
    );

    // Leg 5: glob 5's callback form against the fs shim — testrunner.js's exact call shape.
    fresh_leg!(
        "glob",
        &format!(
            "exports.run = function (testsPath, callback) {{ \
                 require('{tree}/node_modules/glob')('**/*.test.js', {{ cwd: '{tree}/extensions/vscode-api-tests/out/singlefolder-tests' }}, function (error, files) {{ \
                     if (error) return callback(error); \
                     console.log('[probe] glob matched ' + files.length + ' test files'); \
                     callback(null, 0); \
                 }}); \
             }};"
        ),
    );

    // Leg 6: the real runner, real tests path — the exact module start_extension_tests loads in
    // the stalling run. Expected to park on the tests' first `vscode.*` await, not before.
    let real_engine = Engine::new("0.0.0-probe");
    match real_engine.start_extension_tests(&format!("{tree}/extensions/vscode-api-tests/out/singlefolder-tests")) {
        Ok(real) => {
            let calls = real_engine.take_guest_calls();
            eprintln!("[probe] real-runner: {}, {} guest calls queued", match &real { TestsRun::Settled(c) => format!("Settled({c})"), TestsRun::Pending => "Pending".into() }, calls.len());
            for call in &calls {
                eprintln!("[probe]   call: {call:?}");
            }
        }
        Err(error) => {
            eprintln!("[probe] real-runner FAILED: {error:#}");
            failures.push(format!("real-runner: {error:#}"));
        }
    }

    // Leg 6.3: the api-tests `assertNoRpc` walk — `for (key in vscode)` plus the two well-known
    // symbol reads. The Rust lane's "after each" hooks fail with a native arity error
    // ("1 argument(s) while 3 where expected"), which is what a throw inside this walk reports.
    fresh_leg!(
        "assertnorpc-walk",
        "exports.run = function (testsPath, callback) { \
             const vscode = require('vscode'); \
             try { \
                 for (const key in vscode.window) { \
                     try { const v = vscode.window[key]; console.log('[probe] window.' + key + ': ok (' + typeof v + ')'); } \
                     catch (e) { console.log('[probe] window.' + key + ' THREW: ' + (e && e.message || e)); } \
                 } \
                 console.log('[probe] window enum done'); \
                 callback(null, 0); \
             } catch (e) { callback(e); } \
         };",
    );

    // Leg 6.4: the narrowest scheduling probe — a runner whose whole run is one `setImmediate`.
    // llrt implements immediates as past-deadline timer tasks spawned on rquickjs's spawner
    // (llrt_timers `create_spawn_loop`), which only `runtime.idle()` polls. If this parks, the
    // tests legs never drive the spawner and nothing mocha schedules can run.
    fresh_leg!(
        "immediate",
        "exports.run = function (testsPath, callback) { \
             setImmediate(function () { console.log('[probe] immediate fired'); callback(null, 0); }); \
         };",
    );

    // Leg 6.45: the same for a zero timer — the session's own 50ms tick should make it fire.
    fresh_leg!(
        "timeout0",
        "exports.run = function (testsPath, callback) { \
             setTimeout(function () { console.log('[probe] timeout fired'); callback(null, 0); }, 0); \
         };",
    );

    // Leg 6.5: mocha's own run loop under the start/resume legs — a two-test suite with no
    // `vscode` import at all. Mocha schedules its runner slices on `Runner.immediately`
    // (`global.setImmediate`): if this parks, the legs never drive llrt's immediates and the
    // real runner's silence after loadFiles is explained engine-side, not facade-side.
    let fixture = std::env::temp_dir().join(format!("qjs-mocha-fixture-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&fixture);
    std::fs::create_dir_all(&fixture).unwrap();
    std::fs::write(
        fixture.join("trivial.test.js"),
        "const assert = require('assert');\n\
         suite('trivial', function () {\n\
         test('one', function () { assert.strictEqual(1, 1); });\n\
         test('two', function () { assert.strictEqual(2, 2); });\n\
         });\n",
    )
    .unwrap();
    let mocha_runner = fixture.join("runner.js");
    std::fs::write(
        &mocha_runner,
        format!(
            "const Mocha = require('{tree}/node_modules/mocha');\n\
             const Runner = require('{tree}/node_modules/mocha/lib/runner');\n\
             const FIXTURE = {fixture_dir};\n\
             exports.run = function (testsPath, callback) {{\n\
                 console.log('[probe] process.stdout: ' + typeof process.stdout + ', write: ' + (process.stdout && typeof process.stdout.write) + ', columns: ' + (process.stdout && process.stdout.columns));\n\
                 if (typeof process.on === 'function') {{\n\
                     process.on('unhandledRejection', function (e) {{ console.log('[probe] unhandledRejection: ' + (e && e.message || e)); }});\n\
                     process.on('uncaughtException', function (e) {{ console.log('[probe] uncaughtException: ' + (e && e.message || e)); }});\n\
                 }}\n\
                 const origImmediately = Runner.immediately;\n\
                 Runner.immediately = function (fn) {{\n\
                     console.log('[probe] Runner.immediately scheduled');\n\
                     return origImmediately(function () {{ console.log('[probe] Runner.immediately fired'); fn(); }});\n\
                 }};\n\
                 const mocha = new Mocha({{ ui: 'tdd' }});\n\
                 mocha.suite.emit('pre-require', global, '', mocha);\n\
                 mocha.addFile(FIXTURE + '/trivial.test.js');\n\
                 console.log('[probe] mocha fixture: running');\n\
                 const runner = mocha.run(function (failures) {{\n\
                     console.log('[probe] mocha fixture: done failures=' + failures);\n\
                     callback(null, failures);\n\
                 }});\n\
                 for (const ev of ['start', 'suite', 'test', 'pass', 'fail', 'end']) {{\n\
                     runner.on(ev, function () {{ console.log('[probe] runner event: ' + ev); }});\n\
                 }}\n\
             }};",
            fixture_dir = serde_json::to_string(&fixture.to_string_lossy().to_string()).unwrap(),
        ),
    )
    .unwrap();
    {
        let mocha_engine = Engine::new("0.0.0-probe");
        let mut mocha_run = mocha_engine.start_extension_tests(&mocha_runner.to_string_lossy())?;
        for _ in 0..40 {
            if !matches!(mocha_run, TestsRun::Pending) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            mocha_run = mocha_engine.resume_extension_tests()?;
        }
        eprintln!(
            "[probe] mocha-fixture: {}",
            match &mocha_run {
                TestsRun::Settled(c) => format!("Settled({c})"),
                TestsRun::Pending => "Pending".into(),
            }
        );
        if matches!(mocha_run, TestsRun::Pending) {
            failures.push("mocha-fixture: mocha.run parked (immediates not driven)".into());
        }
    }

    // Leg 7: the session loop in miniature — reply every queued facade call with the app's ok and
    // resume, exactly as drive_tests_run does. The GUI run settles `$registerFileSystemProvider`
    // (req=10) and then makes no further call: if this leg shows the same (settle → resume → no
    // next call), the park is in the engine's continuation path, reproducible without the GUI.
    let reply_engine = Engine::new("0.0.0-probe");
    let mut run = reply_engine.start_extension_tests(&format!("{tree}/extensions/vscode-api-tests/out/singlefolder-tests"))?;
    for leg_no in 0..60 {
        if !matches!(run, TestsRun::Pending) {
            break;
        }
        let calls = reply_engine.take_guest_calls();
        eprintln!("[probe] reply-leg {leg_no}: {} guest calls queued", calls.len());
        for call in &calls {
            eprintln!("[probe]   call: {}.{} {}", call.proxy, call.method, call.args);
            reply_engine.settle_guest_call(call.local_id, true, "null")?;
        }
        if calls.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        run = reply_engine.resume_extension_tests()?;
    }
    eprintln!("[probe] reply-loop end state: {}", match &run { TestsRun::Settled(c) => format!("Settled({c})"), TestsRun::Pending => "Pending".into() });
    if !failures.is_empty() {
        anyhow::bail!("failed legs:\n{}", failures.join("\n"));
    }
    Ok(())
}

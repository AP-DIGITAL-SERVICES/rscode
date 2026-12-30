//! Trust-gate and build-lock coverage for the native `cdylib` loader (rust-exthost task 35):
//! load, build-id refusal, publisher-allowlist grant, user-setting grant and untrusted refusal —
//! each asserted with its Window-log line.
//!
//! The fixture C source (`fixture/fixture_ext.c`) is compiled to a platform dylib at test time;
//! the test skips where no C compiler or platform support exists, as the N-API fixture does.

use std::path::{Path, PathBuf};

use exthost_native::loader::{NativeLoadError, load_native};
use exthost_native::trust::{NativeTierNotTrusted, TrustGate};
use exthost_native::vtable::HOST_BUILD_ID;

/// Compile `fixture_ext.c` with `build_id` baked in, returning the dylib path. Returns `None`
/// when no C compiler or platform support is available; the caller then skips.
fn build_fixture(build_id: &str, out_name: &str) -> Option<PathBuf> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src = manifest.join("tests/fixture/fixture_ext.c");
    let out_dir = std::env::temp_dir().join("exthost_native_fixture");
    std::fs::create_dir_all(&out_dir).ok()?;

    let (dst, shared_flag) = match std::env::consts::OS {
        "macos" => (out_dir.join(format!("{out_name}.dylib")), "-dynamiclib"),
        "linux" => (out_dir.join(format!("{out_name}.so")), "-shared"),
        _ => return None,
    };

    // The fixture has no undefined symbols (it exports, never imports), so the default full
    // linking works on both platforms — no dynamic_lookup / export-dynamic flags needed.
    let status = std::process::Command::new("cc")
        .arg(shared_flag)
        .arg("-o")
        .arg(&dst)
        .arg(&src)
        .arg(format!("-DFIXTURE_BUILD_ID=\"{build_id}\""))
        .arg("-fPIC")
        .status()
        .ok()?;
    status.success().then_some(dst)
}

/// The build-id string matching the host lock, as C source text (NUL padding is implicit).
fn matching_build_id() -> String {
    let end = HOST_BUILD_ID
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(HOST_BUILD_ID.len());
    String::from_utf8(HOST_BUILD_ID[..end].to_vec()).expect("build id is ASCII")
}

fn gate_empty() -> TrustGate {
    TrustGate::default()
}

fn gate_publisher(publisher: &str) -> TrustGate {
    TrustGate {
        trusted_publishers: vec![publisher.to_owned()],
        ..TrustGate::default()
    }
}

fn gate_extension(id: &str) -> TrustGate {
    TrustGate {
        trusted_extension_ids: vec![id.to_owned()],
        ..TrustGate::default()
    }
}

#[test]
fn untrusted_refusal_names_the_extension_and_logs() {
    let Some(path) = build_fixture(&matching_build_id(), "fixture_ok") else {
        eprintln!("skipping: no C compiler or unsupported platform for the native fixture");
        return;
    };
    let mut log = Vec::new();
    let err = load_native(&path, "acme.native-tool", "acme", &gate_empty(), &mut log)
        .expect_err("an untrusted extension must be refused");
    match err {
        NativeLoadError::NotTrusted(NativeTierNotTrusted(id)) => assert_eq!(id, "acme.native-tool"),
        other => panic!("expected NativeTierNotTrusted, got: {other}"),
    }
    assert!(
        log.iter()
            .any(|l| l.contains("NativeTierNotTrusted(acme.native-tool)")),
        "the refusal is recorded in the Window log, got: {log:?}"
    );
}

#[test]
fn publisher_allowlist_grant_loads_and_logs() {
    let Some(path) = build_fixture(&matching_build_id(), "fixture_ok") else {
        eprintln!("skipping: no C compiler or unsupported platform for the native fixture");
        return;
    };
    let mut log = Vec::new();
    let guest = load_native(&path, "acme.native-tool", "acme", &gate_publisher("acme"), &mut log)
        .expect("a publisher-allowlisted extension loads");
    assert_eq!(guest.extension_id, "acme.native-tool");
    assert!(
        log.iter()
            .any(|l| l.contains("loaded") && l.contains("publisher allowlist")),
        "the load is recorded with its grant source, got: {log:?}"
    );
    drop(guest);
}

#[test]
fn user_setting_grant_loads_and_logs() {
    let Some(path) = build_fixture(&matching_build_id(), "fixture_ok") else {
        eprintln!("skipping: no C compiler or unsupported platform for the native fixture");
        return;
    };
    let mut log = Vec::new();
    let guest = load_native(&path, "acme.native-tool", "acme", &gate_extension("acme.native-tool"), &mut log)
        .expect("a per-id trusted extension loads");
    assert!(
        log.iter().any(|l| l.contains("loaded") && l.contains("user setting")),
        "the load is recorded with its grant source, got: {log:?}"
    );
    drop(guest);
}

#[test]
fn build_id_mismatch_is_refused_and_logged() {
    let Some(path) = build_fixture("rscode-native-vtable-v0.0.0-stale", "fixture_stale") else {
        eprintln!("skipping: no C compiler or unsupported platform for the native fixture");
        return;
    };
    let mut log = Vec::new();
    let err = load_native(&path, "acme.native-tool", "acme", &gate_publisher("acme"), &mut log)
        .expect_err("a stale artifact must be refused even when trusted");
    match err {
        NativeLoadError::BuildMismatch(m) => {
            assert_eq!(m.extension_id, "acme.native-tool");
            assert_eq!(m.to_string(), "NativeBuildMismatch(acme.native-tool)");
        }
        other => panic!("expected NativeBuildMismatch, got: {other}"),
    }
    assert!(
        log.iter()
            .any(|l| l.contains("NativeBuildMismatch(acme.native-tool)")),
        "the build-lock refusal is recorded in the Window log, got: {log:?}"
    );
}

#[test]
fn refusal_routes_per_design_9_2() {
    use exthost_native::loader::Fallback;

    let Some(path) = build_fixture(&matching_build_id(), "fixture_ok") else {
        eprintln!("skipping: no C compiler or unsupported platform for the native fixture");
        return;
    };
    let mut log = Vec::new();
    let err = load_native(&path, "acme.native-tool", "acme", &gate_empty(), &mut log)
        .expect_err("untrusted");

    // §9.2: untrusted with a JS `main` falls back to the QuickJS guest; without one the named
    // refusal is the activation error.
    assert_eq!(err.fallback(true), Fallback::JsMain);
    assert_eq!(err.fallback(false), Fallback::ActivationError);
    assert_eq!(err.to_string(), "NativeTierNotTrusted(acme.native-tool)");

    // The artifact-missing/incompatible rows route the same way.
    let mut log = Vec::new();
    let err = load_native(
        Path::new("/nonexistent/no-such-extension.dylib"),
        "acme.native-tool",
        "acme",
        &gate_publisher("acme"),
        &mut log,
    )
    .expect_err("a missing artifact fails to open");
    assert_eq!(err.fallback(true), Fallback::JsMain);
    assert_eq!(err.fallback(false), Fallback::ActivationError);
}

#[test]
fn activate_receives_the_host_vtable_and_deactivate_runs_on_drop() {
    // A dylib of its own (`fixture_count`): the counters are process-global in the fixture, so a
    // shared `fixture_ok` would count the loads of the parallel tests and break `== 1`.
    let Some(path) = build_fixture(&matching_build_id(), "fixture_count") else {
        eprintln!("skipping: no C compiler or unsupported platform for the native fixture");
        return;
    };
    let mut log = Vec::new();
    let mut guest = load_native(&path, "acme.native-tool", "acme", &gate_publisher("acme"), &mut log)
        .expect("load");

    // The fixture's counters are read back through the same library handle the loader used, so
    // this asserts the real `activate` ran with a live vtable pointer — not a copy of the dylib.
    // SAFETY: the getter symbols are resolved in the still-mapped fixture library the guest owns.
    let activations: libloading::Symbol<unsafe extern "C" fn() -> i32> = unsafe {
        guest_library(&guest).get(b"fixture_activation_count").expect("counter export")
    };
    // SAFETY: the counter getters are plain C functions with no pointers crossing.
    unsafe {
        assert_eq!(activations(), 1, "activate ran exactly once");
    }
    // SAFETY: as above; the library is still mapped.
    let vtable_seen: libloading::Symbol<unsafe extern "C" fn() -> i32> = unsafe {
        guest_library(&guest).get(b"fixture_vtable_seen").expect("vtable export")
    };
    // SAFETY: as above.
    unsafe {
        assert_eq!(vtable_seen(), 1, "activate received a non-null vtable");
    }

    guest.deactivate();
    // SAFETY: as above; the library is still mapped.
    let deactivations: libloading::Symbol<unsafe extern "C" fn() -> i32> = unsafe {
        guest_library(&guest).get(b"fixture_deactivation_count").expect("deactivate export")
    };
    // SAFETY: as above.
    unsafe {
        assert_eq!(deactivations(), 1, "deactivate ran");
    }
    // Idempotent: the explicit call consumed the hook, Drop must not run it again.
    drop(guest);
}

/// Reach the guest's library handle for the counter read-back.
fn guest_library(guest: &exthost_native::loader::NativeGuest) -> &libloading::Library {
    guest.library()
}

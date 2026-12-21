//! Task 38's acceptance: the scaffolded hybrid extension's WASM artifact activates in the
//! embedder (SC-004 shape, P3 scenario). The test scaffolds a fresh extension into a temp
//! directory, builds the WASM component, and drives it through `exthost_wasm`'s runtime exactly
//! as the host will: instantiate, `activate` → `Ok`, `deactivate`.

use std::sync::Arc;

use exthost_wasm::capability::CapabilitySet;
use exthost_wasm::embedder::{GuestBudget, HostServices, SpawnSink, WasmEngine, WasmGuest};

struct NoopSpawn;
impl SpawnSink for NoopSpawn {
    fn spawn(&self, _extension_id: &str, _program: &str, _args: &[String], _cwd: Option<&str>) -> std::io::Result<u32> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "not implemented"))
    }
    fn kill(&self, _pid: u32) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "not implemented"))
    }
}

struct NoopServices;
impl HostServices for NoopServices {}

/// Scaffold + build the extension, returning the path to the WASM artifact.
fn scaffold_and_build(dir: &std::path::Path) -> std::path::PathBuf {
    let tool = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../port/tools/extensions/scaffold-rust-ext");
    let output = std::process::Command::new("bash")
        .arg(tool)
        .arg(dir)
        .arg("acme")
        .arg("hello-rust")
        .arg("Hello Rust")
        .output()
        .expect("scaffold tool runs");
    assert!(
        output.status.success(),
        "scaffold failed: {}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    let status = std::process::Command::new("cargo")
        .arg("build")
        .arg("--target")
        .arg("wasm32-wasip2")
        .arg("--release")
        .current_dir(dir)
        .status()
        .expect("cargo build runs");
    assert!(status.success(), "wasm build failed: {status}");

    dir.join("target/wasm32-wasip2/release/hello_rust.wasm")
}

/// P3: from scaffold to activation in one sitting — the generated WASM component instantiates
/// and activates with no declared capabilities, and the host runtime survives it.
#[test]
fn scaffolded_extension_activates() {
    let dir = std::env::temp_dir().join("rscode_scaffold_test");
    let _ = std::fs::remove_dir_all(&dir);

    let wasm = scaffold_and_build(&dir);
    assert!(wasm.exists(), "no wasm artifact at {}", wasm.display());

    let bytes = std::fs::read(&wasm).unwrap();
    let engine = WasmEngine::new().unwrap();
    // The scaffolded manifest declares the capabilities the WIT event surface structurally
    // imports; the activation must use the same set the manifest declares.
    let capabilities = CapabilitySet::from_manifest(&["webview".to_owned()]).unwrap();
    let (guest, handle) = WasmGuest::activate(
        &engine,
        &bytes,
        "acme.hello-rust",
        capabilities,
        GuestBudget::default(),
        Arc::new(NoopSpawn),
        Arc::new(NoopServices),
    )
    .expect("scaffolded component activates");
    drop(guest);
    drop(handle);
}

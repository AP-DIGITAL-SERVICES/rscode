//! Task 37's acceptance: one extension source compiles to both tiers. The test builds the SDK
//! doc example as a `wasm32-wasip2` component and as a native `cdylib`, and asserts each
//! artifact carries its tier's entry point: the WIT `activate` export in the component, the
//! `rscode_extension_v1` descriptor getter in the dylib.
//!
//! The two builds run against a scratch fixture crate under `CARGO_TARGET_TMPDIR` so the outer
//! test build never locks against them (the same pattern as the N-API fixture).

use std::path::PathBuf;
use std::process::Command;

/// Write the one-source extension crate into `dir`: the SDK as its only dependency, the
/// `cdylib` crate type for the native tier, and the doc example as its source.
fn write_fixture(dir: &std::path::Path) {
    let manifest = dir.join("Cargo.toml");
    let src_dir = dir.join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let sdk = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    std::fs::write(
        &manifest,
        format!(
            r#"[package]
name = "hello_ext"
version = "0.1.0"
edition = "2024"
publish = false

[workspace]

[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
rscode_sdk = {{ path = "{}" }}
"#,
            sdk.display()
        ),
    )
    .unwrap();
    std::fs::write(
        src_dir.join("lib.rs"),
        r#"//! One extension source for both tiers (rust-exthost task 37).

use rscode_sdk::{register, ActivationResult, Extension};

#[derive(Default)]
struct Hello;

impl Extension for Hello {
    fn activate(&mut self) -> ActivationResult {
        Ok(())
    }
}

register!(Hello);
"#,
    )
    .unwrap();
}

/// Run `cargo build` in `dir` for `target`, returning the artifact directory.
fn build(dir: &std::path::Path, target: Option<&str>) -> PathBuf {
    let target_dir = dir.join("target");
    let mut cmd = Command::new("cargo");
    cmd.arg("build")
        .arg("--target-dir")
        .arg(&target_dir)
        .current_dir(dir)
        .env("CARGO_NET_OFFLINE", "true");
    if let Some(target) = target {
        cmd.arg("--target").arg(target);
    }
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "build for {target:?} failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    match target {
        Some(t) => target_dir.join(t).join("debug"),
        None => target_dir.join("debug"),
    }
}

#[test]
fn one_source_builds_both_tiers() {
    let dir = std::env::temp_dir().join("rscode_sdk_dual_fixture");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    write_fixture(&dir);

    // WASM tier: the component exports the world's `activate`.
    let wasm_debug = build(&dir, Some("wasm32-wasip2"));
    let component = wasm_debug.join("hello_ext.wasm");
    assert!(component.exists(), "component artifact at {component:?}");
    let bytes = std::fs::read(&component).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        bytes.windows(b"activate".len()).any(|w| w == b"activate"),
        "the component carries the world's activate export"
    );
    drop(text);

    // Native tier: the cdylib exports the rscode_extension_v1 descriptor getter.
    let native_debug = build(&dir, None);
    let dylib = ["dylib", "so", "dll"]
        .iter()
        .map(|ext| native_debug.join(format!("libhello_ext.{ext}")))
        .chain(std::iter::once(native_debug.join("hello_ext.dll")))
        .find(|p| p.exists())
        .unwrap_or_else(|| panic!("no native cdylib under {native_debug:?}"));
    let bytes = std::fs::read(&dylib).unwrap();
    assert!(
        bytes.windows(b"rscode_extension_v1".len()).any(|w| w == b"rscode_extension_v1"),
        "the native artifact exports the descriptor getter"
    );
}

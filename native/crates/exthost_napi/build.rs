//! Build script for the N-API shim crate.
//!
//! On macOS the host executable must export the shim's `napi_*` symbols so a `.node` bundle's
//! undefined references bind from the host's global scope at dlopen time (design §7.3). The linker
//! dead-strips unreferenced symbols from the final image, and nothing in a host/test binary
//! references the shim through Rust, so this build script force-references every symbol the crate
//! exports (`-Wl,-u,_<sym>`) to keep it in the image's global symbol table. That is the `SUPPORTED`
//! table plus the `DEFERRED` stubs: a deferred symbol must also survive stripping, or a
//! dyn-symbols addon (napi-rs) resolves nothing and reports a missing symbol instead of the
//! FR-006 `NapiSymbolNotImplemented("<name>")` the stub returns. The list is parsed from the
//! authoritative tables in `src/exports.rs` so the export surface can never drift from the
//! conformance contract.

use std::fs;

fn main() {
    println!("cargo::rerun-if-changed=src/exports.rs");

    let exports = fs::read_to_string("src/exports.rs").expect("read src/exports.rs");
    let mut all = Vec::new();
    for table in ["SUPPORTED", "DEFERRED"] {
        let names = parse_table(&exports, table);
        assert!(!names.is_empty(), "parsed no symbols from {table}; the export surface would be dead-stripped");
        all.extend(names);
    }

    // Advertise the surface through the `links` key so every crate embedding the shim can
    // force-reference it in its own binaries (DEP_NAPI_SYMBOLS_SYMBOLS). This script's own
    // `cargo::rustc-link-arg` lines still cover this package's targets (the cdylib, its tests).
    println!("cargo::metadata=symbols={}", all.join(","));

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        // Linux uses `-Wl,--export-dynamic` on the host executable (design §7.3).
        return;
    }
    for name in &all {
        println!("cargo::rustc-link-arg=-Wl,-u,_{name}");
    }
}

/// Extract the quoted symbol names of the `pub const <table>: &[&str] = [ ... ]` block.
fn parse_table(source: &str, table: &str) -> Vec<String> {
    let start = source
        .find(&format!("pub const {table}"))
        .unwrap_or_else(|| panic!("exports.rs has no {table} table"));
    let body = &source[start..];
    // Anchor on the `= &[` that opens the list literal: the type ascription `&[&str]` also
    // contains square brackets, so a bare `find('[')` / `find(']')` would slice inside the type.
    let open = body.find("= &[").expect("table list literal");
    let rest = &body[open + 3..];
    let end = rest.find(']').expect("table terminator");
    rest[..end]
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

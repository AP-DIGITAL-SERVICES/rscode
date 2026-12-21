//! Build script for the runtime crate.
//!
//! The N-API shim's symbols must be visible in this crate's binaries too (design §7.3): the
//! `QjsEngine` plug dlopens addons against the process image, and napi-sys's dyn-symbols table
//! resolves them from `dlopen(NULL)`. `exthost_napi` advertises its export surface through the
//! `links = "napi_symbols"` metadata key `symbols` (a comma-separated list parsed from
//! `src/exports.rs`, the same source its own `build.rs` force-references); this script turns it
//! into the same `-Wl,-u,_<sym>` force-references for every binary this package links, tests
//! included — a `cargo::rustc-link-arg` in the dependency's script would not propagate.

use std::env;

fn main() {
    println!("cargo::rerun-if-env-changed=DEP_NAPI_SYMBOLS_SYMBOLS");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        // Linux uses `-Wl,--export-dynamic` on the host executable (design §7.3).
        return;
    }

    let symbols = env::var("DEP_NAPI_SYMBOLS_SYMBOLS")
        .expect("exthost_napi's build script must advertise its export surface");
    for name in symbols.split(',') {
        assert!(!name.is_empty(), "empty symbol in DEP_NAPI_SYMBOLS_SYMBOLS");
        println!("cargo::rustc-link-arg=-Wl,-u,_{name}");
    }
}

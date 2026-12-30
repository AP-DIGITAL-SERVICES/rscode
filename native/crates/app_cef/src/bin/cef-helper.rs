//! The CEF helper-process binary. The helper apps inside the packaged macOS bundle
//! (`<name> Helper (Renderer).app` and friends) exec this; CEF launches them for its GPU,
//! renderer, plugin and alerts processes. Never run by hand. Built with
//! `cargo build -p app_cef --bin cef-helper --release` and placed into the bundle by
//! `port/tools/macos/package-app`.

fn main() {
    #[cfg(target_os = "macos")]
    app_cef::helper_main();
    #[cfg(not(target_os = "macos"))]
    eprintln!("cef-helper is a macOS-only binary");
}

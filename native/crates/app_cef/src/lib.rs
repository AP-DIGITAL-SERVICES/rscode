//! Browser view backed by Chromium Embedded Framework for the integrated browser tabs.
//!
//! The module is macOS-only. It mirrors the small surface `browser_tabs.rs` needs from a native
//! view: create, place, hide, navigate, focus and a `raw_window_handle`-compatible view pointer.
//! CEF is initialized once per process; the message pump runs on a GPUI foreground task.
//!
//! The spike in `native/cef-spike/src/main.rs` proved each of these pieces; this crate packages
//! them so the `app` crate can use a `Browser` the same way it uses a `Webview`.

#[cfg(target_os = "macos")]
mod cdp;
#[cfg(target_os = "macos")]
mod platform;

#[cfg(target_os = "macos")]
pub use cdp::{CdpBroker, CdpEvent};
#[cfg(target_os = "macos")]
pub use platform::{BrowserEvent, BrowserView, helper_main, initialize, pump, supported};

#[cfg(not(target_os = "macos"))]
/// CEF is not supported outside macOS in this build.
pub fn supported() -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
/// No-op stub on unsupported platforms.
pub fn initialize() {}

#[cfg(not(target_os = "macos"))]
/// No-op stub on unsupported platforms.
pub async fn pump(_cx: &mut gpui::AsyncApp) {}

#[cfg(not(target_os = "macos"))]
/// Placeholder type on unsupported platforms.
pub struct BrowserView;

#[cfg(not(target_os = "macos"))]
/// Placeholder event of the placeholder broker.
pub enum CdpEvent {}

#[cfg(not(target_os = "macos"))]
/// Placeholder broker on unsupported platforms: sessions resolve and immediately report closed,
/// like the webview fallback.
pub struct CdpBroker;

#[cfg(not(target_os = "macos"))]
impl CdpBroker {
    pub fn new() -> Self {
        Self
    }

    pub fn take_receiver(&mut self) -> std::sync::mpsc::Receiver<CdpEvent> {
        std::sync::mpsc::channel().1
    }

    pub fn start_session(&mut self, _session_id: &str, _browser_url: &str, _view_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    pub fn send(&mut self, session_id: &str, _message: serde_json::Value) -> anyhow::Result<()> {
        anyhow::bail!("CDP session {session_id} is closed")
    }

    pub fn close(&mut self, _session_id: &str) {}
}

#[cfg(not(target_os = "macos"))]
impl Default for CdpBroker {
    fn default() -> Self {
        Self::new()
    }
}

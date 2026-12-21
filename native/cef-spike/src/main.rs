//! Spike: embed a Chromium Embedded Framework browser in a GPUI window on macOS.
//!
//! Goals: CEF renders windowed as a child of the GPUI window's native view,
//! the run loops are integrated by pumping `cef::do_message_loop_work` from a
//! GPUI foreground task (external message pump mode), remote debugging on
//! port 9222 works, and closing the window shuts CEF down cleanly.
//!
//! Must run from a `.app` bundle (`bundle.sh` builds it): CEF's
//! `LibraryLoader` resolves the framework at `Contents/Frameworks/`.

use std::{cell::RefCell, rc::Rc};

use cef::{
    api_hash, args::Args, browser_host_create_browser, execute_process, initialize,
    library_loader::LibraryLoader, shutdown, sys, wrap_app, wrap_browser_process_handler,
    wrap_client, wrap_life_span_handler, App, Browser, BrowserProcessHandler, BrowserSettings,
    CefString, Client, CommandLine, ImplApp, ImplBrowserProcessHandler, ImplClient,
    ImplLifeSpanHandler, LifeSpanHandler, Rect, Settings, WindowInfo, WrapApp,
    WrapBrowserProcessHandler, WrapClient, WrapLifeSpanHandler,
};
use cef::ImplCommandLine as _;
use cef::rc::Rc as _;
use gpui::{
    div, px, App as GpuiApp, AppContext, Application, AsyncApp, Bounds, Context, IntoElement,
    ParentElement, Render, Styled, Window, WindowBounds, WindowOptions,
};
use gpui_platform_macos::MacPlatform;

// ---------------------------------------------------------------------------
// Cross-phase bridge (all on the main thread: CEF's external-pump UI thread
// is the thread that called `cef::initialize`, which is the main thread).
// ---------------------------------------------------------------------------

thread_local! {
    /// The client built in `on_context_initialized`, stashed so the GPUI
    /// setup closure can create the browser with it.
    static CEF_CLIENT: RefCell<Option<Client>> = const { RefCell::new(None) };
    /// Set by `on_before_close`; the main thread polls it to call `shutdown`.
    static BROWSER_CLOSED: RefCell<bool> = const { RefCell::new(false) };
}

// ---------------------------------------------------------------------------
// CEF handlers
// ---------------------------------------------------------------------------

wrap_app! {
    struct SpikeApp;

    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(SpikeBrowserProcessHandler::new(RefCell::new(None)))
        }

        /// Run single-process without a GPU process so the spike needs no
        /// CEF helper apps on macOS. (Proper helper-app packaging is WI3.)
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            if let Some(cmd) = command_line {
                cmd.append_switch(Some(&"single-process".into()));
                cmd.append_switch(Some(&"disable-gpu".into()));
            }
        }
    }
}

wrap_browser_process_handler! {
    struct SpikeBrowserProcessHandler {
        client: RefCell<Option<Client>>,
    }

    impl BrowserProcessHandler {
        /// Runs on the browser process UI thread once CEF is up. Build the
        /// shared client and stash it so the main thread can create the
        /// browser once the GPUI window's native view exists.
        fn on_context_initialized(&self) {
            let client = SpikeClient::new();
            *self.client.borrow_mut() = Some(client.clone());
            CEF_CLIENT.with(|c| *c.borrow_mut() = Some(client));
        }

        /// CEF's external-pump hook. We pump on a fixed cadence from GPUI
        /// instead of honoring `delay_ms`, which is fine for a spike.
        fn on_schedule_message_pump_work(&self, _delay_ms: i64) {}

        /// The client `on_context_initialized` built, handed to
        /// `create_browser` on the main thread.
        fn default_client(&self) -> Option<Client> {
            self.client.borrow().clone()
        }
    }
}

wrap_client! {
    struct SpikeClient;

    impl Client {
        fn life_span_handler(&self) -> Option<cef::LifeSpanHandler> {
            Some(SpikeLifeSpanHandler::new())
        }
    }
}

wrap_life_span_handler! {
    struct SpikeLifeSpanHandler;

    impl LifeSpanHandler {
        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            // The last browser is gone; tell the main thread to shut CEF down.
            BROWSER_CLOSED.with(|closed| *closed.borrow_mut() = true);
        }
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn main() {
    // Load the CEF framework first. `use_helper: false` means subprocesses
    // re-exec this same binary (handled by the `execute_process` call below).
    let loader = LibraryLoader::new(&std::env::current_exe().unwrap(), false);
    assert!(loader.load(), "failed to load CEF framework");

    // Initialize the CEF API version (required before any other CEF call).
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    // Subprocesses (renderer, GPU, …) re-exec this binary; hand them to CEF
    // before touching anything GPUI-related.
    let args = Args::new();
    if execute_process(Some(args.as_main_args()), None, std::ptr::null_mut()) >= 0 {
        std::process::exit(0);
    }

    let mut app = SpikeApp::new();

    let settings = Settings {
        no_sandbox: 1,
        multi_threaded_message_loop: 0,
        external_message_pump: 1,
        remote_debugging_port: 9222,
        ..Default::default()
    };

    assert_eq!(
        initialize(
            Some(args.as_main_args()),
            Some(&settings),
            Some(&mut app),
            std::ptr::null_mut(),
        ),
        1,
        "cef::initialize failed",
    );

    run_gpui();
}

// ---------------------------------------------------------------------------
// GPUI side
// ---------------------------------------------------------------------------

fn run_gpui() {
    Application::with_platform(Rc::new(MacPlatform::new(false))).run(|cx: &mut GpuiApp| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    gpui::size(px(1024.0), px(768.0)),
                    cx,
                ))),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|_| SpikeView);

                // CEF's `on_context_initialized` runs during `cef::initialize`
                // on this thread, so the client is already stashed.
                if let Some(parent) = native_view_ptr(window) {
                    if let Some(client) = CEF_CLIENT.with(|c| c.borrow_mut().take()) {
                        create_browser(client, parent);
                    }
                }

                // Pump CEF on a fixed cadence from the foreground.
                cx.spawn(async move |cx| pump_cef(cx).await).detach();

                // When the browser closes, shut CEF down and quit.
                cx.spawn(async move |cx| watch_close(cx).await).detach();

                view
            },
        )
        .detach();
        cx.activate(true);
    });
}

/// Create the browser as a child NSView of the GPUI window's content view.
fn create_browser(mut client: Client, parent: *mut std::ffi::c_void) {
    let window_info = WindowInfo::default().set_as_child(
        parent,
        &Rect {
            x: 0,
            y: 0,
            width: 1024,
            height: 768,
        },
    );

    let url = CefString::from("https://example.com");
    browser_host_create_browser(
        Some(&window_info),
        Some(&mut client),
        Some(&url),
        Some(&BrowserSettings::default()),
        None,
        None,
    );
}

/// Extract the `NSView*` backing the GPUI window via raw-window-handle.
fn native_view_ptr(window: &Window) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::AppKit(h) => Some(h.ns_view.as_ptr()),
        _ => None,
    }
}

/// Drive `cef::do_message_loop_work` at ~33 Hz on the main thread.
async fn pump_cef(cx: &mut AsyncApp) {
    loop {
        cx.update(|_| cef::do_message_loop_work());
        cx.background_executor()
            .timer(std::time::Duration::from_millis(30))
            .await;
    }
}

/// Poll the closed flag; when the browser is gone, shut CEF down and quit.
async fn watch_close(cx: &mut AsyncApp) {
    loop {
        let closed = BROWSER_CLOSED.with(|c| *c.borrow());
        if closed {
            cx.update(|cx| {
                shutdown();
                cx.quit();
            });
            break;
        }
        cx.background_executor()
            .timer(std::time::Duration::from_millis(30))
            .await;
    }
}

// ---------------------------------------------------------------------------
// View
// ---------------------------------------------------------------------------

struct SpikeView;

impl Render for SpikeView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // The CEF browser NSView is a native child layered on top of this;
        // the text is a fallback label while it loads.
        div().size_full().child("CEF spike — loading https://example.com …")
    }
}

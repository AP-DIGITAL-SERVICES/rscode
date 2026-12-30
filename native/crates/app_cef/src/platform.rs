//! macOS implementation of the CEF browser view.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use cef::{
    api_hash, args::Args, browser_host_create_browser_sync, execute_process, initialize as cef_initialize,
    library_loader::LibraryLoader, sys, wrap_app, wrap_browser_process_handler,
    wrap_client, wrap_display_handler, wrap_life_span_handler, wrap_load_handler, App, Browser, BrowserProcessHandler,
    BrowserSettings, CefString, CefStringList, Client, CommandLine, DisplayHandler, Frame,
    ImplApp, ImplBrowser, ImplBrowserProcessHandler, ImplBrowserHost, ImplClient, ImplDisplayHandler,
    ImplFrame, ImplLifeSpanHandler, ImplLoadHandler, LifeSpanHandler, LoadHandler, Rect, Settings, WindowInfo,
    WrapApp, WrapBrowserProcessHandler, WrapClient, WrapDisplayHandler, WrapLifeSpanHandler, WrapLoadHandler,
};
use cef::ImplCommandLine as _;
use cef::rc::Rc as _;
use gpui::{Bounds, NativeView, Pixels, Window};
use objc2::Message as _;
use objc2::rc::Retained;
use objc2_app_kit::NSView;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ptr::NonNull;

thread_local! {
    /// The client built in `on_context_initialized`, stashed so the workbench can create browsers.
    static CEF_CLIENT: RefCell<Option<Client>> = const { RefCell::new(None) };
    /// Count of open browsers; when it reaches zero, CEF can shut down.
    static OPEN_BROWSERS: RefCell<u32> = const { RefCell::new(0) };
    /// Set to true once CEF is initialized.
    static INITIALIZED: RefCell<bool> = const { RefCell::new(false) };
    /// Per-browser event callbacks, keyed by CEF browser identifier.
    static EVENT_CALLBACKS: RefCell<HashMap<i32, std::rc::Rc<dyn Fn(BrowserEvent)>>> = RefCell::new(HashMap::new());
}

static INIT_ONCE: OnceLock<()> = OnceLock::new();

wrap_app! {
    struct BrowserApp;

    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(BrowserProcessHandlerImpl::new(RefCell::new(None)))
        }

        /// A raw dev or test binary has no helper apps next to it, so CEF runs single-process
        /// there; the packaged bundle ships helper apps (`port/tools/macos/package-app`, WI3) and
        /// keeps the normal multi-process model. The GPU process stays disabled in both.
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            let Some(cmd) = command_line else { return };
            cmd.append_switch(Some(&"disable-gpu".into()));
            // macOS keeps Chromium's cookie/storage encryption key ("<App> Safe Storage") in the login
            // keychain, and the keychain ACL that avoids the unlock prompt is matched by code signature:
            // an unsigned (or per-build re-signed) app never matches it, so macOS asks to unlock the
            // keychain on every launch. The integrated browser is local-content only (workspace documents
            // and `file://` pages) and needs no OS-backed credential store, so use Chromium's mock
            // keychain: OSCrypt never reads or writes the login keychain and the prompt never appears.
            #[cfg(target_os = "macos")]
            cmd.append_switch(Some(&"use-mock-keychain".into()));
            // The integrated browser is local-content only: tabs are workspace documents and
            // `file://` pages. CEF's default blocks file access from the renderer, which kills
            // the process when a test page navigates to `file://<workspace>/index.html` (the
            // upstream browser view allows this via Electron's `webSecurity` configuration).
            cmd.append_switch_with_value(Some(&"allow-file-access-from-files".into()), Some(&"true".into()));
            cmd.append_switch_with_value(Some(&"allow-universal-access-from-files".into()), Some(&"true".into()));
            let in_bundle = std::env::current_exe()
                .map(|exe| exe.ancestors().any(|p| p.extension().is_some_and(|e| e == "app")))
                .unwrap_or(false);
            if !in_bundle {
                cmd.append_switch(Some(&"single-process".into()));
            }
        }
    }
}

wrap_browser_process_handler! {
    struct BrowserProcessHandlerImpl {
        client: RefCell<Option<Client>>,
    }

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            let client = BrowserClient::new(std::rc::Rc::new(|id, event| {
                EVENT_CALLBACKS.with(|callbacks| {
                    if let Some(callback) = callbacks.borrow().get(&id) {
                        callback(event);
                    }
                });
            }));
            *self.client.borrow_mut() = Some(client.clone());
            CEF_CLIENT.with(|c| *c.borrow_mut() = Some(client));
        }

        /// CEF's external-pump hook. The port pumps on a fixed cadence from GPUI instead.
        fn on_schedule_message_pump_work(&self, _delay_ms: i64) {}

        fn default_client(&self) -> Option<Client> {
            self.client.borrow().clone()
        }
    }
}

wrap_client! {
    struct BrowserClient {
        event_handler: std::rc::Rc<dyn Fn(i32, BrowserEvent)>,
    }

    impl Client {
        fn life_span_handler(&self) -> Option<cef::LifeSpanHandler> {
            Some(BrowserLifeSpanHandler::new())
        }

        fn display_handler(&self) -> Option<cef::DisplayHandler> {
            Some(BrowserDisplayHandler::new(self.event_handler.clone()))
        }

        fn load_handler(&self) -> Option<cef::LoadHandler> {
            Some(BrowserLoadHandler::new(self.event_handler.clone()))
        }
    }
}

wrap_life_span_handler! {
    struct BrowserLifeSpanHandler;

    impl LifeSpanHandler {
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                OPEN_BROWSERS.with(|count| *count.borrow_mut() += 1);
                // The synchronous creation path used by BrowserView::new already owns the Browser,
                // but population counts still come through here on some CEF builds.
                let _ = browser.identifier();
            }
        }

        fn do_close(&self, browser: Option<&mut Browser>) -> ::std::os::raw::c_int {
            // cef_life_span_handler_t.do_close: returning true skips CEF's default `performClose:`
            // of the NSWindow owning the browser view (CloseHostWindow) — that window is the whole
            // workbench, and a tab closed by CDP `Target.closeTarget` or by the editor must not take
            // it down. The close still has to complete (the do_close contract): removing the
            // browser's host view from the hierarchy tears it down, which CEF reports as
            // WindowDestroyed → DestroyBrowser, firing on_before_close and the DevTools
            // targetDestroyed/detachedFromTarget pair.
            if let Some(host) = browser.and_then(|browser| browser.host()) {
                let handle = host.window_handle();
                if !handle.is_null() {
                    // SAFETY: same as `place`/`hide` — the window handle is the CEF browser's NSView,
                    // touched on the UI thread do_close is called on.
                    let view: &NSView = unsafe { &*(handle as *mut NSView) };
                    view.removeFromSuperview();
                }
            }
            1
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                EVENT_CALLBACKS.with(|callbacks| callbacks.borrow_mut().remove(&browser.identifier()));
            }
            OPEN_BROWSERS.with(|count| {
                let mut count = count.borrow_mut();
                *count = count.saturating_sub(1);
            });
        }
    }
}

wrap_display_handler! {
    struct BrowserDisplayHandler {
        event_handler: std::rc::Rc<dyn Fn(i32, BrowserEvent)>,
    }

    impl DisplayHandler {
        fn on_address_change(&self, browser: Option<&mut Browser>, _frame: Option<&mut Frame>, url: Option<&CefString>) {
            let Some(browser) = browser else { return };
            let id = browser.identifier();
            let url = url.map(|u| u.to_string()).unwrap_or_default();
            (self.event_handler)(id, BrowserEvent::Address { url });
        }

        fn on_title_change(&self, browser: Option<&mut Browser>, title: Option<&CefString>) {
            let Some(browser) = browser else { return };
            let id = browser.identifier();
            let title = title.map(|t| t.to_string()).unwrap_or_default();
            (self.event_handler)(id, BrowserEvent::Title { title });
        }

        fn on_favicon_urlchange(&self, browser: Option<&mut Browser>, icon_urls: Option<&mut CefStringList>) {
            let Some(browser) = browser else { return };
            let id = browser.identifier();
            let favicon = icon_urls.and_then(|urls| {
                let taken = std::mem::take(urls);
                taken.into_iter().next()
            });
            (self.event_handler)(id, BrowserEvent::Favicon { favicon });
        }
    }
}

wrap_load_handler! {
    struct BrowserLoadHandler {
        event_handler: std::rc::Rc<dyn Fn(i32, BrowserEvent)>,
    }

    impl LoadHandler {
        // browserNavigationFeatures.ts: a load's `canGoBack`/`canGoForward` enable the address bar's Back and
        // Forward; reported as the load finishes (CefLoadHandler::OnLoadingStateChange) alongside the navigation's
        // `did-navigate` URL, as upstream's browserViewWorkbenchService reports both together.
        fn on_loading_state_change(&self, browser: Option<&mut Browser>, _is_loading: ::std::os::raw::c_int, can_go_back: ::std::os::raw::c_int, can_go_forward: ::std::os::raw::c_int) {
            let Some(browser) = browser else { return };
            let id = browser.identifier();
            (self.event_handler)(id, BrowserEvent::History { can_go_back: can_go_back != 0, can_go_forward: can_go_forward != 0 });
        }
    }
}

/// One CEF callback. Keeping its kind and payload together prevents an empty title or a history update from being
/// mistaken for an empty address: only `Address` changes the address bar's URL.
#[derive(Clone, Debug)]
pub enum BrowserEvent {
    Address { url: String },
    Title { title: String },
    Favicon { favicon: Option<String> },
    /// The page's history after a committed navigation (`OnNavigationCommitted`); the address bar enables its Back
    /// and Forward buttons from it.
    History { can_go_back: bool, can_go_forward: bool },
}

/// Initialize CEF once per process. Must be called from the main thread before creating any
/// browser. If CEF cannot be loaded (framework missing), this function returns without panicking
/// so the workbench can fall back to the webview stack.
pub fn initialize() {
    let _ = INIT_ONCE.get_or_init(|| {
        if !try_initialize() {
            return;
        }
        INITIALIZED.with(|i| *i.borrow_mut() = true);
    });
}

/// The directory CEF keeps its installation-wide data in: `<app bundle name>` under the user's Application
/// Support, as Electron's `<AppName>` user data. See the `root_cache_path` setting in `try_initialize`.
fn root_cache_path(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    // `<Name>.app/Contents/MacOS/<exe>` -> `<Name>.app`.
    let bundle = exe.parent()?.parent()?.parent()?;
    if bundle.extension()? != "app" {
        return None;
    }
    let name = bundle.file_stem()?;
    let home = std::env::var_os("HOME")?;
    Some(std::path::PathBuf::from(home).join("Library/Application Support").join(name).join("CEF"))
}

fn try_initialize() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    // LibraryLoader::new unwraps a canonicalize of the framework path; check it first so a raw
    // binary without the packaged framework falls back to the webview stack instead of panicking.
    let framework = exe
        .parent()
        .map(|dir| dir.join("../Frameworks/Chromium Embedded Framework.framework/Chromium Embedded Framework"))
        .filter(|path| path.exists());
    let Some(framework) = framework else {
        return false;
    };
    let loader = LibraryLoader::new(&exe, false);
    if !loader.load() {
        return false;
    }

    // Required before any other CEF call.
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    let args = Args::new();
    let code = execute_process(Some(args.as_main_args()), None, std::ptr::null_mut());
    if code >= 0 {
        std::process::exit(code);
    }

    let mut app = BrowserApp::new();
    // The packaged bundle resolves everything through Contents/Info.plist. A raw dev or test
    // binary is not a bundle, so CEF's bundle-relative lookup finds no resources
    // (`icudtl.dat not found in bundle`); point it at the framework's own Resources.
    let in_bundle = exe.to_string_lossy().contains(".app/");
    let framework_dir = framework.parent().map(std::path::Path::to_path_buf);
    let resources = framework_dir.as_ref().map(|dir| dir.join("Resources"));
    let locales = resources.as_ref().map(|dir| dir.join("locales"));
    let path = |dir: Option<&std::path::PathBuf>| {
        if in_bundle {
            CefString::default()
        } else {
            dir.and_then(|dir| dir.to_str().map(CefString::from))
                .unwrap_or_default()
        }
    };
    let settings = Settings {
        no_sandbox: 1,
        multi_threaded_message_loop: 0,
        external_message_pump: 1,
        remote_debugging_port: 9222,
        // CEF's default `root_cache_path` is one `~/Library/Application Support/CEF/User Data` shared by every
        // CEF app on the machine, and CEF 120+ takes a process singleton lock keyed on it: a second instance
        // (another build, a copy of the app, or a leftover from a previous run) makes this one log "Opening in
        // existing browser session" and defer to it, so its own browser view never appears. A per-app directory
        // derived from the bundle name (as Electron uses `<AppName>`) keeps instances apart.
        root_cache_path: root_cache_path(&exe).map(|path| CefString::from(path.to_string_lossy().as_ref())).unwrap_or_default(),
        framework_dir_path: path(framework_dir.as_ref()),
        resources_dir_path: path(resources.as_ref()),
        locales_dir_path: path(locales.as_ref()),
        ..Default::default()
    };
    let ok = cef_initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        std::ptr::null_mut(),
    ) == 1;
    ok
}

/// Entry point of the `cef-helper` binary. CEF spawns it from the helper apps in the packaged
/// bundle (`<name> Helper (Renderer).app` etc. under Contents/Frameworks); it loads the framework
/// from the main bundle and hands the process to CEF. Never invoked by users.
pub fn helper_main() -> ! {
    let exe = std::env::current_exe().expect("the helper process has an executable path");
    let loader = LibraryLoader::new(&exe, true);
    if !loader.load() {
        eprintln!("cef-helper: framework not found for {}", exe.display());
        std::process::exit(1);
    }
    let args = Args::new();
    let code = execute_process(Some(args.as_main_args()), None, std::ptr::null_mut());
    std::process::exit(code);
}

/// Pump CEF on the main thread. The caller detaches this as a GPUI foreground task.
pub async fn pump(cx: &mut gpui::AsyncApp) {
    if !supported() {
        return;
    }
    loop {
        cx.update(|_| cef::do_message_loop_work());
        cx.background_executor()
            .timer(std::time::Duration::from_millis(30))
            .await;
    }
}

/// Whether CEF initialized successfully and can create browsers.
pub fn supported() -> bool {
    INITIALIZED.with(|i| *i.borrow())
}

/// A CEF browser rendered as a child NSView of a GPUI window.
/// The `Browser` lives behind an `Rc` so the view can be cloned cheaply for a render pass
/// (`BrowserPlace::Cef` in `browser_tabs`): closing on drop belongs to the holder, so only the last
/// reference — the tab's surface — tears the browser down. Closing in the per-render clone's drop
/// destroyed the browser right after its first paint, leaving the tab blank.
pub struct BrowserView {
    holder: std::rc::Rc<BrowserHolder>,
}

struct BrowserHolder {
    browser: Browser,
    /// The GPUI element that composites the browser's `NSView` beneath the window's GPUI content, as
    /// `webview/macos.rs` does: elements painted after it — the browser's address bar — cover it and take input.
    /// `RefCell`: the workbench holds the view behind an `Rc` and reattaches it through `&self` when its editor
    /// body moves windows. `None` while the element is being rebuilt (`reattach`).
    element: RefCell<Option<NativeView>>,
    /// The window `element` shows in: an element only resolves in the window that made it.
    window: RefCell<Option<gpui::AnyWindowHandle>>,
}

impl Clone for BrowserView {
    fn clone(&self) -> Self {
        Self { holder: self.holder.clone() }
    }
}

impl Drop for BrowserHolder {
    fn drop(&mut self) {
        // A closed browser (see `BrowserView::live`): `on_before_close` already dropped its callback
        // and count, and `identifier()` / `close_browser` on an invalid browser are not safe to call.
        if self.browser.is_valid() == 0 {
            return;
        }
        EVENT_CALLBACKS.with(|callbacks| callbacks.borrow_mut().remove(&self.browser.identifier()));
        if let Some(host) = self.browser.host() {
            host.close_browser(0);
        }
    }
}

impl BrowserView {
    /// Create a CEF browser as a child of `window`, filling `bounds`. Returns `None` if CEF is not
    /// available or the window has no AppKit view.
    pub fn new(
        window: &mut Window,
        _cx: &mut ::gpui::App,
        url: &str,
        bounds: Bounds<Pixels>,
        on_event: impl Fn(BrowserEvent) + 'static,
    ) -> Option<Self> {
        if !supported() {
            return None;
        }
        let parent = native_view_ptr(window);
        let client = CEF_CLIENT.with(|c| c.borrow().clone());
        let (Some(parent), Some(client)) = (parent, client) else { return None };
        let rect = rect_from_bounds(bounds);
        let window_info = WindowInfo::default().set_as_child(parent, &rect);
        let url = CefString::from(url);
        let browser = browser_host_create_browser_sync(
            Some(&window_info),
            Some(&mut { client }),
            Some(&url),
            Some(&BrowserSettings::default()),
            None,
            None,
        )?;
        let id = browser.identifier();
        EVENT_CALLBACKS.with(|callbacks| callbacks.borrow_mut().insert(id, std::rc::Rc::new(on_event)));
        let view = BrowserView {
            holder: std::rc::Rc::new(BrowserHolder { browser, element: RefCell::new(None), window: RefCell::new(None) }),
        };
        // The element is built lazily by `reattach` on the first paint (`NativeView::new` needs an active render
        // pass): not here, outside prepaint. A fresh child browser starts hidden in CEF's book; report it shown so
        // it registers with the DevTools agent host even before that first layout pass.
        if let Some(host) = view.holder.browser.host() {
            host.was_hidden(0);
        }
        Some(view)
    }

    /// The GPUI element that shows the browser, for `browser_editor_body`'s `children(element …)`: GPUI places,
    /// shows and z-orders it under the address bar. Mirrors `webview/macos.rs` `native_element`/`reattach`; a no-op
    /// when the browser is already this window's element.
    pub fn reattach(&self, window: &mut Window, cx: &mut ::gpui::App) -> bool {
        let handle = Window::window_handle(window);
        if self.holder.window.borrow().is_some_and(|current| current == handle) && self.holder.element.borrow().is_some() {
            return true;
        }
        if !self.live() {
            return false;
        }
        let Some(host) = self.holder.browser.host() else { return false };
        let native = host.window_handle();
        if native.is_null() {
            return false;
        }
        // SAFETY: CEF's window handle on macOS is the browser's NSView, retained by CEF while the browser is open.
        // This is called on the main thread.
        let view: &NSView = unsafe { &*(native as *mut NSView) };
        let window_handle = Window::window_handle(window);
        // An old frame can still hold an element clone. Drop ours so GPUI detaches the view before re-wrapping it.
        self.holder.element.replace(None);
        // `set_as_child` put the view directly under GPUI's view: a raw child view paints on top of GPUI over the
        // whole window and swallows the address bar's input. Take it out so `NativeView::new` can composite it
        // beneath the chrome instead. CEF retains the view; `NativeView::new` re-adds it under GPUI's control.
        // SAFETY: the view is live (CEF retains it) and this runs on the main thread.
        if unsafe { view.superview() }.is_some() {
            view.removeFromSuperview();
        }
        // SAFETY: CEF retains the view and it has no superview, removed above on the main thread. GPUI controls its
        // frame, visibility and superview until the last clone of the element drops.
        match unsafe { NativeView::new(NonNull::from(view).cast(), window, cx) } {
            Ok(element) => {
                self.holder.element.replace(Some(element));
                self.holder.window.replace(Some(window_handle));
                // A hidden CEF browser pauses rendering and skips the DevTools agent host (see `place`): report it shown.
                if let Some(host) = self.holder.browser.host() {
                    host.was_hidden(0);
                }
                true
            }
            Err(_) => {
                self.holder.window.replace(None);
                false
            }
        }
    }

    /// The element that shows the browser in the window's content, or `None` while it is being rebuilt.
    pub fn element(&self) -> Option<NativeView> {
        self.holder.element.borrow().clone()
    }

    /// Move/resize the browser to `bounds` in window coordinates.
    pub fn place(&self, window: &Window, bounds: Bounds<Pixels>) {
        if !self.live() {
            return;
        }
        let Some(host) = self.holder.browser.host() else { return };
        let handle = host.window_handle();
        if handle.is_null() {
            return;
        }
        // SAFETY: CEF's window handle on macOS is the browser's NSView, retained by CEF while the
        // browser is open. This is called on the main thread.
        let view: &NSView = unsafe { &*(handle as *mut NSView) };
        let parent = gpui_view(window);
        let x = f64::from(f32::from(bounds.origin.x));
        let width = f64::from(f32::from(bounds.size.width));
        let height = f64::from(f32::from(bounds.size.height));
        let top = f64::from(f32::from(bounds.origin.y));
        let y = if parent.isFlipped() { top } else { parent.bounds().size.height - top - height };
        let frame = NSRect::new(NSPoint::new(x, y), NSSize::new(width, height));
        if view.frame() != frame {
            view.setFrame(frame);
        }
        if view.isHidden() {
            view.setHidden(false);
        }
        // CEF tracks visibility itself: a browser told it is hidden pauses rendering and, in CEF
        // 158, hidden browsers are not registered with the DevTools agent host (their page target
        // never shows up in `Target.getTargets`). Child windows inherit the parent's state, and a
        // view created hidden leaves the browser hidden even after `setHidden(false)` on the
        // NSView — the host must be told explicitly (`was_hidden(0)` is CEF's "was shown").
        if let Some(host) = self.holder.browser.host() {
            host.was_hidden(0);
        }
    }

    pub fn hide(&self) {
        if !self.live() {
            return;
        }
        let Some(host) = self.holder.browser.host() else { return };
        let handle = host.window_handle();
        if handle.is_null() {
            return;
        }
        // SAFETY: same as `place`.
        let view: &NSView = unsafe { &*(handle as *mut NSView) };
        view.setHidden(true);
        host.was_hidden(1);
    }

    pub fn focus(&self) {
        if !self.live() {
            return;
        }
        if let Some(host) = self.holder.browser.host() {
            host.set_focus(1);
        }
    }

    pub fn navigate(&self, url: &str) {
        if !self.live() {
            return;
        }
        if let Some(frame) = self.holder.browser.main_frame() {
            frame.load_url(Some(&CefString::from(url)));
        }
    }

    /// browserNavigationFeatures.ts `goBack` / `goForward` / `reload`: the address bar's history buttons.
    pub fn go_back(&self) {
        if self.live() {
            self.holder.browser.go_back();
        }
    }

    pub fn go_forward(&self) {
        if self.live() {
            self.holder.browser.go_forward();
        }
    }

    pub fn reload(&self) {
        if self.live() {
            self.holder.browser.reload();
        }
    }

    /// The CEF browser identifier, used to pair event callbacks with this view.
    pub fn id(&self) -> i32 {
        self.holder.browser.identifier()
    }

    /// Whether the CEF browser is still alive. `CefBrowser::IsValid()` returns false after
    /// `CefLifeSpanHandler::OnBeforeClose` (`on_before_close` below), and CEF frees the browser's
    /// NSView at that point. Every method that reaches for `window_handle()` — `place`, `hide` — must
    /// check this first, or it dereferences the freed view: a tab closed by CDP `Target.closeTarget`
    /// crashed in `NSView::frame` (an AppKit message to a dead object) because a later frame placed
    /// the closed browser.
    fn live(&self) -> bool {
        self.holder.browser.is_valid() != 0
    }
}

fn gpui_view(window: &Window) -> Retained<NSView> {
    let handle = HasWindowHandle::window_handle(window).expect("an open window has a handle");
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { unreachable!("GPUI on macOS has AppKit handles") };
    // SAFETY: GPUI's AppKit handle points at its NSView, alive while the window is.
    let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
    view.retain()
}

fn native_view_ptr(window: &Window) -> Option<*mut std::ffi::c_void> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::AppKit(h) => Some(h.ns_view.as_ptr()),
        _ => None,
    }
}

fn rect_from_bounds(bounds: Bounds<Pixels>) -> Rect {
    Rect {
        x: bounds.origin.x.as_f32() as i32,
        y: bounds.origin.y.as_f32() as i32,
        width: bounds.size.width.as_f32() as i32,
        height: bounds.size.height.as_f32() as i32,
    }
}

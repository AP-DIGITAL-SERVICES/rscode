//! mainThreadBrowsers.ts and browserEditorInput.ts: the proposed `browser` API's browser tabs as editors of a
//! group, each a `Webview` that loads the tab's URL itself instead of an extension's host page (the port's own
//! webview stack, not upstream's WebContentsView — port/notes.md "Integrated browser reopened for cfly.cfactory").

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

/// The address bar's height: the 26px input field plus 6px padding above and below and the 1px bottom border.
/// `browser_editor_body` offsets the browser content by this so the bar overlays the top of the editor.
const BROWSER_CHROME_HEIGHT: f32 = 39.;

/// The page a browser tab with no URL yet shows, instead of a blank `about:blank` (the editor's "guid" tab). A
/// self-contained `data:` document, so it loads without a scheme handler or network. Its `data:text/html` URL is
/// normalized back to the empty new-tab state in `handle_browser_event`, keeping the address bar empty.
const NEW_TAB_HTML: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>New Tab</title><style>
html,body{height:100%;margin:0}body{display:flex;flex-direction:column;align-items:center;justify-content:center;
font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;background:#1e1e1e;color:#cccccc}
h1{font-size:22px;font-weight:600;margin:0 0 8px}p{color:#8b8b8b;font-size:13px;margin:0}
kbd{background:#2d2d2d;border:1px solid #3c3c3c;border-radius:3px;padding:1px 5px;font-size:12px}
</style></head><body><h1>New Tab</h1><p>Type an address or search in the bar above to start browsing.</p></body></html>"#;

/// The `data:` URL `create_browser_surface` loads for a browser tab with no URL yet. The fragment associates CEF's
/// CDP target with this tab even while several empty tabs are open; `handle_browser_event` hides it from the user.
fn new_tab_page_url(id: &str) -> String {
    format!("data:text/html,{}#{id}", encode_query_component(NEW_TAB_HTML))
}

#[cfg(target_os = "macos")]
use futures::StreamExt as _;
#[cfg(target_os = "macos")]
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::{Bounds, Context, Div, Pixels, Window, canvas, div, prelude::*, px};
use serde_json::{Value, json};

use super::Workbench;
use super::browser_uri;
use super::input_box_view::InputId;
use crate::commands::Outcome;
use crate::editor::{OpenEditor, TextDocument};
use crate::webview::{self, Webview};

#[cfg(target_os = "macos")]
use app_cef::BrowserView as CefBrowserView;

/// browserEditorInput.ts `BrowserViewEditorId`.
pub(super) const BROWSER_EDITOR_ID: &str = "workbench.editor.browser";
/// browserEditorInput.ts `BrowserEditorInput.DEFAULT_LABEL`.
const DEFAULT_LABEL: &str = "Browser";
/// browserEditorInput.ts `MAX_TITLE_LENGTH`.
const MAX_TITLE_LENGTH: usize = 30;

pub struct BrowserTabs {
    pub(super) tabs: Vec<BrowserTab>,
    /// The active browser tab's id last reported (`_syncActiveBrowserTab` fires only on a change).
    pub(super) last_active: Option<String>,
    /// The channel CEF display handlers post on, read on the window's executor like the webview bridge's.
    #[cfg(target_os = "macos")]
    cef_events: Option<UnboundedSender<(String, app_cef::BrowserEvent)>>,
    /// The CDP sessions' broker (`$startCDPSession`/`$sendCDPMessage`); lazily made on the first session.
    #[cfg(target_os = "macos")]
    cdp: Option<app_cef::CdpBroker>,
    /// The address bar of the shown browser editor (browserUrlBarWidget.ts' URL input): its text, caret and focus.
    /// The input shows the tab's URL; Enter navigates the tab (see `browser_editor_address`).
    pub(super) address_input: crate::input_box::InputBox,
    pub(super) address_view: super::input_box_view::InputView,
    pub(super) address_focus: gpui::FocusHandle,
    /// The tab whose address bar is drawn (the visible browser editor); `None` when no browser editor is active.
    pub(super) address_tab: Option<String>,
    /// The URL last seeded into the address input for `address_tab`. The input resets only when the tab or the URL it
    /// navigated to changes — never because the bar lost focus or the user typed over it (browserUrlBarWidget keeps the
    /// input's text until Enter or a real navigation).
    pub(super) address_seeded: Option<String>,
}

impl BrowserTabs {
    pub(super) fn new(cx: &mut gpui::App) -> Self {
        Self {
            tabs: Vec::new(),
            last_active: None,
            #[cfg(target_os = "macos")]
            cef_events: None,
            #[cfg(target_os = "macos")]
            cdp: None,
            address_input: crate::input_box::InputBox::default(),
            address_view: super::input_box_view::InputView::default(),
            address_focus: cx.focus_handle().tab_stop(true),
            address_tab: None,
            address_seeded: None,
        }
    }
}

pub(super) struct BrowserTab {
    /// `BrowserEditorInput._id`, the uuid of the `vscode-browser:/<id>` resource.
    pub(super) id: String,
    /// The tab's page; `about:blank` until the webview's bridge reports a navigation (`did-navigate`).
    pub(super) url: String,
    /// The page's `<title>` (`did-navigate`); empty until the first load reports it.
    pub(super) title: String,
    /// The page's favicon URL (`did-navigate`); the facade falls back to the globe ThemeIcon without one.
    pub(super) favicon: Option<String>,
    /// Created when the editor first shows; released when it hides.
    pub(super) surface: Option<BrowserSurface>,
    /// Where the webview was placed last, in window coordinates.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Hidden under a menu, quick input or the modal part: the body stops placing (and so showing) the webview.
    covered: bool,
    /// `sync_browser_tabs` sent `$onDidOpenBrowserTab` for the tab.
    announced: bool,
    /// browserNavigationFeatures.ts: the page's `canGoBack`/`canGoForward`, enable the address bar's Back/Forward.
    pub(super) can_go_back: bool,
    pub(super) can_go_forward: bool,
}

pub(super) enum BrowserSurface {
    Webview(Webview),
    #[cfg(target_os = "macos")]
    Cef(CefBrowserView),
}

impl BrowserSurface {
    fn hide(&self) {
        match self {
            BrowserSurface::Webview(webview) => webview.hide(),
            #[cfg(target_os = "macos")]
            BrowserSurface::Cef(browser) => browser.hide(),
        }
    }

    fn focus(&mut self) {
        match self {
            BrowserSurface::Webview(webview) => webview.focus(),
            #[cfg(target_os = "macos")]
            BrowserSurface::Cef(browser) => browser.focus(),
        }
    }

    fn focus_handle(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        match self {
            BrowserSurface::Webview(webview) => webview.focus_handle(cx),
            #[cfg(target_os = "macos")]
            BrowserSurface::Cef(_) => None,
        }
    }

    fn element(&self) -> Option<gpui::NativeView> {
        match self {
            BrowserSurface::Webview(webview) => webview.element(),
            // The CEF browser is a GPUI element, composited beneath the chrome so the address bar takes input.
            #[cfg(target_os = "macos")]
            BrowserSurface::Cef(browser) => browser.element(),
        }
    }

    fn reattach(&mut self, window: &mut Window, cx: &mut gpui::App) -> bool {
        match self {
            BrowserSurface::Webview(webview) => webview.reattach(window, cx),
            #[cfg(target_os = "macos")]
            BrowserSurface::Cef(browser) => browser.reattach(window, cx),
        }
    }

    fn place_token(&self) -> BrowserPlace {
        match self {
            BrowserSurface::Webview(webview) => BrowserPlace::Webview(webview.view()),
            // The CEF browser is a GPUI element: GPUI places it, not the content canvas.
            #[cfg(target_os = "macos")]
            BrowserSurface::Cef(_) => BrowserPlace::Cef,
        }
    }
}

enum BrowserPlace {
    Webview(webview::View),
    #[cfg(target_os = "macos")]
    Cef,
}

impl BrowserPlace {
    fn place(&self, window: &mut Window, bounds: Bounds<Pixels>, cx: &mut gpui::App) {
        match self {
            BrowserPlace::Webview(view) => webview::place(view, window, bounds, cx),
            // GPUI places the CEF element; the canvas does not.
            #[cfg(target_os = "macos")]
            BrowserPlace::Cef => {}
        }
    }
}

/// The address bar's navigation buttons (browserNavigationFeatures.ts back/forward/reload).
#[derive(Clone, Copy)]
enum BrowserAction {
    Back,
    Forward,
    Reload,
}

/// browserUrlBarWidget.ts: a typed value as a URL — a scheme kept, a bare host given `https://`, anything else a
/// search. upstream's default search provider (browserNavigationFeatures.ts `DEFAULT_SEARCH_PROVIDER`).
fn resolve_browser_url(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return "about:blank".to_owned();
    }
    // A scheme is `<alpha>…:` followed by `//` or a scheme-specific path, so a bare `host:port` does not read as
    // one (`localhost:3000` → `https://localhost:3000`).
    let has_scheme = text.split_once(':').is_some_and(|(scheme, rest)| {
        let mut chars = scheme.chars();
        let valid_scheme = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic()) && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        valid_scheme && (rest.starts_with("//") || rest.starts_with(|c: char| !c.is_ascii_alphanumeric()))
    });
    if has_scheme {
        return text.to_owned();
    }
    // A bare host or a host:port (`localhost:3000`, `example.com/page`) becomes `https://`.
    let looks_like_host = {
        let first = text.split(' ').next().unwrap_or(text);
        first.contains('.') || first.starts_with("localhost") || first.chars().next().is_some_and(|c| c.is_ascii_digit())
    };
    if looks_like_host {
        return format!("https://{text}");
    }
    format!("https://www.google.com/search?q={}", encode_query_component(text))
}

/// Percent-encodes a search query as a URI query component (encodeURIComponent): everything but the unreserved
/// marks.
fn encode_query_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

impl Workbench {
    pub(crate) fn handle_browser_request(&mut self, method: &str, args: &[Value], window: &mut Window, cx: &mut Context<Self>) -> Outcome {
        let arg = |index: usize| args.get(index).cloned().unwrap_or(Value::Null);
        match method {
            "$openBrowserTab" => self.open_browser_tab(arg(0), arg(1), arg(2), window, cx),
            "$closeBrowserTab" => {
                let id = arg(0).as_str().unwrap_or_default().to_owned();
                let Some((group, index)) = self.browser_editor_group(&id) else {
                    return Outcome::Ready(Err(crate::commands::error_value(&format!("Unknown browser id: {id}"))));
                };
                self.with_group(group, |workbench| workbench.editors.close(index));
                self.close_group_if_empty(group, cx);
                self.editors_changed(cx);
                Outcome::done()
            }
            "$startCDPSession" => {
                let (session_id, browser_id) = (arg(0).as_str().unwrap_or_default().to_owned(), arg(1).as_str().unwrap_or_default().to_owned());
                let Some(tab) = self.browser_tabs.tabs.iter().find(|tab| tab.id == browser_id) else {
                    return Outcome::Ready(Err(crate::commands::error_value(&format!("Unknown browser id: {browser_id}"))));
                };
                let needs_surface = tab.surface.is_none();
                // CEF's remote-debugging port gives a real CDP transport (mainThreadBrowsers.ts
                // `$startCDPSession`); the webview fallback keeps accepting and closing on send.
                #[cfg(target_os = "macos")]
                if app_cef::supported() {
                    // A preserveFocus tab may start CDP before it has ever been shown. Materialize it in the
                    // background instead of attaching to whichever visible page happens to have the same URL.
                    if needs_surface {
                        self.create_browser_surface(&browser_id, window, cx);
                    }
                    let browser_url = self.browser_tabs.tabs.iter().find(|tab| tab.id == browser_id).map(|tab| if tab.url.is_empty() { new_tab_page_url(&browser_id) } else { tab.url.clone() }).unwrap_or_default();
                    self.drain_cdp_events(window, cx);
                    let broker = self.browser_tabs.cdp.get_or_insert_with(|| app_cef::CdpBroker::new(exthost::product_name()));
                    return match broker.start_session(&session_id, &browser_url, &browser_id) {
                        Ok(()) => Outcome::done(),
                        Err(error) => Outcome::Ready(Err(crate::commands::error_value(&error.to_string()))),
                    };
                }
                let _ = session_id;
                Outcome::done()
            }
            "$closeCDPSession" => {
                let session_id = arg(0).as_str().unwrap_or_default().to_owned();
                #[cfg(target_os = "macos")]
                if let Some(broker) = &mut self.browser_tabs.cdp {
                    broker.close(&session_id);
                }
                // Upstream fires `$onCDPSessionClosed` from the disposal hook: every close reports
                // back so extHostBrowsers' `onDidClose` fires (`extHostBrowsers.ts` `_acceptClosed`).
                self.host.send("ExtHostBrowsers", "$onCDPSessionClosed", vec![json!(session_id)]);
                Outcome::done()
            }
            "$sendCDPMessage" => {
                let session_id = arg(0).as_str().unwrap_or_default().to_owned();
                #[cfg(target_os = "macos")]
                if let Some(broker) = &mut self.browser_tabs.cdp {
                    match broker.send(&session_id, arg(1)) {
                        Ok(()) => return Outcome::done(),
                        Err(_) => {
                            self.host.send("ExtHostBrowsers", "$onCDPSessionClosed", vec![json!(session_id)]);
                            return Outcome::done();
                        }
                    }
                }
                // No CDP transport on the webview fallback: the session closes, as the target's
                // destruction would.
                self.host.send("ExtHostBrowsers", "$onCDPSessionClosed", vec![json!(session_id)]);
                Outcome::done()
            }
            _ => Outcome::Ready(Err(exthost::main_thread::serialized_error(&format!("Unknown method {method} on actor MainThreadBrowsers")))),
        }
    }

    /// `NewTabAction` and `OpenIntegratedBrowserFromNewTabButtonAction`: an empty browser editor after the group's
    /// last tab, with its address bar ready for a URL. The editor group's existing tab strip supplies switching,
    /// closing, ordering and keyboard navigation; there is no second browser-only tab model.
    pub(super) fn register_browser_commands(&mut self) {
        for command in ["workbench.action.browser.newTab", "workbench.action.browser.open.fromNewTabButton"] {
            self.commands.register(command, |workbench, args, window, cx| {
                let group = args.iter().find_map(|arg| arg["groupId"].as_u64()).map_or(workbench.editors.id, |group| group as u32);
                workbench.open_browser_editor(String::new(), group, false, window, cx);
                let address_focus = workbench.browser_tabs.address_focus.clone();
                window.focus(&address_focus, cx);
                Outcome::done()
            });
        }
    }

    /// mainThreadBrowsers.ts `$openBrowserTab`: a tab of `id` opens as a browser editor in the group of the
    /// view column and, unless `preserveFocus`, takes the focus. The reply waits for `sync_browser_tabs`' DTO,
    /// as upstream awaits the editor's open and tracks the input.
    fn open_browser_tab(&mut self, url: Value, view_column: Value, options: Value, window: &mut Window, cx: &mut Context<Self>) -> Outcome {
        let path = PathBuf::from(browser_uri::for_id(&crate::debug::generate_uuid()));
        // mainThreadBrowsers.ts passes `columnToEditorGroup(viewColumn)`, the show options of a webview panel.
        let column = match view_column.is_null() {
            true => options["viewColumn"].clone(),
            false => view_column,
        };
        let target = match self.webview_target_group(&column) {
            Some(group) => group,
            None => {
                self.leave_locked_group(browser_uri::SCHEME, &path);
                self.editors.id
            }
        };
        let preserve_focus = options["preserveFocus"] == true || options["inactive"] == true;
        let id = self.open_browser_editor(url.as_str().unwrap_or_default().to_owned(), target, preserve_focus, window, cx);
        // mainThreadBrowsers.ts replies with the tracked input's DTO once the editor opened.
        Outcome::Ready(Ok(self.browser_dto(&id).unwrap_or(Value::Null)))
    }

    /// Create one browser model and its editor in `group`. This is the single creation path for extension-opened
    /// tabs and the native New Tab command, so both announce through the same `sync_browser_tabs` host events.
    fn open_browser_editor(&mut self, url: String, target: u32, preserve_focus: bool, window: &mut Window, cx: &mut Context<Self>) -> String {
        let id = crate::debug::generate_uuid();
        let path = PathBuf::from(browser_uri::for_id(&id));
        let document = TextDocument::from_text(browser_uri::SCHEME, &path, "", "utf8".into(), None, &self.languages, &self.settings.lock().unwrap());
        let tab = BrowserTab {
            id: id.clone(),
            url,
            title: String::new(),
            favicon: None,
            surface: None,
            bounds: Rc::default(),
            covered: false,
            announced: false,
            can_go_back: false,
            can_go_forward: false,
        };
        self.browser_tabs.tabs.push(tab);
        self.open_in_group(target, preserve_focus, |workbench| workbench.editors.open(document, false));
        self.editors_changed(cx);
        // Upstream's `_openBrowserTab` materializes the browser view with the editor; the frame
        // hook's `update_browser_tabs` may not run before `startCDPSession` needs the page target.
        self.update_browser_tabs(window, cx);
        if !preserve_focus {
            self.focus_browser_tab(&id, window, cx);
        }
        id
    }

    /// The DTO of a known tab (mainThreadBrowsers.ts `_toDto`): `about:blank` stands in for an empty URL.
    fn browser_dto(&self, id: &str) -> Option<Value> {
        let tab = self.browser_tabs.tabs.iter().find(|tab| tab.id == id)?;
        Some(tab_dto(tab, browser_tab_title(tab)))
    }

    /// The group and index of the editor that shows the tab, the modal group included.
    fn browser_editor_group(&self, id: &str) -> Option<(u32, usize)> {
        let tab = self.browser_tabs.tabs.iter().find(|tab| tab.id == id)?;
        self.groups_including_modal().find_map(|group| {
            self.editors
                .group_tabs(group)
                .0
                .iter()
                .position(|editor| tab.shows(editor))
                .map(|index| (group, index))
        })
    }

    /// `focus_webview_panel` for a browser tab.
    fn focus_browser_tab(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.update_webview_panels(window, cx);
        match self.browser_tab_mut(id).and_then(|tab| tab.surface.as_ref()).and_then(|surface| surface.focus_handle(cx)) {
            Some(focus) => window.focus(&focus, cx),
            None => window.blur(cx),
        }
        if let Some(surface) = self.browser_tab_mut(id).and_then(|tab| tab.surface.as_mut()) {
            surface.focus();
        }
    }

    fn browser_tab_mut(&mut self, id: &str) -> Option<&mut BrowserTab> {
        self.browser_tabs.tabs.iter_mut().find(|tab| tab.id == id)
    }

    /// The editor is a browser tab's, which draws a webview in place of the text.
    pub(super) fn shows_browser(&self, editor: &OpenEditor) -> bool {
        self.browser_tabs.tabs.iter().any(|tab| tab.shows(editor))
    }

    /// browserUrlBarWidget.ts: the address bar of the shown browser editor — a `WorkbenchToolBar`-less URL input that
    /// shows the tab's URL and navigates it on Enter. The input's value seeds from the tab when the tab or its URL
    /// changes and the bar is not being edited; typing owns it until Enter or the tab navigates (browserUrlBarWidget
    /// keeps the input's text while it has the focus).
    fn browser_editor_address(&mut self, shown: &(String, PathBuf, u32), window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (tab_id, tab_url) = match self.browser_tabs.tabs.iter().find(|tab| tab.covers(shown)) {
            Some(tab) => (tab.id.clone(), tab.url.clone()),
            None => (String::new(), String::new()),
        };
        let focused = self.browser_tabs.address_focus.is_focused(window);
        // Reset the bar to the tab's URL only when a different tab is drawn or the tab navigated to a new URL
        // (`did-navigate`); the user's text survives losing focus and repaints in between (browserUrlBarWidget keeps
        // the input's text while it has the focus, and an unfocused repaint must not clobber an in-progress edit).
        let tab_changed = self.browser_tabs.address_tab.as_deref() != Some(tab_id.as_str());
        let navigated = !tab_changed && self.browser_tabs.address_seeded.as_deref() != Some(tab_url.as_str());
        if tab_changed || (navigated && !focused) {
            self.browser_tabs.address_tab = Some(tab_id.clone());
            self.browser_tabs.address_seeded = Some(tab_url.clone());
            self.edit_input_box(InputId::BrowserAddress, window, cx, |input| input.set_value(tab_url.clone()));
        }
        let placeholder = crate::nls::localize_key(Some("vs/workbench/contrib/browserView/electron-browser/widgets/browserUrlBarWidget#browserUrlBar.placeholder"), "Search or enter address").into_owned();
        let look = super::input_box_view::InputLook { password: false, placeholder: Some(placeholder), focused };
        let background = self.color("input.background");
        let border = self.color(if focused { "focusBorder" } else { "input.border" });
        let foreground = self.color("input.foreground");
        let disabled = self.color("disabledForeground");
        let hover = self.color("toolbar.hoverBackground");
        let header_border = self.color("sideBarSectionHeader.border");
        // browserNavigationFeatures.ts: the address bar's Back / Forward / Reload buttons (`arrow-left`,
        // `arrow-right`, `refresh` codicons), enabled with the tab's `canGoBack`/`canGoForward`.
        let (can_back, can_forward) = self.browser_tabs.tabs.iter().find(|tab| tab.covers(shown)).map(|tab| (tab.can_go_back, tab.can_go_forward)).unwrap_or_default();
        let button = |name: &'static str, action: BrowserAction, enabled: bool, cx: &mut Context<Self>| {
            let icon_color = if enabled { foreground } else { disabled };
            let mut button = div()
                .id(gpui::SharedString::from(format!("browser-{name}")))
                .size(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .child(self.icon(name, 20., 14., icon_color));
            if enabled {
                button = button.cursor_pointer().hover(move |icon| icon.bg(hover))
                    .on_mouse_down(gpui::MouseButton::Left, |_, window, cx| { window.prevent_default(); cx.stop_propagation(); })
                    .on_click(cx.listener(move |workbench, _, _window, _cx| workbench.browser_tab_action(action)));
            }
            button.into_any_element()
        };
        let back_button = button("arrow-left", BrowserAction::Back, can_back, cx);
        let forward_button = button("arrow-right", BrowserAction::Forward, can_forward, cx);
        let reload_button = button("refresh", BrowserAction::Reload, true, cx);
        let input = self.input_text(InputId::BrowserAddress, look, cx);
        let address_focus = self.browser_tabs.address_focus.clone();
        div()
            .flex_shrink_0()
            .w_full()
            .px(px(8.))
            .py(px(6.))
            .border_b_1()
            .border_color(header_border)
            // input_text shapes its value in the ambient text style. Give the browser chrome the same UI font and
            // size as the find widget instead of inheriting the editor area's text style.
            .font_family(".SystemUIFont")
            .text_size(px(13.))
            .line_height(px(18.))
            .flex()
            .items_center()
            .gap(px(4.))
            .child(back_button)
            .child(forward_button)
            .child(reload_button)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(26.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .bg(background)
                    .text_color(foreground)
                    .border_1()
                    .border_color(border)
                    .cursor_text()
                    // A click anywhere in the field focuses the URL input and does not reach the editor area, which
                    // would refocus the editor and take the bar's focus (the input's own handler also runs, deeper).
                    .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                        window.focus(&address_focus, cx);
                        cx.stop_propagation();
                    })
                    .child(div().flex_1().min_w_0().h_full().child(input)),
            )
    }

    /// browserUrlBarWidget.ts on Enter: navigates the active browser tab to the address bar's text — a URL as
    /// typed, a search through the default search provider otherwise (browserNavigationFeatures.ts `resolveNavigation`).
    pub(super) fn browser_address_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.browser_tabs.address_tab.clone() else { return };
        let text = self.browser_tabs.address_input.value.clone();
        let url = resolve_browser_url(&text);
        self.browser_navigate(&id, &url, window, cx);
    }

    /// Navigates a browser tab to `url`: the CEF view loads it directly, the webview surface through its bridge.
    /// The address bar's `did-navigate` picks the new URL up when the navigation commits.
    fn browser_navigate(&mut self, id: &str, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.browser_tab_mut(id) else { return };
        match tab.surface.as_mut() {
            Some(BrowserSurface::Webview(webview)) => webview.navigate(url),
            #[cfg(target_os = "macos")]
            Some(BrowserSurface::Cef(browser)) => browser.navigate(url),
            None => return,
        }
        // The tab's URL follows when the navigation reports (`did-navigate`); focus stays in the address bar.
        let _ = (window, cx);
    }

    /// Go back / forward / reload in the active browser tab (browserNavigationFeatures.ts).
    fn browser_tab_action(&mut self, action: BrowserAction) {
        let Some(id) = self.browser_tabs.address_tab.clone() else { return };
        let Some(tab) = self.browser_tab_mut(&id) else { return };
        #[cfg(target_os = "macos")]
        if let Some(BrowserSurface::Cef(browser)) = tab.surface.as_ref() {
            match action {
                BrowserAction::Back => browser.go_back(),
                BrowserAction::Forward => browser.go_forward(),
                BrowserAction::Reload => browser.reload(),
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (action, tab);
    }

    /// The body of a browser editor: an empty box the native view is placed over once laid out, as
    /// `webview_editor_body` is a webview panel's.
    pub(super) fn browser_editor_body(&mut self, shown: &(String, PathBuf, u32), window: &mut Window, cx: &mut Context<Self>) -> Div {
        let address_bar = self.browser_editor_address(shown, window, cx);
        let claim = self.browser_tabs.tabs.iter_mut().find(|tab| tab.covers(shown));
        if let Some(tab) = claim
            && let Some(surface) = &mut tab.surface
            && !surface.reattach(window, cx)
        {
            // The webview's element is being rebuilt for this window: draw nothing until it is attached again, as
            // `webview_panels::webview_editor_body` does.
            return div().flex_1().min_h_0();
        }
        let tab = self.browser_tabs.tabs.iter().find(|tab| tab.covers(shown));
        let place = tab.filter(|tab| !tab.covered).and_then(|tab| tab.surface.as_ref().map(BrowserSurface::place_token));
        let element = tab.filter(|tab| !tab.covered).and_then(|tab| tab.surface.as_ref().and_then(BrowserSurface::element));
        let placed = tab.map(|tab| tab.bounds.clone());
        let shown_element = element.clone();
        let background = self.color("editor.background");
        // The browser content fills the area below the address bar. Both are absolutely positioned so the address bar
        // can be painted *after* the native view element: GPUI composites a `NativeView` beneath its content, and only
        // elements painted after it receive input over it (window/native_view.rs). A flex column would paint the bar
        // first and hand the element the clicks; painting the bar last keeps it clickable over the CEF view.
        let chrome = px(BROWSER_CHROME_HEIGHT);
        div()
            .flex_1()
            .min_h_0()
            .relative()
            .child(
                div()
                    .absolute()
                    .top(chrome)
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                if let Some(place) = &place {
                                    place.place(window, bounds, cx);
                                }
                                if let Some(shown) = &shown_element {
                                    shown.set_background(background, cx);
                                }
                                if let Some(placed) = &placed {
                                    placed.set(bounds);
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .size_full(),
                    )
                    .children(element.map(|element| div().key_context("Webview").absolute().top_0().left_0().size_full().child(element))),
            )
            .child(div().absolute().top_0().left_0().right_0().child(address_bar))
    }

    /// Run from `update_webview_panels`: materialize a tab when first shown and keep its browser alive while another
    /// tab is active. GPUI hides an unpainted `NativeView`; destroying the holder here would reload the page, lose
    /// its history and detach its CDP session. `sync_browser_tabs` releases the surface only when the editor closes.
    pub(super) fn update_browser_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !webview::supported() {
            return;
        }
        let visible_editors: Vec<(String, PathBuf, u32)> = self
            .groups_including_modal()
            .filter_map(|group| {
                let (editors, active) = self.editors.group_tabs(group);
                active.map(|index| (editors[index].document().scheme.clone(), editors[index].document().path.clone(), editors[index].model_id))
            })
            .collect();
        let covered = self.webview_covered();
        let mut created = Vec::new();
        for tab in &mut self.browser_tabs.tabs {
            let shown = visible_editors.iter().any(|visible| tab.covers(visible));
            if shown && tab.surface.is_none() {
                created.push(tab.id.clone());
            }
            tab.covered = covered;
            match (&tab.surface, shown) {
                // Keep the page alive but stop its renderer while another tab covers it. `browser_editor_body`'s
                // next `place` shows it again when this tab becomes active.
                (Some(surface), false) => surface.hide(),
                (Some(surface), true) if tab.covered => surface.hide(),
                _ => {}
            }
        }
        for id in created {
            self.create_browser_surface(&id, window, cx);
        }
    }

    /// Drain the CDP broker's events on the window's executor, forwarding each to the extension host
    /// (mainThreadBrowsers.ts' `onCDPMessage` → `$onCDPSessionMessage`). A `TabGone` closes the tab's
    /// editor, as upstream's group disposal closes the view (CDP `Target.closeTarget` of the golden
    /// scenario empties `vscode.browserTabs` through the editor close).
    #[cfg(target_os = "macos")]
    fn drain_cdp_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser_tabs.cdp.is_none() {
            let broker = self.browser_tabs.cdp.insert(app_cef::CdpBroker::new(exthost::product_name()));
            let receiver = broker.take_receiver();
            cx.spawn_in(window, async move |workbench, cx| {
                loop {
                    // `std::sync::mpsc` without async: poll on a timer like the pump polls CEF.
                    let event = {
                        match receiver.try_recv() {
                            Ok(event) => Some(event),
                            Err(std::sync::mpsc::TryRecvError::Empty) => None,
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                        }
                    };
                    match event {
                        Some(app_cef::CdpEvent::Message(session_id, message)) => {
                            let _ = workbench.update_in(cx, |workbench, _window, cx| {
                                let _ = cx;
                                workbench.host.send("ExtHostBrowsers", "$onCDPSessionMessage", vec![json!(session_id), message]);
                            });
                        }
                        Some(app_cef::CdpEvent::TabGone(view_id)) => {
                            let _ = workbench.update_in(cx, |workbench, _window, cx| {
                                let Some((group, index)) = workbench.browser_editor_group(&view_id) else { return };
                                workbench.with_group(group, |workbench| workbench.editors.close(index));
                                workbench.close_group_if_empty(group, cx);
                                workbench.editors_changed(cx);
                            });
                        }
                        None => cx.background_executor().timer(std::time::Duration::from_millis(5)).await,
                    }
                }
            })
            .detach();
        }
    }

    /// The channel the CEF browsers' display handlers post on, read on the window's executor like the
    /// webview bridge's channel (`webview_events`).
    #[cfg(target_os = "macos")]
    fn cef_events(&mut self, window: &mut Window, cx: &mut Context<Self>) -> UnboundedSender<(String, app_cef::BrowserEvent)> {
        if let Some(events) = &self.browser_tabs.cef_events {
            return events.clone();
        }
        let (sender, mut receiver) = unbounded::<(String, app_cef::BrowserEvent)>();
        cx.spawn_in(window, async move |workbench, cx| {
            while let Some((id, event)) = receiver.next().await {
                let handled = workbench.update_in(cx, |workbench, window, cx| {
                    // CEF reports each property independently. Omit the other properties instead of sending empty
                    // placeholders: only an Address event may replace the URL shown in the address bar.
                    let (channel, data) = match event {
                        app_cef::BrowserEvent::Address { url } => ("did-navigate", json!({ "url": url })),
                        app_cef::BrowserEvent::Title { title } => ("browser-metadata", json!({ "title": title })),
                        app_cef::BrowserEvent::Favicon { favicon } => ("browser-metadata", json!({ "favicon": favicon })),
                        app_cef::BrowserEvent::History { can_go_back, can_go_forward } => {
                            ("browser-history", json!({ "canGoBack": can_go_back, "canGoForward": can_go_forward }))
                        }
                    };
                    workbench.handle_browser_event(&id, channel, &data, window, cx);
                });
                if handled.is_err() {
                    break;
                }
            }
        })
        .detach();
        self.browser_tabs.cef_events = Some(sender.clone());
        sender
    }

    /// The tab's native browser loads its URL itself. On macOS with CEF bundled, that is a CEF child
    /// view; otherwise the port's existing webview stack loads the page through the webview bridge.
    fn create_browser_surface(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.browser_tab_mut(id) else { return };
        // A tab with no URL yet shows the new-tab page rather than a blank `about:blank`; the empty URL stays the
        // tab's state (the address bar keeps its placeholder) and is restored when the data: page reports its load.
        let url = if tab.url.is_empty() { new_tab_page_url(id) } else { tab.url.clone() };
        let tab_id = tab.id.clone();
        #[cfg(target_os = "macos")]
        if app_cef::supported() {
            let events = self.cef_events(window, cx);
            let bounds = self.default_browser_bounds(window, cx);
            let browser_id = tab_id.clone();
            let on_event = move |event: app_cef::BrowserEvent| {
                let _ = events.unbounded_send((browser_id.clone(), event));
            };
            // CEF is the browser surface, but a creation failure (`CefBrowserView::new` returns None when the
            // window has no AppKit view) must not leave the tab with no surface at all: fall through to the
            // webview stack, the same fallback `app_cef::supported()` false takes.
            if let Some(browser) = CefBrowserView::new(window, cx, &url, bounds, on_event) {
                let Some(tab) = self.browser_tab_mut(id) else { return };
                tab.surface = Some(BrowserSurface::Cef(browser));
                return;
            }
        }
        let events = self.webview_events(window, cx);
        let pre = self.app_root.join("src/vs/workbench/contrib/webview/browser/pre");
        let webview = Webview::new_element(window, cx, &tab_id, "", BROWSER_EDITOR_ID, pre, Vec::new(), events);
        webview.navigate(&url);
        let Some(tab) = self.browser_tab_mut(id) else { return };
        tab.surface = Some(BrowserSurface::Webview(webview));
    }

    /// A default bounds for the initial CEF browser creation; `browser_editor_body` places the view
    /// on the first paint. Non-zero: a 0x0 CEF browser never spawns a renderer, so its page target
    /// never registers with the DevTools agent host.
    fn default_browser_bounds(&self, window: &Window, cx: &gpui::App) -> Bounds<Pixels> {
        let _ = (window, cx);
        Bounds {
            origin: gpui::point(gpui::px(0.), gpui::px(0.)),
            size: gpui::size(gpui::px(800.), gpui::px(600.)),
        }
    }

    /// `handle_webview_event`'s arm of a browser tab: the page's navigations and state go to the tab's DTO;
    /// a click on a link the page opens in a new window goes to the opener.
    pub(super) fn handle_browser_event(&mut self, id: &str, channel: &str, data: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.browser_tab_mut(id) else { return };
        match channel {
            // browserViewModel's navigation events, over the webview bridge: the URL, title and favicon of the
            // page the tab shows now.
            "did-navigate" | "did-navigate-in-page" | "browser-metadata" | "browser-history" => {
                let mut changed = false;
                // The new-tab page is a `data:` document (`create_browser_surface`): keep the tab's URL empty so the
                // address bar shows its placeholder and the tab reads "New Tab", not the data: URL.
                let reported = matches!(channel, "did-navigate" | "did-navigate-in-page")
                    .then(|| data["url"].as_str())
                    .flatten()
                    .map(|url| if url == new_tab_page_url(id) { "" } else { url });
                if let Some(url) = reported.filter(|url| tab.url != *url) {
                    tab.url = url.to_owned();
                    changed = true;
                }
                if let Some(title) = data["title"].as_str().filter(|title| tab.title != *title) {
                    tab.title = title.to_owned();
                    changed = true;
                }
                if let Some(favicon) = data.get("favicon").and_then(|favicon| favicon.as_str()).filter(|favicon| tab.favicon.as_deref() != Some(*favicon)) {
                    tab.favicon = Some(favicon.to_owned());
                    changed = true;
                }
                // browserNavigationFeatures.ts: the navigation's `canGoBack`/`canGoForward` enable the address bar's
                // Back and Forward. A load with no history flags (a title/favicon event) leaves them alone.
                if data.get("canGoBack").is_some() {
                    let (back, forward) = (data["canGoBack"] == true, data["canGoForward"] == true);
                    if tab.can_go_back != back || tab.can_go_forward != forward {
                        tab.can_go_back = back;
                        tab.can_go_forward = forward;
                        changed = true;
                    }
                }
                if changed {
                    let id = tab.id.clone();
                    let dto = self.browser_dto(&id).expect("the tab is known");
                    self.host.send("ExtHostBrowsers", "$onDidChangeBrowserTabState", vec![dto]);
                    self.editors_changed(cx);
                }
            }
            "did-click-link" => {
                let uri = data["uri"].as_str().unwrap_or_default().to_owned();
                self.open_webview_link(&uri, &Value::Null, window, cx);
            }
            "did-focus" => {
                if let Some(BrowserSurface::Webview(webview)) = self.browser_tab_mut(id).and_then(|tab| tab.surface.as_ref()) {
                    webview.take_keyboard();
                }
                window.blur(cx);
            }
            _ => {}
        }
    }

    /// Run from `editors_changed` (mainThreadBrowsers.ts' constructor sync): tabs whose editor closed leave the
    /// model, opens and closes go to the host, and the active tab's change follows the active editor.
    pub(super) fn sync_browser_tabs(&mut self) {
        let editors = &self.editors;
        let (open, closed): (Vec<BrowserTab>, Vec<BrowserTab>) =
            std::mem::take(&mut self.browser_tabs.tabs).into_iter().partition(|tab| editors.all_tabs().any(|editor| tab.shows(editor)));
        self.browser_tabs.tabs = open;
        let opened: Vec<Value> = self.browser_tabs.tabs.iter().filter(|tab| !tab.announced).map(|tab| tab_dto(tab, browser_tab_title(tab))).collect();
        // `announced` flips only after the DTO is built; the iterator above borrowed the tabs.
        for tab in &mut self.browser_tabs.tabs {
            tab.announced = true;
        }
        for dto in opened {
            self.host.send("ExtHostBrowsers", "$onDidOpenBrowserTab", vec![dto]);
        }
        for tab in closed {
            self.host.send("ExtHostBrowsers", "$onDidCloseBrowserTab", vec![json!(tab.id)]);
        }
        // mainThreadBrowsers.ts `_syncActiveBrowserTab` on `onDidActiveEditorChange`.
        let active_id = self.editors.active_tab().and_then(|editor| self.browser_tabs.tabs.iter().find(|tab| tab.shows(editor)).map(|tab| tab.id.clone()));
        if self.browser_tabs.last_active != active_id {
            self.browser_tabs.last_active = active_id.clone();
            self.host.send("ExtHostBrowsers", "$onDidChangeActiveBrowserTab", vec![json!(active_id)]);
        }
    }
}

impl Workbench {
    /// The editor tab's label for a `vscode-browser` document: the page's title, the URL's host, or "New Tab" for a
    /// tab that has not navigated yet — not the document's `vscode-browser://<uuid>` path basename.
    pub(super) fn browser_editor_name(&self, path: &std::path::Path) -> Option<String> {
        let id = browser_uri::get_id(&path.to_string_lossy())?;
        let tab = self.browser_tabs.tabs.iter().find(|tab| tab.id == id)?;
        Some(match tab.url.is_empty() && tab.title.is_empty() {
            true => "New Tab".to_owned(),
            false => browser_tab_title(tab),
        })
    }
}

/// browserEditorInput.ts `getTitle`: the page's title when it has one, the URL's host otherwise, "Browser"
/// without either; the title shows truncated to `MAX_TITLE_LENGTH` as `getName` truncates it.
fn browser_tab_title(tab: &BrowserTab) -> String {
    let title = match tab.title.is_empty() {
        false => tab.title.clone(),
        true => browser_url_short(&tab.url).unwrap_or_else(|| DEFAULT_LABEL.to_owned()),
    };
    truncate(&title, MAX_TITLE_LENGTH)
}

/// mainThreadBrowsers.ts `_toDto` without the workbench (for `sync_browser_tabs`, which already borrows them).
fn tab_dto(tab: &BrowserTab, title: String) -> Value {    json!({
        "id": tab.id,
        "url": if tab.url.is_empty() { "about:blank" } else { tab.url.as_str() },
        "title": title,
        "favicon": tab.favicon,
    })
}

impl BrowserTab {
    pub(super) fn shows(&self, editor: &OpenEditor) -> bool {
        self.covers(&(editor.document().scheme.clone(), editor.document().path.clone(), editor.model_id))
    }

    /// Whether the tab shows over the editor of this scheme, path and model id.
    fn covers(&self, (scheme, path, model_id): &(String, PathBuf, u32)) -> bool {
        *scheme == browser_uri::SCHEME && browser_uri::get_id(&path.to_string_lossy()).as_deref() == Some(self.id.as_str()) && *model_id != 0
    }
}

/// browserEditorInput.ts `getURLTitles[Verbosity.SHORT]`: the host of a network URL, the path of a file URL.
fn browser_url_short(url: &str) -> Option<String> {
    if url.is_empty() || url == "about:blank" {
        return None;
    }
    let (scheme, rest) = url.split_once(':')?;
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    if scheme == "file" {
        return Some(rest.to_owned());
    }
    let host: String = rest.chars().take_while(|character| !"/?#".contains(*character)).collect();
    match host.is_empty() {
        true => None,
        false => Some(host),
    }
}

/// base/common/strings.ts `truncate`: the title cut to `MAX_TITLE_LENGTH` with an ellipsis.
fn truncate(title: &str, max: usize) -> String {
    match title.chars().count() <= max {
        true => title.to_owned(),
        false => format!("{}…", title.chars().take(max - 1).collect::<String>()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::mpsc::Receiver;

    use super::*;
    use crate::host_sync::HostMessage;

    fn tab(id: &str, url: &str, title: &str, favicon: Option<&str>) -> BrowserTab {
        BrowserTab {
            id: id.to_owned(),
            url: url.to_owned(),
            title: title.to_owned(),
            favicon: favicon.map(str::to_owned),
            surface: None,
            bounds: Rc::default(),
            covered: false,
            announced: false,
            can_go_back: false,
            can_go_forward: false,
        }
    }

    /// The host messages of one proxy the workbench sent since the last drain.
    fn host_messages(receiver: &Receiver<HostMessage>, proxy: &str) -> Vec<(&'static str, Vec<Value>)> {
        receiver.try_iter().filter(|message| message.proxy == proxy).map(|message| (message.method, message.args)).collect()
    }

    #[test]
    fn the_tab_title_is_the_pages_the_urls_host_or_browser() {
        // browserEditorInput.ts `getName`: the page's title wins, the URL's short form stands in without one,
        // "Browser" without either.
        assert_eq!(browser_tab_title(&tab("a", "https://example.com/page", "Example Page", None)), "Example Page");
        assert_eq!(browser_tab_title(&tab("a", "https://example.com/page", "", None)), "example.com");
        assert_eq!(browser_tab_title(&tab("a", "", "", None)), "Browser");
        assert_eq!(browser_tab_title(&tab("a", "about:blank", "", None)), "Browser");
    }

    /// browserUrlBarWidget.ts + browserNavigationFeatures.ts `resolveNavigation`: a typed value as a URL — a scheme
    /// kept, a bare host given `https://`, anything else the default search provider.
    #[test]
    fn the_address_bar_resolves_a_typed_value_as_a_url() {
        assert_eq!(resolve_browser_url("https://example.com/a"), "https://example.com/a");
        assert_eq!(resolve_browser_url("localhost:3000/app"), "https://localhost:3000/app");
        assert_eq!(resolve_browser_url("example.com"), "https://example.com");
        assert_eq!(resolve_browser_url("hello world"), "https://www.google.com/search?q=hello%20world");
        assert_eq!(resolve_browser_url(""), "about:blank");
        assert_eq!(resolve_browser_url("file:///tmp/x.html"), "file:///tmp/x.html");
    }

    #[test]
    fn the_short_url_title_is_the_host_or_the_file_path() {
        // browserEditorInput.ts `getURLTitles[Verbosity.SHORT]`: the host of a network URL, the path of a file URL.
        assert_eq!(browser_url_short("https://example.com/path?q=1#f"), Some("example.com".into()));
        assert_eq!(browser_url_short("http://localhost:3000/"), Some("localhost:3000".into()));
        assert_eq!(browser_url_short("file:///tmp/page.html"), Some("/tmp/page.html".into()));
        assert_eq!(browser_url_short("about:blank"), None);
        assert_eq!(browser_url_short(""), None);
        assert_eq!(browser_url_short("https://?q"), None);
    }

    /// CEF delivers an AppKit menu-key validation from its message pump, which `AsyncApp::update` already holds.
    /// The menu callback declines that re-entrant App borrow instead of aborting with a foreign exception.
    #[gpui::test]
    fn a_reentrant_menu_validation_does_not_borrow_the_app_twice(cx: &mut gpui::TestAppContext) {
        let async_cx = cx.to_async();
        let nested = cx.update(|_| gpui::menu_app_callback(&async_cx, |_| true));
        assert_eq!(nested, None);
        assert_eq!(gpui::menu_app_callback(&async_cx, |_| true), Some(true));
    }

    #[test]
    fn a_long_title_truncates_with_an_ellipsis() {
        // browserEditorInput.ts `getName`: `truncate(title, MAX_TITLE_LENGTH)`, by chars as strings.ts counts.
        let title = "a".repeat(MAX_TITLE_LENGTH + 1);
        assert_eq!(browser_tab_title(&tab("a", "", &title, None)), format!("{}…", "a".repeat(MAX_TITLE_LENGTH - 1)));
        assert_eq!(browser_tab_title(&tab("a", "", &"é".repeat(MAX_TITLE_LENGTH), None)), "é".repeat(MAX_TITLE_LENGTH));
    }

    #[test]
    fn the_dto_stands_about_blank_in_for_an_empty_url() {
        // mainThreadBrowsers.ts `_toDto`: an empty URL reports as `about:blank`.
        let dto = tab_dto(&tab("a", "", "", None), browser_tab_title(&tab("a", "", "", None)));
        assert_eq!(dto, json!({ "id": "a", "url": "about:blank", "title": "Browser", "favicon": null }));
        let dto = tab_dto(&tab("a", "https://example.com", "Example", Some("https://example.com/f.ico")), "Example".into());
        assert_eq!(dto, json!({ "id": "a", "url": "https://example.com", "title": "Example", "favicon": "https://example.com/f.ico" }));
    }

    /// A workbench with a drainable host channel, as the webview panel tests build one.
    fn browser_workbench<'a>(cx: &'a mut gpui::TestAppContext) -> (gpui::Entity<Workbench>, Receiver<HostMessage>, &'a mut gpui::VisualTestContext) {
        let app_root = Path::new(env!("VSCODE_SRC")).to_path_buf();
        let themes = exthost::scan::scan_extension(&app_root.join("extensions/theme-defaults"), true).unwrap();
        let theme = crate::theme::load_theme(&[themes], "Dark Modern").unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let (workbench, cx) = cx.add_window_view(|_, cx| {
            Workbench::new(theme, app_root.clone(), None, crate::languages::Languages::new(&[]), crate::default_settings(), crate::host_sync::HostSync::new(sender), cx)
        });
        (workbench, receiver, cx)
    }
    #[gpui::test]
    fn an_opened_browser_tab_opens_its_editor_and_reports_its_dto(cx: &mut gpui::TestAppContext) {
        let (workbench, receiver, cx) = browser_workbench(cx);
        let outcome = workbench.update_in(cx, |workbench, window, cx| {
            workbench.handle_browser_request("$openBrowserTab", &[json!("https://example.com/page"), Value::Null, json!({})], window, cx)
        });
        let Outcome::Ready(Ok(dto)) = outcome else { panic!("$openBrowserTab answers the tab's DTO") };
        let id = dto["id"].as_str().unwrap().to_owned();
        assert_eq!(dto["url"], json!("https://example.com/page"));
        assert_eq!(dto["title"], json!("example.com"));
        assert_eq!(dto["favicon"], Value::Null);

        // The editor of `vscode-browser:/<id>` is the group's active one, shown by the tab.
        let (path, shown) = workbench.read_with(cx, |workbench, _| {
            let editor = workbench.editors.active_tab().expect("the browser editor is active");
            (editor.document().path.to_string_lossy().into_owned(), workbench.shows_browser(editor))
        });
        assert_eq!(path, browser_uri::for_id(&id));
        assert!(shown);

        // `sync_browser_tabs` announced the open and the active tab once.
        let messages = host_messages(&receiver, "ExtHostBrowsers");
        assert_eq!(messages.iter().filter(|(method, _)| *method == "$onDidOpenBrowserTab").count(), 1);
        assert!(messages.contains(&("$onDidOpenBrowserTab", vec![json!({ "id": id, "url": "https://example.com/page", "title": "example.com", "favicon": null })])));
        assert!(messages.contains(&("$onDidChangeActiveBrowserTab", vec![json!(id)])));
    }

    #[gpui::test]
    fn the_browser_address_bar_paints_its_value_without_breadcrumbs(cx: &mut gpui::TestAppContext) {
        let (workbench, _receiver, cx) = browser_workbench(cx);
        let id = workbench.update_in(cx, |workbench, window, cx| {
            let Outcome::Ready(Ok(dto)) = workbench.handle_browser_request("$openBrowserTab", &[json!("https://example.com"), Value::Null, json!({})], window, cx) else { panic!("the browser tab opens") };
            dto["id"].as_str().unwrap().to_owned()
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let input = cx.debug_bounds("browser-address-text").expect("the browser address input draws");
        assert!(input.size.width > px(100.), "the input has room for its value: {input:?}");
        assert!(input.size.height > px(0.), "the input has a visible height: {input:?}");
        let (value, caret_x) = workbench.read_with(cx, |workbench, _| {
            let value = workbench.browser_tabs.address_input.value.clone();
            let caret_x = workbench.browser_tabs.address_view.x_of_char(&value, value.chars().count());
            (value, caret_x)
        });
        assert_eq!(value, "https://example.com");
        assert!(caret_x > 0., "the value is shaped for painting, with the caret after its last character");
        assert!(cx.debug_bounds("breadcrumb-item-0").is_none(), "a browser editor has no file breadcrumbs row");

        // CEF's title callback has no URL. Its metadata must not turn the current page back into the empty new-tab
        // state: that is what made the address bar blank after an automation-driven navigation changed the title.
        workbench.update_in(cx, |workbench, window, cx| {
            let data = json!({ "url": "", "title": "Example Domain", "favicon": Value::Null });
            workbench.handle_browser_event(&id, "browser-metadata", &data, window, cx);
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let (url, value) = workbench.read_with(cx, |workbench, _| (workbench.browser_tabs.tabs[0].url.clone(), workbench.browser_tabs.address_input.value.clone()));
        assert_eq!(url, "https://example.com");
        assert_eq!(value, "https://example.com", "a title update preserves the visible address");
    }

    /// The real CEF receiver, not just `handle_browser_event`: empty titles and history changes used to look like
    /// navigations to an empty URL and blanked the bar after some pages loaded.
    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn cef_metadata_and_history_events_preserve_the_address(cx: &mut gpui::TestAppContext) {
        let (workbench, _receiver, cx) = browser_workbench(cx);
        let id = workbench.update_in(cx, |workbench, window, cx| {
            let Outcome::Ready(Ok(dto)) = workbench.handle_browser_request("$openBrowserTab", &[json!("https://example.com/start"), Value::Null, json!({})], window, cx) else { panic!("the browser tab opens") };
            dto["id"].as_str().unwrap().to_owned()
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let events = workbench.update_in(cx, |workbench, window, cx| workbench.cef_events(window, cx));

        for event in [
            app_cef::BrowserEvent::Title { title: String::new() },
            app_cef::BrowserEvent::Favicon { favicon: None },
            app_cef::BrowserEvent::History { can_go_back: true, can_go_forward: false },
        ] {
            events.unbounded_send((id.clone(), event)).unwrap();
            cx.run_until_parked();
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let (url, value) = workbench.read_with(cx, |workbench, _| (workbench.browser_tabs.tabs[0].url.clone(), workbench.browser_tabs.address_input.value.clone()));
            assert_eq!(url, "https://example.com/start");
            assert_eq!(value, "https://example.com/start");
        }
        assert!(workbench.read_with(cx, |workbench, _| workbench.browser_tabs.tabs[0].can_go_back));

        // A real address callback still updates the model and the visible input.
        events.unbounded_send((id.clone(), app_cef::BrowserEvent::Address { url: "https://example.com/next".into() })).unwrap();
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let (url, value) = workbench.read_with(cx, |workbench, _| (workbench.browser_tabs.tabs[0].url.clone(), workbench.browser_tabs.address_input.value.clone()));
        assert_eq!(url, "https://example.com/next");
        assert_eq!(value, "https://example.com/next");

        // A real data-URL preview is not the built-in new-tab document and must not be hidden from the user.
        let preview = "data:text/html,<title>Preview</title>";
        events.unbounded_send((id.clone(), app_cef::BrowserEvent::Address { url: preview.into() })).unwrap();
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let (url, value) = workbench.read_with(cx, |workbench, _| (workbench.browser_tabs.tabs[0].url.clone(), workbench.browser_tabs.address_input.value.clone()));
        assert_eq!(url, preview);
        assert_eq!(value, preview);

        events.unbounded_send((id.clone(), app_cef::BrowserEvent::Address { url: new_tab_page_url(&id) })).unwrap();
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let (url, value) = workbench.read_with(cx, |workbench, _| (workbench.browser_tabs.tabs[0].url.clone(), workbench.browser_tabs.address_input.value.clone()));
        assert_eq!(url, "");
        assert_eq!(value, "", "only the built-in new-tab page keeps the empty placeholder");
    }

    /// The standard Add Tab menu creates an empty browser sibling without a second editor-title +. Switching retains
    /// both native pages, and closing the editor removes exactly that browser and announces it to the extension host.
    #[gpui::test]
    fn the_add_tab_button_adds_switches_and_closes_live_browser_tabs(cx: &mut gpui::TestAppContext) {
        let (workbench, receiver, cx) = browser_workbench(cx);
        let dir = std::env::temp_dir().join(format!("code-gpui-browser-add-tab-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("User")).unwrap();
        std::fs::write(dir.join("User/settings.json"), r#"{ "workbench.editor.newTabButton": true }"#).unwrap();
        workbench.update(cx, |workbench, cx| {
            let settings = config::service::Settings::load(config::registry::Registry::with_extensions(&[]), dir.join("User"), None);
            workbench.settings = std::sync::Arc::new(std::sync::Mutex::new(settings));
            workbench.reload_changed_settings_files(cx);
        });
        let first = workbench.update_in(cx, |workbench, window, cx| {
            let Outcome::Ready(Ok(dto)) = workbench.handle_browser_request("$openBrowserTab", &[json!("https://example.com/first"), Value::Null, json!({})], window, cx) else { panic!("the first browser tab opens") };
            dto["id"].as_str().unwrap().to_owned()
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let active_editor = workbench.update_in(cx, |workbench, window, _| workbench.key_context(window)["activeEditor"].clone());
        assert_eq!(active_editor, json!(BROWSER_EDITOR_ID));
        assert!(cx.debug_bounds("editor-tab-toolbar").is_some(), "browser actions draw in the tab strip");
        assert!(cx.debug_bounds("browser-new-tab").is_none(), "the regular window has no duplicate editor-title +");
        let button = cx.debug_bounds("add-tab").expect("the standard Add Tab button remains");
        cx.simulate_mouse_down(button.center(), gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_up(button.center(), gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let second = workbench.read_with(cx, |workbench, _| {
            assert_eq!(workbench.browser_tabs.tabs.len(), 2);
            assert_eq!(workbench.editors.editors.len(), 2);
            assert!(workbench.shows_browser(workbench.editors.active().unwrap()));
            if webview::supported() {
                assert!(workbench.browser_tabs.tabs.iter().all(|tab| tab.surface.is_some()), "both pages stay alive while the second is active");
            }
            workbench.browser_tabs.tabs[1].id.clone()
        });
        assert_ne!(first, second);
        workbench.update_in(cx, |workbench, window, _| {
            assert!(workbench.browser_tabs.address_focus.is_focused(window));
            assert_eq!(workbench.browser_tabs.address_input.value, "");
            assert_eq!(workbench.browser_tabs.tabs[0].url, "https://example.com/first");
        });

        workbench.update_in(cx, |workbench, _window, cx| {
            workbench.editors.activate(0);
            workbench.editors_changed(cx);
        });
        cx.run_until_parked();
        workbench.read_with(cx, |workbench, _| {
            assert_eq!(workbench.browser_tabs.tabs[0].id, first);
            if webview::supported() {
                assert!(workbench.browser_tabs.tabs.iter().all(|tab| tab.surface.is_some()), "switching back does not recreate either page");
            }
        });

        workbench.update_in(cx, |workbench, window, cx| drop(workbench.close_editors(vec![1], window, cx)));
        cx.run_until_parked();
        workbench.read_with(cx, |workbench, _| {
            assert_eq!(workbench.browser_tabs.tabs.len(), 1);
            assert_eq!(workbench.browser_tabs.tabs[0].id, first);
        });
        let messages = host_messages(&receiver, "ExtHostBrowsers");
        assert!(messages.contains(&("$onDidOpenBrowserTab", vec![json!({ "id": second, "url": "about:blank", "title": "Browser", "favicon": null })])));
        assert!(messages.contains(&("$onDidCloseBrowserTab", vec![json!(second)])));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn cmd_t_opens_a_browser_tab_in_the_active_group(cx: &mut gpui::TestAppContext) {
        let (workbench, _receiver, cx) = browser_workbench(cx);
        workbench.update(cx, |workbench, _| {
            workbench.set_default_keybindings(crate::keybindings::default_keybindings(&[]));
            workbench.set_user_keybindings(Vec::new());
        });
        workbench.update_in(cx, |workbench, window, cx| {
            let outcome = workbench.handle_browser_request("$openBrowserTab", &[json!("https://example.com"), Value::Null, json!({})], window, cx);
            assert!(matches!(outcome, Outcome::Ready(Ok(_))));
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.simulate_keystrokes(&crate::keybindings::primary_keys("secondary-t"));
        cx.run_until_parked();
        workbench.read_with(cx, |workbench, _| {
            assert_eq!(workbench.browser_tabs.tabs.len(), 2);
            assert_eq!(workbench.editors.editors.len(), 2);
            assert!(workbench.shows_browser(workbench.editors.active().unwrap()));
        });
    }

    #[gpui::test]
    fn a_closed_browser_tab_leaves_the_model_and_the_active_follows(cx: &mut gpui::TestAppContext) {
        let (workbench, receiver, cx) = browser_workbench(cx);
        let open = |url: &str, cx: &mut gpui::VisualTestContext| match workbench.update_in(cx, |workbench, window, cx| {
            workbench.handle_browser_request("$openBrowserTab", &[json!(url), Value::Null, json!({})], window, cx)
        }) {
            Outcome::Ready(Ok(dto)) => dto["id"].as_str().unwrap().to_owned(),
            _ => panic!("$openBrowserTab answers the tab's DTO"),
        };
        let first = open("https://example.com/a", cx);
        let second = open("https://example.com/b", cx);
        drop(host_messages(&receiver, "ExtHostBrowsers"));

        // mainThreadBrowsers.ts `$closeBrowserTab` of an unknown id errors; of a known one closes the editor.
        let unknown = workbench.update_in(cx, |workbench, window, cx| workbench.handle_browser_request("$closeBrowserTab", &[json!("nope")], window, cx));
        assert!(matches!(unknown, Outcome::Ready(Err(_))));
        let closed = workbench.update_in(cx, |workbench, window, cx| workbench.handle_browser_request("$closeBrowserTab", &[json!(second)], window, cx));
        assert!(matches!(closed, Outcome::Ready(Ok(_))));
        let (ids, active) = workbench.read_with(cx, |workbench, _| {
            (workbench.browser_tabs.tabs.iter().map(|tab| tab.id.clone()).collect::<Vec<_>>(), workbench.browser_tabs.last_active.clone())
        });
        assert_eq!(ids, vec![first.clone()]);
        // The neighbor editor activates, and the active tab change reports once.
        assert_eq!(active, Some(first.clone()));
        let messages = host_messages(&receiver, "ExtHostBrowsers");
        assert!(messages.contains(&("$onDidCloseBrowserTab", vec![json!(second)])));
        assert!(messages.contains(&("$onDidChangeActiveBrowserTab", vec![json!(first)])));
    }

    #[gpui::test]
    fn a_navigation_updates_the_tabs_state_once(cx: &mut gpui::TestAppContext) {
        let (workbench, receiver, cx) = browser_workbench(cx);
        let Outcome::Ready(Ok(dto)) = workbench.update_in(cx, |workbench, window, cx| {
            workbench.handle_browser_request("$openBrowserTab", &[json!("https://example.com"), Value::Null, json!({})], window, cx)
        }) else {
            panic!("$openBrowserTab answers the tab's DTO")
        };
        let id = dto["id"].as_str().unwrap().to_owned();
        drop(host_messages(&receiver, "ExtHostBrowsers"));

        let navigate = |data: Value, cx: &mut gpui::VisualTestContext| workbench.update_in(cx, |workbench, window, cx| workbench.handle_browser_event(&id, "did-navigate", &data, window, cx));
        navigate(json!({ "url": "https://example.com/next", "title": "Next Page", "favicon": "https://example.com/f.ico" }), cx);
        let messages = host_messages(&receiver, "ExtHostBrowsers");
        assert_eq!(
            messages,
            vec![("$onDidChangeBrowserTabState", vec![json!({ "id": id, "url": "https://example.com/next", "title": "Next Page", "favicon": "https://example.com/f.ico" })])]
        );

        // The same navigation reported twice changes nothing (mainThreadBrowsers.ts' model dedupes too).
        navigate(json!({ "url": "https://example.com/next", "title": "Next Page", "favicon": "https://example.com/f.ico" }), cx);
        assert!(host_messages(&receiver, "ExtHostBrowsers").is_empty());

        // An unknown tab's events are dropped.
        workbench.update_in(cx, |workbench, window, cx| workbench.handle_browser_event("nope", "did-navigate", &json!({ "url": "https://x" }), window, cx));
        assert!(host_messages(&receiver, "ExtHostBrowsers").is_empty());
    }

    #[gpui::test]
    fn cdp_sessions_check_the_tab_and_a_message_closes_them(cx: &mut gpui::TestAppContext) {
        let (workbench, receiver, cx) = browser_workbench(cx);
        let Outcome::Ready(Ok(dto)) = workbench.update_in(cx, |workbench, window, cx| {
            workbench.handle_browser_request("$openBrowserTab", &[json!("https://example.com"), Value::Null, json!({})], window, cx)
        }) else {
            panic!("$openBrowserTab answers the tab's DTO")
        };
        let id = dto["id"].as_str().unwrap().to_owned();
        let request = |method: &str, args: &[Value], cx: &mut gpui::VisualTestContext| workbench.update_in(cx, |workbench, window, cx| workbench.handle_browser_request(method, args, window, cx));

        // extHostBrowsers.ts' `$startCDPSession` of a closed tab fails on the main side.
        assert!(matches!(request("$startCDPSession", &[json!("s1"), json!("nope")], cx), Outcome::Ready(Err(_))));
        assert!(matches!(request("$startCDPSession", &[json!("s1"), json!(id)], cx), Outcome::Ready(Ok(_))));
        assert!(matches!(request("$closeCDPSession", &[json!("s1")], cx), Outcome::Ready(Ok(_))));

        // No CDP transport: a sent message closes the session, as the target's destruction would.
        drop(host_messages(&receiver, "ExtHostBrowsers"));
        assert!(matches!(request("$sendCDPMessage", &[json!("s1"), json!({ "id": 1, "method": "Page.navigate" })], cx), Outcome::Ready(Ok(_))));
        assert_eq!(host_messages(&receiver, "ExtHostBrowsers"), vec![("$onCDPSessionClosed", vec![json!("s1")])]);

        assert!(matches!(request("$bogus", &[], cx), Outcome::Ready(Err(_))));
    }
}

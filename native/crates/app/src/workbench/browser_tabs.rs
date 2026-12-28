//! mainThreadBrowsers.ts and browserEditorInput.ts: the proposed `browser` API's browser tabs as editors of a
//! group, each a `Webview` that loads the tab's URL itself instead of an extension's host page (the port's own
//! webview stack, not upstream's WebContentsView — port/notes.md "Integrated browser reopened for cfly.cfactory").

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

#[cfg(target_os = "macos")]
use futures::StreamExt as _;
#[cfg(target_os = "macos")]
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::{Bounds, Context, Div, Pixels, Window, canvas, div, prelude::*};
use serde_json::{Value, json};

use super::Workbench;
use super::browser_uri;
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

#[derive(Default)]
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
            #[cfg(target_os = "macos")]
            BrowserSurface::Cef(_) => None,
        }
    }

    fn reattach(&mut self, window: &mut Window, cx: &mut gpui::App) -> bool {
        match self {
            BrowserSurface::Webview(webview) => webview.reattach(window, cx),
            // The CEF browser view is placed, not drawn as a GPUI element: nothing to rebuild per window.
            #[cfg(target_os = "macos")]
            BrowserSurface::Cef(_) => true,
        }
    }

    fn place_token(&self) -> BrowserPlace {
        match self {
            BrowserSurface::Webview(webview) => BrowserPlace::Webview(webview.view()),
            #[cfg(target_os = "macos")]
            BrowserSurface::Cef(browser) => BrowserPlace::Cef(browser.clone()),
        }
    }
}

enum BrowserPlace {
    Webview(webview::View),
    #[cfg(target_os = "macos")]
    Cef(CefBrowserView),
}

impl BrowserPlace {
    fn place(&self, window: &mut Window, bounds: Bounds<Pixels>, cx: &mut gpui::App) {
        match self {
            BrowserPlace::Webview(view) => webview::place(view, window, bounds, cx),
            #[cfg(target_os = "macos")]
            BrowserPlace::Cef(browser) => browser.place(window, bounds),
        }
    }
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
                self.close_group_if_empty(group);
                self.editors_changed(cx);
                Outcome::done()
            }
            "$startCDPSession" => {
                let (session_id, browser_id) = (arg(0).as_str().unwrap_or_default().to_owned(), arg(1).as_str().unwrap_or_default().to_owned());
                let Some(tab) = self.browser_tabs.tabs.iter().find(|tab| tab.id == browser_id) else {
                    return Outcome::Ready(Err(crate::commands::error_value(&format!("Unknown browser id: {browser_id}"))));
                };
                let browser_url = tab.url.clone();
                // CEF's remote-debugging port gives a real CDP transport (mainThreadBrowsers.ts
                // `$startCDPSession`); the webview fallback keeps accepting and closing on send.
                #[cfg(target_os = "macos")]
                if app_cef::supported() {
                    // The page target must exist before the session's first `Target.getTargets`:
                    // the frame hook may not have run since the tab opened.
                    self.update_browser_tabs(window, cx);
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

    /// mainThreadBrowsers.ts `$openBrowserTab`: a tab of `id` opens as a browser editor in the group of the
    /// view column and, unless `preserveFocus`, takes the focus. The reply waits for `sync_browser_tabs`' DTO,
    /// as upstream awaits the editor's open and tracks the input.
    fn open_browser_tab(&mut self, url: Value, view_column: Value, options: Value, window: &mut Window, cx: &mut Context<Self>) -> Outcome {
        let id = crate::debug::generate_uuid();
        let path = PathBuf::from(browser_uri::for_id(&id));
        let document = TextDocument::from_text(browser_uri::SCHEME, &path, "", "utf8".into(), None, &self.languages, &self.settings.lock().unwrap());
        let tab = BrowserTab {
            id: id.clone(),
            url: url.as_str().unwrap_or_default().to_owned(),
            title: String::new(),
            favicon: None,
            surface: None,
            bounds: Rc::default(),
            covered: false,
            announced: false,
        };
        self.browser_tabs.tabs.push(tab);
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
        self.open_in_group(target, preserve_focus, |workbench| workbench.editors.open(document, false));
        self.editors_changed(cx);
        // Upstream's `_openBrowserTab` materializes the browser view with the editor; the frame
        // hook's `update_browser_tabs` may not run before `startCDPSession` needs the page target.
        self.update_browser_tabs(window, cx);
        if !preserve_focus {
            self.focus_browser_tab(&id, window, cx);
        }
        // mainThreadBrowsers.ts replies with the tracked input's DTO once the editor opened.
        Outcome::Ready(Ok(self.browser_dto(&id).unwrap_or(Value::Null)))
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

    /// The body of a browser editor: an empty box the native view is placed over once laid out, as
    /// `webview_editor_body` is a webview panel's.
    pub(super) fn browser_editor_body(&mut self, shown: &(String, PathBuf, u32), window: &mut Window, cx: &mut Context<Self>) -> Div {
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
        div()
            .flex_1()
            .min_h_0()
            .relative()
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
            .children(element.map(|element| div().key_context("Webview").absolute().top_0().left_0().size_full().child(element)))
    }

    /// Run from `update_webview_panels`: the shown tab's webview exists, the others hide or are released, as
    /// upstream's browserViewWorkbenchService creates a browser view for the visible editor only.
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
                (Some(surface), true) if tab.covered => surface.hide(),
                (Some(_), false) => tab.surface = None,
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
                                workbench.close_group_if_empty(group);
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
                    let data = json!({
                        "url": event.url,
                        "title": event.title,
                        "favicon": event.favicon,
                    });
                    workbench.handle_browser_event(&id, "did-navigate", &data, window, cx);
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
        let url = tab.url.clone();
        let tab_id = tab.id.clone();
        #[cfg(target_os = "macos")]
        if app_cef::supported() {
            let events = self.cef_events(window, cx);
            let bounds = self.default_browser_bounds(window, cx);
            let browser_id = tab_id.clone();
            let on_event = move |event: app_cef::BrowserEvent| {
                let _ = events.unbounded_send((browser_id.clone(), event));
            };
            let Some(browser) = CefBrowserView::new(window, cx, &url, bounds, on_event) else { return };
            let Some(tab) = self.browser_tab_mut(id) else { return };
            tab.surface = Some(BrowserSurface::Cef(browser));
            return;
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
            "did-navigate" | "did-navigate-in-page" => {
                let mut changed = false;
                if let Some(url) = data["url"].as_str().filter(|url| tab.url != *url) {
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

//! The CDP broker of the integrated browser: it bridges the extension host's raw CDP requests
//! (`$startCDPSession`/`$sendCDPMessage` of extHostBrowsers.ts) to CEF's remote-debugging endpoint,
//! upstream's `CDPBrowserProxy` role (common/cdp/proxy.ts over Electron's debugger; the port's
//! transport is a websocket to the browser endpoint of `http://127.0.0.1:9222`, port/notes.md
//! "Integrated browser reopened for cfly.cfactory").
//!
//! One websocket to the browser target serves every session of a tab. The proxy answers the
//! browser-level protocol itself (`Target.getTargets`, `attachToBrowserTarget`, the page-only
//! guards of `activateTarget`/`getWindowForTarget`) and forwards page-domain commands to CEF,
//! routing flat sessions by `sessionId` like upstream's group. Synthetic browser sessions
//! (`browser-session-*`) are local emulations: CEF knows nothing of them. Target lifecycle events
//! pass through with `vscodeBrowserViewId` injected (upstream's group stamps its view id; CEF has
//! no equivalent). A reader loop pushes responses and events on a channel the workbench drains on
//! the window's executor, next to the webview bridge's events.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpStream;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::Message;

/// CEF's remote-debugging endpoint (`platform.rs` `remote_debugging_port`).
const CDP_PORT: u16 = 9222;

/// A message from the browser to the workbench.
#[derive(Debug)]
pub enum CdpEvent {
    /// `$onCDPSessionMessage(sessionId, message)`: a response or event of the extension's session.
    Message(String, Value),
    /// The tab's page target was destroyed (`Target.targetDestroyed`): the workbench closes the
    /// tab's editor, as upstream's group disposal closes the view (golden-scenario closeTarget).
    TabGone(String),
}

/// A live CDP session: messages the workbench sends go to `commands`, and the session thread's
/// events come back on the shared channel of the broker.
struct Session {
    commands: Sender<Value>,
}

/// Stable view-id → CEF page-target assignments shared by every session thread. URL-only lookup is ambiguous when
/// two tabs show the same site; once assigned, another view can never adopt the same page target.
#[derive(Default)]
struct TargetAssignments {
    by_view: HashMap<String, String>,
}

type SharedTargetAssignments = Arc<Mutex<TargetAssignments>>;

/// The broker owns one proxy thread per extension session, each with its own websocket to CEF's
/// browser endpoint (upstream's per-connection group proxy).
pub struct CdpBroker {
    sessions: HashMap<String, Session>,
    events: Sender<CdpEvent>,
    receiver: Receiver<CdpEvent>,
    /// The browser target's title, the product name the workbench reports (upstream's browser
    /// target carries it).
    browser_title: String,
    assignments: SharedTargetAssignments,
}

impl CdpBroker {
    pub fn new(browser_title: &str) -> Self {
        let (events, receiver) = channel();
        Self {
            sessions: HashMap::new(),
            events,
            receiver,
            browser_title: browser_title.to_owned(),
            assignments: Arc::default(),
        }
    }

    /// The channel end the workbench drains on the window's executor.
    pub fn take_receiver(&mut self) -> Receiver<CdpEvent> {
        let (_keep, receiver) = channel();
        std::mem::replace(&mut self.receiver, receiver)
    }

    /// Start a session on the tab's browser group (`$startCDPSession` of mainThreadBrowsers.ts).
    /// `browser_url` matches the tab's page against the target list and `view_id` stamps
    /// `vscodeBrowserViewId`; the thread does the lookup, so an unreachable endpoint fails the
    /// session asynchronously, not the call.
    pub fn start_session(&mut self, session_id: &str, browser_url: &str, view_id: &str) -> anyhow::Result<()> {
        if self.sessions.contains_key(session_id) {
            return Ok(());
        }
        let (commands, commands_rx) = channel::<Value>();
        let events = self.events.clone();
        let session_id = session_id.to_owned();
        let url = browser_url.to_owned();
        let view_id = view_id.to_owned();
        let browser_title = self.browser_title.clone();
        let assignments = self.assignments.clone();
        let thread_id = session_id.clone();
        std::thread::Builder::new()
            .name(format!("cdp-{session_id}"))
            .spawn(move || run_session(&url, &view_id, &browser_title, assignments, commands_rx, events, thread_id))?;
        self.sessions.insert(session_id, Session { commands });
        Ok(())
    }

    /// `$sendCDPMessage`: forward the raw CDP request; a dead socket closes the session.
    pub fn send(&mut self, session_id: &str, message: Value) -> anyhow::Result<()> {
        let Some(session) = self.sessions.get(session_id) else {
            anyhow::bail!("Unknown CDP session: {session_id}");
        };
        if session.commands.send(message).is_err() {
            self.close(session_id);
            anyhow::bail!("CDP session {session_id} is closed");
        }
        Ok(())
    }

    /// `$closeCDPSession` and the teardown of a closed tab.
    pub fn close(&mut self, session_id: &str) {
        // Dropping the sender ends the session thread's loop.
        self.sessions.remove(session_id);
    }
}



// ---------------------------------------------------------------------------
// The proxy (upstream's CDPBrowserProxy, common/cdp/proxy.ts)
// ---------------------------------------------------------------------------

/// JSON-RPC error codes of upstream's `CDPErrorCode` (common/cdp/types.ts).
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const SERVER_ERROR: i64 = -32000;

/// Internal command ids start here, far above the extension's own sequential ids. Chromium's CDP
/// dispatcher rejects ids outside the int32 range ("Message must have integer 'id' property"), so
/// this stays under 2^31.
const INTERNAL_BASE: u64 = 1 << 30;

/// The id of the connection's implicit root session, which needs no attach (`ROOT_SESSION_ID`).
const ROOT_SESSION_ID: &str = "";

/// The session's side of the proxy state (upstream's maps on `CDPBrowserProxy`).
struct Proxy {
    /// The tab's page url at session start, matching the target list (`browser_url`).
    tab_url: String,
    /// Stamped into forwarded targetInfos as `vscodeBrowserViewId`.
    view_id: String,
    /// The tab's page target, resolved lazily from discovery and shared with the broker's other sessions.
    tab_target: Option<String>,
    assignments: SharedTargetAssignments,
    /// Every target the browser endpoint announced, by targetId.
    /// The browser target's title (the product name).
    browser_title: String,
    targets: HashMap<String, Value>,
    /// Flat sessions CEF created, sessionId -> (targetId, requester session or `None` for root).
    sessions: HashMap<String, (String, Option<String>)>,
    /// Synthetic browser sessions of `Target.attachToBrowserTarget`.
    browser_sessions: HashSet<String>,
    /// Sessions subscribed to target discovery (`""` is the root session).
    discover: Vec<String>,
    /// Explicit attaches awaiting CEF's response, in request order (requester, targetId).
    pending_attach: VecDeque<(Option<String>, String)>,
    /// Extension ids of `Target.attachToTarget` forwards, for the response's session bookkeeping.
    attach_ids: HashMap<u64, ()>,
    /// Extension ids of `Target.closeTarget` forwards, id → targetId: an error becomes
    /// `{ success: false }`; a page's success is held until the teardown burst flushes.
    close_ids: HashMap<u64, String>,
    /// A page's in-flight `Target.closeTarget`: the response and the burst's events, flushed in
    /// upstream's order (proxy.ts `handleTargetCloseTarget` awaits the Electron close, so the
    /// teardown events all land before `{ success: true }`).
    closing: Option<Closing>,
    /// Non-page targets seen blank and not yet announced: CEF reports a worker's `targetCreated`
    /// with empty title/url, then a filled `targetInfoChanged` — upstream's Electron tree reports
    /// creation with the worker's url, so the announce defers to the fill.
    pending_create: HashSet<String>,
    /// The seed `Target.getTargets` response landed: the target map reflects the browser, so
    /// extension commands may be answered (upstream resolves the session only after discovery).
    seeded: bool,
    next_internal: u64,
    next_browser_session: u64,
}

/// The held state of a page's `Target.closeTarget` while CEF tears the tree down.
struct Closing {
    /// The page target being closed.
    page: String,
    /// The held `{ success: true }` response, flushed last.
    response: Value,
    /// Child targets (workers, iframes) of the page still awaiting `Target.targetDestroyed`.
    pending_children: HashSet<String>,
    /// Targets of the burst already reported destroyed, the dedupe (the target stays in `targets`
    /// until the flush, so a detach that arrives after its destroy still has info to announce).
    destroyed: HashSet<String>,
    /// The page's own `Target.targetDestroyed` arrived.
    page_destroyed: bool,
    /// The page's own `Target.detachedFromTarget` arrived (CEF sends it after the destroys, so the
    /// flush waits for it to keep the page's detach cluster in order).
    page_detached: bool,
    /// Teardown events of the burst, (target id, kind rank, routed event). Kind ranks order a
    /// target's cluster: `targetInfoChanged` (0), `detachedFromTarget` (1), `targetDestroyed` (2).
    buffered: Vec<(String, u32, CdpEvent)>,
    /// First-detach order of the burst's targets: upstream fires one target's `onClose` cluster
    /// at a time, children before the page (worker dies first).
    detach_order: Vec<String>,
}

/// What the proxy does with an extension's request.
enum Route {
    /// Answer locally. The events precede the response, as upstream's handlers fire
    /// `Target.targetCreated` for existing targets before `setDiscoverTargets` returns.
    Respond(Value),
    /// Answer locally with events emitted first (`Target.setDiscoverTargets` replay).
    RespondWithEvents(Vec<Value>, Value),
    /// Forward to CEF, keeping `sessionId` only when it names a real (target) session.
    Forward,
    /// Forward and record bookkeeping (`Target.attachToTarget`/`Target.closeTarget`).
    ForwardTracked,
}

impl Proxy {
    #[cfg(test)]
    fn new(tab_url: &str, view_id: &str, browser_title: &str) -> Self {
        Self::with_assignments(tab_url, view_id, browser_title, Arc::default())
    }

    fn with_assignments(tab_url: &str, view_id: &str, browser_title: &str, assignments: SharedTargetAssignments) -> Self {
        let tab_target = assignments.lock().unwrap().by_view.get(view_id).cloned();
        Self {
            tab_url: tab_url.to_owned(),
            view_id: view_id.to_owned(),
            browser_title: browser_title.to_owned(),
            tab_target,
            assignments,
            targets: HashMap::new(),
            sessions: HashMap::new(),
            browser_sessions: HashSet::new(),
            discover: Vec::new(),
            pending_attach: VecDeque::new(),
            attach_ids: HashMap::new(),
            close_ids: HashMap::new(),
            closing: None,
            pending_create: HashSet::new(),
            seeded: false,
            next_internal: INTERNAL_BASE,
            next_browser_session: 0,
        }
    }

    /// The synthetic browser target of `Target.attachToBrowserTarget` (upstream's browserTarget
    /// targetInfo: type `browser`, empty title and url, attached).
    fn browser_target_info(&self) -> Value {
        json!({
            "targetId": "browser",
            "type": "browser",
            "title": self.browser_title,
            "url": "",
            "attached": true,
            "canAccessOpener": false,
        })
    }

    /// A targetInfo with the view id stamped, as upstream's group stamps `vscodeBrowserViewId`.
    fn inject(&self, info: &Value) -> Value {
        let mut info = info.clone();
        info["vscodeBrowserViewId"] = json!(self.view_id);
        // `attached` as upstream's `targetInfo` reports it (browserViewCDPTarget.ts: `attached:
        // this._sessions.size > 0`): the proxy's own registry decides, so a replayed pre-attach
        // target and the change synthesized beside an attach show `false`, the change beside an
        // attach shows `true` once the session is registered, and a dying target's final change
        // (after its detach) shows `false`.
        let attached = info["targetId"]
            .as_str()
            .is_some_and(|target_id| self.sessions.values().any(|(target, _)| target == target_id));
        info["attached"] = json!(attached);
        info
    }

    /// Whether a target belongs to this tab's group: its page, and any non-page target parented to
    /// it (workers and iframes of the page; other tabs' pages are excluded, upstream's per-group
    /// listing, and a standalone target like an extension's service worker belongs to no tab).
    fn in_group(&self, info: &Value) -> bool {
        if info["type"].as_str() != Some("page") {
            return match &self.tab_target {
                Some(tab) => info["parentId"].as_str() == Some(tab.as_str()),
                None => false,
            };
        }
        match &self.tab_target {
            Some(tab) => info["targetId"].as_str() == Some(tab.as_str()),
            None => {
                let id = info["targetId"].as_str().unwrap_or_default();
                self.url_matches(info["url"].as_str().unwrap_or_default()) && self.target_available(id)
            }
        }
    }

    fn url_matches(&self, url: &str) -> bool {
        url == self.tab_url || (self.tab_url.is_empty() && url == "about:blank")
    }

    fn target_available(&self, target_id: &str) -> bool {
        self.assignments.lock().unwrap().by_view.iter().all(|(view, assigned)| view == &self.view_id || assigned != target_id)
    }

    /// Resolve this view's page from the targets seen so far. Exact URL matches win; an initially blank CEF target
    /// is safe only when it is the sole unassigned candidate. Assignment is shared, so duplicate URLs and multiple
    /// empty tabs still produce distinct sessions instead of every session attaching to the first page.
    fn resolve_tab(&mut self) {
        if self.tab_target.is_some() {
            return;
        }
        // Selection and insertion are one critical section: two session threads that start together for duplicate
        // URLs must not both observe the same target as available.
        let mut assignments = self.assignments.lock().unwrap();
        if let Some(target) = assignments.by_view.get(&self.view_id).cloned() {
            self.tab_target = Some(target);
            return;
        }
        let mut pages: Vec<(String, String)> = self
            .targets
            .values()
            .filter(|info| info["type"].as_str() == Some("page"))
            .filter_map(|info| Some((info["targetId"].as_str()?.to_owned(), info["url"].as_str().unwrap_or_default().to_owned())))
            .filter(|(target, _)| assignments.by_view.values().all(|assigned| assigned != target))
            .collect();
        pages.sort();
        let exact = pages.iter().find(|(_, url)| self.url_matches(url)).map(|(target, _)| target.clone());
        let blank = pages.iter().filter(|(_, url)| url.is_empty()).map(|(target, _)| target.clone()).collect::<Vec<_>>();
        let target = exact.or_else(|| (blank.len() == 1).then(|| blank[0].clone()));
        if let Some(target) = target {
            assignments.by_view.insert(self.view_id.clone(), target.clone());
            self.tab_target = Some(target);
        }
    }

    fn error(id: &Value, session_id: Option<&str>, code: i64, message: impl Into<String>) -> Value {
        let mut response = json!({ "id": id, "error": { "code": code, "message": message.into() } });
        if let Some(session_id) = session_id {
            response["sessionId"] = json!(session_id);
        }
        response
    }

    fn result(id: &Value, session_id: Option<&str>, result: Value) -> Value {
        let mut response = json!({ "id": id, "result": result });
        if let Some(session_id) = session_id {
            response["sessionId"] = json!(session_id);
        }
        response
    }

    /// Route and answer an extension request (`CDPBrowserProxy.sendCommand`): target sessions take
    /// page-domain commands verbatim; the root and browser sessions go through the handler table.
    fn on_request(&mut self, request: &Value) -> Route {
        let method = request["method"].as_str().unwrap_or_default();
        let session_id = request["sessionId"].as_str();
        let id = request["id"].clone();
        let browser_level = method.starts_with("Browser.") || method.starts_with("Target.");

        if let Some(session_id) = session_id
            && !self.sessions.contains_key(session_id)
            && !self.browser_sessions.contains(session_id)
        {
            return Route::Respond(Self::error(&id, Some(session_id), SERVER_ERROR, format!("Session not found: {session_id}")));
        }
        if session_id.is_some_and(|s| self.sessions.contains_key(s)) && !browser_level {
            return Route::Forward;
        }

        let params = &request["params"];
        match method {
            "Target.attachToBrowserTarget" => {
                if session_id.is_some() {
                    return Route::Respond(Self::error(&id, session_id, INVALID_PARAMS, "This implementation only supports attachToBrowserTarget from the root session"));
                }
                self.next_browser_session += 1;
                let browser_session = format!("browser-session-{:x}-{}", std::process::id(), self.next_browser_session);
                self.browser_sessions.insert(browser_session.clone());
                // proxy.ts `handleTargetAttachToBrowserTarget`: the attach is announced on the
                // requesting (root) session before the response carries the session id.
                let event = json!({ "method": "Target.attachedToTarget", "params": { "sessionId": browser_session, "targetInfo": self.browser_target_info(), "waitingForDebugger": false } });
                Route::RespondWithEvents(vec![event], Self::result(&id, None, json!({ "sessionId": browser_session })))
            }
            "Target.setDiscoverTargets" => {
                // A target session has no discovery of its own at the browser level (upstream's
                // `Session not found`); root and browser sessions subscribe locally — CEF's own
                // discovery is always on for this connection, and events are gated on this list.
                let subscriber = session_id.unwrap_or(ROOT_SESSION_ID).to_owned();
                if session_id.is_some() && !self.browser_sessions.contains(&subscriber) {
                    return Route::Respond(Self::error(&id, session_id, SERVER_ERROR, format!("Session not found: {}", session_id.unwrap_or_default())));
                }
                let discover = params["discover"].as_bool().unwrap_or(false);
                if discover && !self.discover.contains(&subscriber) {
                    self.discover.push(subscriber.clone());
                    // Upstream announces all existing targets to a new discoverer
                    // (handleTargetSetDiscoverTargets): the targetCreated events precede the
                    // response, as sendEvent fires before the handler returns.
                    let to = (subscriber != ROOT_SESSION_ID).then_some(subscriber.as_str());
                    let events: Vec<Value> = self
                        .targets
                        .values()
                        .filter(|info| self.in_group(info))
                        .map(|info| {
                            let mut event = json!({ "method": "Target.targetCreated", "params": { "targetInfo": self.inject(info) } });
                            match to {
                                Some(session) => event["sessionId"] = json!(session),
                                None => {}
                            }
                            event
                        })
                        .collect();
                    return Route::RespondWithEvents(events, Self::result(&id, session_id, json!({})));
                }
                if !discover {
                    self.discover.retain(|s| s != &subscriber);
                }
                Route::Respond(Self::result(&id, session_id, json!({})))
            }
            "Target.getTargets" => {
                let target_infos: Vec<Value> = self.targets.values().filter(|info| self.in_group(info)).map(|info| self.inject(info)).collect();
                Route::Respond(Self::result(&id, session_id, json!({ "targetInfos": target_infos })))
            }
            "Target.getTargetInfo" => {
                let target_id = params["targetId"].as_str().map(str::to_owned).or_else(|| session_id.and_then(|s| self.sessions.get(s).map(|(t, _)| t.clone())));
                match target_id {
                    None => Route::Respond(Self::result(&id, session_id, json!({ "targetInfo": self.browser_target_info() }))),
                    Some(target_id) => match self.targets.get(&target_id) {
                        Some(info) => Route::Respond(Self::result(&id, session_id, json!({ "targetInfo": self.inject(info) }))),
                        None => Route::Respond(Self::error(&id, session_id, SERVER_ERROR, "Unable to resolve target")),
                    },
                }
            }
            "Target.attachToTarget" => {
                if params["flatten"].as_bool() != Some(true) {
                    return Route::Respond(Self::error(&id, session_id, INVALID_PARAMS, "This implementation only supports attachToTarget with flatten=true"));
                }
                let target_id = params["targetId"].as_str().unwrap_or_default();
                if !self.targets.contains_key(target_id) {
                    return Route::Respond(Self::error(&id, session_id, SERVER_ERROR, "Unable to resolve target"));
                }
                self.pending_attach.push_back((session_id.map(str::to_owned), target_id.to_owned()));
                if let Some(id) = id.as_u64() {
                    self.attach_ids.insert(id, ());
                }
                Route::ForwardTracked
            }
            "Target.detachFromTarget" => {
                let detach = params["sessionId"].as_str().unwrap_or_default();
                if self.browser_sessions.contains(detach) {
                    self.browser_sessions.remove(detach);
                    self.discover.retain(|s| s != detach);
                    return Route::Respond(Self::result(&id, session_id, json!({})));
                }
                if !self.sessions.contains_key(detach) {
                    return Route::Respond(Self::error(&id, session_id, SERVER_ERROR, format!("Session not found: {detach}")));
                }
                Route::Forward
            }
            "Target.setAutoAttach" => {
                // A target session's auto-attach is CEF's own (upstream delegates to the
                // connection); the root's is emulated by discovery plus CEF's native attach.
                if session_id.is_some_and(|s| self.sessions.contains_key(s)) {
                    return Route::Forward;
                }
                if params["flatten"].as_bool() != Some(true) {
                    return Route::Respond(Self::error(&id, session_id, INVALID_PARAMS, "This implementation only supports auto-attach with flatten=true"));
                }
                Route::Forward
            }
            "Target.activateTarget" => {
                let target_id = params["targetId"].as_str().unwrap_or_default();
                match self.targets.get(target_id) {
                    None => Route::Respond(Self::error(&id, session_id, SERVER_ERROR, "Unable to resolve target")),
                    Some(info) if info["type"].as_str() != Some("page") => {
                        Route::Respond(Self::error(&id, session_id, SERVER_ERROR, "Can only activate BrowserView page targets"))
                    }
                    _ => Route::Forward,
                }
            }
            "Target.closeTarget" => {
                if let Some(id) = id.as_u64() {
                    self.close_ids.insert(id, params["targetId"].as_str().unwrap_or_default().to_owned());
                }
                Route::ForwardTracked
            }
            "Target.createTarget" | "Target.createBrowserContext" | "Target.disposeBrowserContext" | "Target.getBrowserContexts" | "Browser.getVersion" => Route::Forward,
            "Browser.getWindowForTarget" => {
                let target_id = session_id.and_then(|s| self.sessions.get(s).map(|(t, _)| t.clone())).or_else(|| params["targetId"].as_str().map(str::to_owned));
                match target_id.and_then(|t| self.targets.get(&t).cloned()) {
                    None => Route::Respond(Self::error(&id, session_id, SERVER_ERROR, "Unable to resolve target")),
                    Some(info) if info["type"].as_str() != Some("page") => {
                        Route::Respond(Self::error(&id, session_id, SERVER_ERROR, "Can only get window for BrowserView page targets"))
                    }
                    _ => Route::Forward,
                }
            }
            // Upstream's no-op stubs (browserViewGroup never lets CDP close the window).
            "Browser.close" | "Browser.setWindowBounds" | "Browser.resetPermissions" | "Browser.setDownloadBehavior" | "Browser.addPrivacySandboxCoordinatorKeyConfig"
            | "Browser.addPrivacySandboxEnrollmentOverride" => Route::Respond(Self::result(&id, session_id, json!({}))),
            _ => Route::Respond(Self::error(&id, session_id, METHOD_NOT_FOUND, format!("Method not found: {method}"))),
        }
    }

    /// An event for the extension: `to` is the routing session (`None` for the root session).
    fn emit(&self, to: Option<&str>, mut event: Value) -> CdpEvent {
        match to {
            Some(session_id) => event["sessionId"] = json!(session_id),
            None => {
                if let Some(object) = event.as_object_mut() {
                    object.remove("sessionId");
                }
            }
        }
        // The thread owns the extension session's id; the workbench tags the message with it.
        CdpEvent::Message(String::new(), event)
    }

    /// Announce a target to the discovery subscribers (`registerTarget`'s targetCreated).
    fn announce_created(&mut self, info: &Value) -> Vec<CdpEvent> {
        if !self.in_group(info) {
            return Vec::new();
        }
        let info = self.inject(info);
        self.discover
            .iter()
            .map(|subscriber| {
                let to = (subscriber != ROOT_SESSION_ID).then_some(subscriber.as_str());
                self.emit(to, json!({ "method": "Target.targetCreated", "params": { "targetInfo": info.clone() } }))
            })
            .collect()
    }

    /// The `Target.targetInfoChanged` upstream's proxy synthesizes when a target's first session
    /// attaches or its last detaches (browserViewCDPTarget.ts `notifySessionCreated`/session
    /// `onClose` fire `targetInfo` with the recomputed `attached`), from the stored info.
    fn announce_attachment_change(&self, target_id: &str) -> Vec<CdpEvent> {
        let Some(stored) = self.targets.get(target_id) else { return Vec::new() };
        if !self.in_group(stored) {
            return Vec::new();
        }
        let info = self.inject(stored);
        self.discover
            .iter()
            .map(|subscriber| {
                let to = (subscriber != ROOT_SESSION_ID).then_some(subscriber.as_str());
                self.emit(to, json!({ "method": "Target.targetInfoChanged", "params": { "targetInfo": info.clone() } }))
            })
            .collect()
    }

    /// Record a target from the wire and try to resolve this view's page.
    fn note_target(&mut self, info: &Value) {
        self.record_target(info);
        self.resolve_tab();
    }

    /// Insert without resolving: a seed list is resolved only after all its entries are present, so its first blank
    /// entry cannot win before the other tabs are known.
    fn record_target(&mut self, info: &Value) {
        if let Some(target_id) = info["targetId"].as_str() {
            self.targets.insert(target_id.to_owned(), info.clone());
        }
    }

    /// Handle a message from CEF: bookkeeping, then the events to forward.
    fn on_native(&mut self, message: &Value) -> Vec<CdpEvent> {
        let mut out = Vec::new();
        // Responses: internal ones are consumed; the extension's pass through with tracking.
        if let Some(id) = message["id"].as_u64() {
            if id >= INTERNAL_BASE {
                if let Some(target_infos) = message["result"]["targetInfos"].as_array() {
                    let infos: Vec<Value> = target_infos.to_vec();
                    for info in &infos {
                        self.record_target(info);
                    }
                    self.resolve_tab();
                    for info in &infos {
                        out.extend(self.announce_created(info));
                    }
                    // The seed listing completes discovery: the map is safe to answer from.
                    self.seeded = true;
                }
                return out;
            }
            if self.attach_ids.remove(&id).is_some()
                && let Some(session) = message["result"]["sessionId"].as_str()
                // CEF's `attachedToTarget` event usually registered the session already (and
                // consumed its `pending_attach` entry); this insert is the fallback for a build
                // that answers without the event, so a known session is left untouched.
                && !self.sessions.contains_key(session)
            {
                let (_, target_id) = self.pending_attach.front().cloned().unwrap_or_default();
                let requester = self.pending_attach.front().and_then(|(r, _)| r.clone());
                self.sessions.insert(session.to_owned(), (target_id, requester));
            }
            if let Some(target_id) = self.close_ids.remove(&id) {
                if message["error"].is_object() {
                    // Upstream's closeTarget catches every failure into `{ success: false }`.
                    return vec![self.emit(None, json!({ "id": id, "result": { "success": false } }))];
                }
                // proxy.ts `handleTargetCloseTarget` awaits the Electron close, so the tree's
                // teardown events all precede `{ success: true }`: a page's response is held and
                // flushed with the burst (`flush_closing`); anything else passes straight through.
                let is_page = self.targets.get(&target_id).is_some_and(|info| info["type"].as_str() == Some("page"));
                if is_page {
                    let pending_children: HashSet<String> = self
                        .targets
                        .values()
                        .filter(|info| info["parentId"].as_str() == Some(target_id.as_str()))
                        .filter_map(|info| info["targetId"].as_str().map(str::to_owned))
                        .collect();
                    self.closing = Some(Closing { page: target_id, response: message.clone(), pending_children, destroyed: HashSet::new(), page_destroyed: false, page_detached: false, buffered: Vec::new(), detach_order: Vec::new() });
                    return Vec::new();
                }
            }
            return vec![CdpEvent::Message(String::new(), message.clone())];
        }

        // A closing page's teardown burst is buffered and replayed in upstream's cluster order.
        if self.closing.is_some()
            && let Some(events) = self.buffer_closing_event(message)
        {
            return events;
        }

        match message["method"].as_str().unwrap_or_default() {
            "Target.targetCreated" => {
                let info = message["params"]["targetInfo"].clone();
                // CEF reports a target's creation once per agent: a repeat of a known target is
                // dropped (upstream's `registerTarget` is idempotent by targetId).
                if info["targetId"].as_str().is_some_and(|id| self.targets.contains_key(id)) {
                    return out;
                }
                self.note_target(&info);
                // CEF announces a worker blank (no title/url), then fills it in a
                // `targetInfoChanged`; upstream's Electron tree announces creation with the url
                // already set, so a blank non-page creation defers to the fill (`pending_create`).
                let blank = info["url"].as_str().unwrap_or_default().is_empty();
                if info["type"].as_str() != Some("page") && blank {
                    if let Some(id) = info["targetId"].as_str() {
                        self.pending_create.insert(id.to_owned());
                    }
                } else {
                    out.extend(self.announce_created(&info));
                }
            }
            "Target.targetInfoChanged" => {
                let info = message["params"]["targetInfo"].clone();
                let target_id = info["targetId"].as_str().unwrap_or_default().to_owned();
                let previous_url = self.targets.get(&target_id).and_then(|old| old["url"].as_str()).unwrap_or_default().to_owned();
                let new_url = info["url"].as_str().unwrap_or_default().to_owned();
                self.note_target(&info);
                if self.pending_create.remove(&target_id) {
                    // The fill of a deferred creation: announce the created target with its url.
                    out.extend(self.announce_created(&info));
                } else if new_url != previous_url && self.in_group(&info) {
                    // A url change is a real info change; CEF also churns title-only changes (a
                    // page's document title), which upstream's url-derived title never produces,
                    // so only a url change is forwarded (browserViewCDPTarget.ts fires on either).
                    let info = self.inject(&info);
                    for subscriber in self.discover.clone() {
                        let to = (subscriber != ROOT_SESSION_ID).then_some(subscriber.as_str());
                        out.push(self.emit(to, json!({ "method": "Target.targetInfoChanged", "params": { "targetInfo": info.clone() } })));
                    }
                }
            }
            "Target.targetDestroyed" => {
                let target_id = message["params"]["targetId"].as_str().unwrap_or_default().to_owned();
                // The map entry is the dedupe: CEF reports a dying target once per agent, so a
                // repeated `targetDestroyed` for a target already gone is dropped.
                let Some(info) = self.targets.remove(&target_id) else { return out };
                self.assignments.lock().unwrap().by_view.retain(|_, assigned| assigned != &target_id);
                if self.in_group(&info) {
                    for subscriber in self.discover.clone() {
                        let to = (subscriber != ROOT_SESSION_ID).then_some(subscriber.as_str());
                        out.push(self.emit(to, json!({ "method": "Target.targetDestroyed", "params": { "targetId": target_id } })));
                    }
                }
                if Some(&target_id) == self.tab_target.as_ref() {
                    out.push(CdpEvent::TabGone(self.view_id.clone()));
                }
            }
            "Target.attachedToTarget" => {
                let session = message["params"]["sessionId"].as_str().unwrap_or_default().to_owned();
                let raw_info = message["params"]["targetInfo"].clone();
                let target_id = raw_info["targetId"].as_str().unwrap_or_default().to_owned();
                self.targets.insert(target_id.clone(), raw_info.clone());
                // The first session on a target announces its now-attached state before the attach
                // event (browserViewCDPTarget.ts `notifySessionCreated` fires `targetInfo` while
                // the session count is still zero, so the change reads `attached: false`).
                let first_session = !self.sessions.values().any(|(target, _)| target == &target_id);
                if first_session {
                    out.extend(self.announce_attachment_change(&target_id));
                }
                // The event's `attached` is computed after the session is registered, so it reads
                // `true` (browserViewCDPTarget.ts fires `attachedToTarget` after `_sessions.set`).
                if let Some(routed) = message["sessionId"].as_str() {
                    // Auto-attach under a page session: CEF tags the session itself.
                    self.sessions.insert(session.clone(), (target_id.clone(), Some(routed.to_owned())));
                    let mut event = json!({ "method": "Target.attachedToTarget", "params": message["params"].clone() });
                    event["params"]["targetInfo"] = self.inject(&raw_info);
                    out.push(self.emit(Some(routed), event));
                } else {
                    // Explicit attach: route to the requester of the oldest pending attach.
                    let (requester, _) = self.pending_attach.pop_front().unwrap_or((None, String::new()));
                    self.sessions.insert(session.clone(), (target_id.clone(), requester.clone()));
                    let mut event = json!({ "method": "Target.attachedToTarget", "params": message["params"].clone() });
                    event["params"]["targetInfo"] = self.inject(&raw_info);
                    out.push(self.emit(requester.as_deref(), event));
                }
            }
            "Target.detachedFromTarget" => {
                let session = message["params"]["sessionId"].as_str().unwrap_or_default();
                let removed = self.sessions.remove(session);
                let requester = removed.as_ref().and_then(|(_, requester)| requester.clone());
                // The last session leaving a target announces its now-detached state before the
                // detach event (browserViewCDPTarget.ts session `onClose` fires `targetInfo`).
                if let Some((target_id, _)) = &removed
                    && !self.sessions.values().any(|(target, _)| target == target_id)
                {
                    out.extend(self.announce_attachment_change(target_id));
                }
                match message["sessionId"].as_str() {
                    Some(routed) => out.push(self.emit(Some(routed), message.clone())),
                    None => out.push(self.emit(requester.as_deref(), message.clone())),
                }
            }
            // Page-domain events and anything else pass through untouched. CEF's own tree
            // teardown (do_close's view tear-down in platform.rs completes the close) carries
            // the `Target.detachedFromTarget`/`Target.targetDestroyed` pair itself.
            _ => out.push(CdpEvent::Message(String::new(), message.clone())),
        }
        out
    }

    /// Buffers one native event of a closing page's teardown burst, flushing in upstream's order
    /// once the page and its children are all destroyed (proxy.ts: the worker's `onClose` cluster
    /// precedes the page's, and `{ success: true }` answers after every event). Events of targets
    /// outside the burst pass through untouched.
    fn buffer_closing_event(&mut self, message: &Value) -> Option<Vec<CdpEvent>> {
        let target_id = message["params"]["targetInfo"]["targetId"]
            .as_str()
            .or_else(|| message["params"]["targetId"].as_str())?
            .to_owned();
        let method = message["method"].as_str().unwrap_or_default();
        let (is_page, is_child) = match self.closing.as_ref() {
            Some(closing) => (
                target_id == closing.page,
                closing.pending_children.contains(&target_id)
                    || self.targets.get(&target_id).is_some_and(|info| info["parentId"].as_str() == Some(closing.page.as_str())),
            ),
            None => return None,
        };
        if !is_page && !is_child {
            return None;
        }

        // Route as the unbuffered arms do, each event carrying its kind rank (`targetInfoChanged`
        // 0, `detachedFromTarget` 1, `targetDestroyed` 2).
        let routed: Vec<(u32, CdpEvent)> = match method {
            "Target.targetInfoChanged" => {
                let info = message["params"]["targetInfo"].clone();
                let previous_url = self.targets.get(&target_id).and_then(|old| old["url"].as_str()).unwrap_or_default().to_owned();
                let new_url = info["url"].as_str().unwrap_or_default().to_owned();
                // A url change is the only real info change (a page's document-title churn is
                // ignored, matching the url-derived title upstream reports).
                if new_url == previous_url || !self.in_group(&info) {
                    Vec::new()
                } else {
                    self.note_target(&info);
                    let info = self.inject(&info);
                    self.discover
                        .iter()
                        .map(|subscriber| {
                            let to = (subscriber != ROOT_SESSION_ID).then_some(subscriber.as_str());
                            (0, self.emit(to, json!({ "method": "Target.targetInfoChanged", "params": { "targetInfo": info.clone() } })))
                        })
                        .collect()
                }
            }
            "Target.detachedFromTarget" => {
                let session = message["params"]["sessionId"].as_str().unwrap_or_default();
                let removed = self.sessions.remove(session);
                let requester = removed.as_ref().and_then(|(_, requester)| requester.clone());
                let mut events: Vec<(u32, CdpEvent)> = Vec::new();
                // The last session leaving announces the now-detached state before the detach event.
                if let Some((target, _)) = &removed
                    && !self.sessions.values().any(|(other, _)| other == target)
                {
                    events.extend(self.announce_attachment_change(target).into_iter().map(|event| (0, event)));
                }
                let detach = match message["sessionId"].as_str() {
                    Some(routed) => self.emit(Some(routed), message.clone()),
                    None => self.emit(requester.as_deref(), message.clone()),
                };
                events.push((1, detach));
                events
            }
            // `Target.targetDestroyed`
            _ => {
                // The burst's `destroyed` set is the dedupe; the target stays in `targets` until
                // the flush so a detach arriving after its destroy can still announce the change.
                let Some(info) = self.targets.get(&target_id).cloned() else { return Some(Vec::new()) };
                if !self.closing.as_mut().expect("checked before buffer_closing_event").destroyed.insert(target_id.clone()) {
                    return Some(Vec::new());
                }
                if !self.in_group(&info) {
                    Vec::new()
                } else {
                    self.discover
                        .iter()
                        .map(|subscriber| {
                            let to = (subscriber != ROOT_SESSION_ID).then_some(subscriber.as_str());
                            (2, self.emit(to, json!({ "method": "Target.targetDestroyed", "params": { "targetId": target_id } })))
                        })
                        .collect()
                }
            }
        };

        let closing = self.closing.as_mut().expect("checked before buffer_closing_event");
        if method == "Target.detachedFromTarget" {
            if !closing.detach_order.contains(&target_id) {
                closing.detach_order.push(target_id.clone());
            }
            if is_page {
                closing.page_detached = true;
            }
        }
        if method == "Target.targetDestroyed" {
            closing.pending_children.remove(&target_id);
            if is_page {
                closing.page_destroyed = true;
            }
        }
        for (rank, event) in routed {
            closing.buffered.push((target_id.clone(), rank, event));
        }

        if !(closing.page_destroyed && closing.page_detached && closing.pending_children.is_empty()) {
            return Some(Vec::new());
        }
        // The burst is complete: children first in detach order, then the page; a target's own
        // cluster in kind rank; the held `{ success: true }` last, as proxy.ts answers after the
        // Electron close settled.
        let mut buffered = std::mem::take(&mut closing.buffered);
        let detach_order = std::mem::take(&mut closing.detach_order);
        let page = closing.page.clone();
        let response = closing.response.clone();
        let destroyed = std::mem::take(&mut closing.destroyed);
        for target_id in destroyed {
            self.targets.remove(&target_id);
        }
        let order_of = |target_id: &str| detach_order.iter().position(|t| t == target_id).unwrap_or(usize::MAX);
        buffered.sort_by_key(|(target_id, rank, _)| (order_of(target_id), *rank));
        let mut out: Vec<CdpEvent> = buffered.into_iter().map(|(_, _, event)| event).collect();
        if Some(&page) == self.tab_target.as_ref() {
            out.push(CdpEvent::TabGone(self.view_id.clone()));
        }
        out.push(CdpEvent::Message(String::new(), response));
        self.closing = None;
        Some(out)
    }

    /// The forwarded form of a request: `sessionId` stays only for real (target) sessions.
    fn forward_form(&self, request: &Value) -> Value {
        let mut request = request.clone();
        if let Some(session_id) = request["sessionId"].as_str()
            && !self.sessions.contains_key(session_id)
        {
            request.as_object_mut().map(|request| request.remove("sessionId"));
        }
        request
    }
}

// ---------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------

/// Read the JSON body of an HTTP GET to the loopback endpoint. CEF's debugging server answers
/// HTTP/1.1 keep-alive style (it ignores `Connection: close`), so the response is read exactly —
/// headers, then `Content-Length` body bytes — and the socket is closed gracefully. Reading to EOF
/// would hang until the read timeout and drop the socket mid-stream, and the resulting RST leaves
/// CEF's DevTools agent deaf on the next connection (observed: the websocket relay then receives
/// no answers at all).
fn http_get_json(port: u16, path: &str) -> anyhow::Result<Value> {
    let mut http = TcpStream::connect(("127.0.0.1", port))?;
    http.set_read_timeout(Some(Duration::from_secs(2)))?;
    write!(http, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")?;
    let mut reader = BufReader::new(http);
    // Read the header block line by line, capturing Content-Length.
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            anyhow::bail!("connection closed before the HTTP headers");
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().ok();
        }
    }
    let length = content_length.ok_or_else(|| anyhow::anyhow!("no Content-Length on the CDP HTTP response"))?;
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

/// The browser target's websocket URL of the remote-debugging endpoint (`/json/version`).
fn browser_ws_on(port: u16) -> anyhow::Result<String> {
    let version = http_get_json(port, "/json/version")?;
    version["webSocketDebuggerUrl"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("No browser websocket on the CDP endpoint"))
}

/// The session thread: connect to the browser endpoint, seed target discovery, then proxy
/// messages both ways until either side closes. A failure at any point is terminal: the channel
/// closes and the next `send` reports the session closed.
fn run_session(browser_url: &str, view_id: &str, browser_title: &str, assignments: SharedTargetAssignments, commands: Receiver<Value>, events: Sender<CdpEvent>, session_id: String) {
    // Retry briefly: the debugging server can accept the TCP connection before it is ready to
    // answer the HTTP GET (an EAGAIN race inside `http_get_json` already retries a bare WouldBlock).
    let deadline = Instant::now() + Duration::from_secs(2);
    let ws_url = loop {
        match browser_ws_on(CDP_PORT) {
            Ok(url) => break url,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return,
        }
    };
    relay(&ws_url, browser_url, view_id, browser_title, assignments, commands, events, session_id);
}

/// `run_session` against a chosen port, for tests.
#[cfg(test)]
fn run_session_on(port: u16, browser_url: &str, view_id: &str, browser_title: &str, commands: Receiver<Value>, events: Sender<CdpEvent>, session_id: String) {
    let Ok(ws_url) = browser_ws_on(port) else {
        return;
    };
    relay(&ws_url, browser_url, view_id, browser_title, Arc::default(), commands, events, session_id);
}

/// Shuttle messages both ways on the browser endpoint's websocket until either side closes.
#[allow(clippy::too_many_arguments, reason = "the relay carries independent transport, identity, and shared assignment channels")]
fn relay(ws_url: &str, browser_url: &str, view_id: &str, browser_title: &str, assignments: SharedTargetAssignments, commands: Receiver<Value>, events: Sender<CdpEvent>, session_id: String) {
        // Retry briefly: the CEF helper can take a moment to open the debugging port.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut socket = loop {
            match tungstenite::connect(ws_url) {
                Ok((socket, _response)) => break socket,
                Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
                Err(_) => return,
            }
        };
    match socket.get_mut() {
        tungstenite::stream::MaybeTlsStream::Plain(stream) => {
            stream.set_nonblocking(true).ok();
        }
        // Loopback-only broker: TLS variants never occur.
        _ => {}
    }
    let mut proxy = Proxy::with_assignments(browser_url, view_id, browser_title, assignments);
    // Always-on discovery seeds the target map; the extension's own `Target.setDiscoverTargets`
    // subscriptions only gate what is forwarded (upstream's per-session subscription state).
    // CEF's DevTools agent attaches asynchronously after the 101: a frame that arrives in the
    // same instant as the handshake can be swallowed (observed: direct loopback connections get
    // silence, a one-hop relay always works). Give the agent a moment before seeding.
    std::thread::sleep(Duration::from_millis(100));
    let seed_discover = json!({ "id": INTERNAL_BASE, "method": "Target.setDiscoverTargets", "params": { "discover": true } });
    let seed_targets = json!({ "id": INTERNAL_BASE + 1, "method": "Target.getTargets" });
    if socket.send(Message::Text(seed_discover.to_string().into())).is_err() || socket.send(Message::Text(seed_targets.to_string().into())).is_err() {
        return;
    }
    proxy.next_internal = INTERNAL_BASE + 2;

    // Finish seeding before the first extension command is routed: upstream's `startCDPSession`
    // resolves only after the proxy connected and discovered targets, so an early local answer
    // (`Target.getTargets` on an empty map) must be impossible. Unseeded after the deadline means
    // the agent is deaf; commands then fail against the empty map as before.
    let seed_deadline = Instant::now() + Duration::from_secs(2);
    while !proxy.seeded && Instant::now() < seed_deadline {
        match socket.read() {
            Ok(Message::Text(text)) => {
                let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
                for mut event in proxy.on_native(&value) {
                    if let CdpEvent::Message(tag, _) = &mut event {
                        *tag = session_id.clone();
                    }
                    if events.send(event).is_err() {
                        return;
                    }
                }
            }
            Ok(Message::Close(_)) => return,
            Ok(_) => {}
            Err(tungstenite::Error::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(_) => {
                return;
            }
        }
    }

    let started = Instant::now();
    loop {
        // Outgoing: drain every queued command through the proxy's routing.
        while let Ok(command) = commands.try_recv() {
            let route = proxy.on_request(&command);
            match route {
                // The proxy's own answer (browser-level commands, errors) goes straight to the
                // extension; only forwarded commands reach CEF. A response with events emits the
                // events first, upstream's ordering.
                Route::Respond(response) => {
                    if events.send(CdpEvent::Message(session_id.clone(), response)).is_err() {
                        return;
                    }
                }
                Route::RespondWithEvents(list, response) => {
                    for event in list.into_iter().chain(std::iter::once(response)) {
                        if events.send(CdpEvent::Message(session_id.clone(), event)).is_err() {
                            return;
                        }
                    }
                }
                Route::Forward | Route::ForwardTracked => {
                    let wire = proxy.forward_form(&command);
                    if socket.send(Message::Text(wire.to_string().into())).is_err() {
                        return;
                    }
                }
            }
        }
        // Incoming: bookkeeping, then forward what the session sees.
        match socket.read() {
            Ok(Message::Text(text)) => {
                let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
                for mut event in proxy.on_native(&value) {
                    if let CdpEvent::Message(tag, _) = &mut event {
                        *tag = session_id.clone();
                    }
                    if events.send(event).is_err() {
                        return;
                    }
                }
            }
            Ok(Message::Close(_)) => return,
            Ok(_) => {}
            Err(tungstenite::Error::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if started.elapsed() > Duration::from_secs(7200) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(_) => {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Read an HTTP request head (through the blank line) so the response is not sent early.
    fn read_request(stream: &mut TcpStream) {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).map(|read| read == 1).unwrap_or(false) {
            head.push(byte[0]);
        }
    }

    /// Serve `body` as the HTTP response to every request on an ephemeral port.
    fn serve_http(body: String) -> u16 {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                read_request(&mut stream);
                if write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).is_err() {
                    return;
                }
            }
        });
        port
    }

    /// A mock browser endpoint: `/json/version` points at a websocket the test drives.
    fn serve_browser_endpoint() -> (u16, std::net::TcpListener) {
        let ws_listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let ws_port = ws_listener.local_addr().unwrap().port();
        let version = json!({ "webSocketDebuggerUrl": format!("ws://127.0.0.1:{ws_port}/devtools/browser") });
        let port = serve_http(version.to_string());
        (port, ws_listener)
    }

    #[test]
    fn the_proxy_seeds_discovery_and_filters_the_group_targets() {
        let (port, ws_listener) = serve_browser_endpoint();
        std::thread::spawn(move || {
            let (stream, _) = ws_listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            while let Ok(Message::Text(text)) = socket.read() {
                let request: Value = serde_json::from_str(&text).unwrap();
                match request["method"].as_str().unwrap_or_default() {
                    "Target.setDiscoverTargets" => socket.send(Message::Text(json!({ "id": request["id"], "result": {} }).to_string().into())).unwrap(),
                    "Target.getTargets" => {
                        let targets = json!([
                            { "targetId": "A", "type": "page", "url": "https://example.com/a", "title": "a", "attached": false, "canAccessOpener": false },
                            { "targetId": "B", "type": "page", "url": "https://other.example/", "title": "b", "attached": false, "canAccessOpener": false },
                        ]);
                        socket.send(Message::Text(json!({ "id": request["id"], "result": { "targetInfos": targets } }).to_string().into())).unwrap();
                    }
                    _ => socket.send(Message::Text(json!({ "id": request["id"], "result": {} }).to_string().into())).unwrap(),
                }
            }
        });
        let (commands, commands_rx) = channel::<Value>();
        let (events, events_rx) = channel::<CdpEvent>();
        let (ready, ready_rx) = channel::<()>();
        let run_port = port;
        std::thread::spawn(move || {
            let _ = ready_rx.recv_timeout(Duration::from_secs(5));
            run_session_on(run_port, "https://example.com/a", "view-1", "Test", commands_rx, events, "s1".to_owned());
        });

        // The relay answers extension commands only after the seed lands, so the first getTargets
        // already lists the tab's page; the poll guards against a regression to async seeding.
        commands.send(json!({ "id": 99, "method": "Target.getTargets" })).unwrap();
        ready.send(()).unwrap();
        loop {
            let Ok(CdpEvent::Message(_, message)) = events_rx.recv_timeout(Duration::from_secs(10)) else { panic!("timed out waiting for the seed") };
            if message["id"] == 99 && !message["result"]["targetInfos"].as_array().is_none_or(Vec::is_empty) {
                break;
            }
            commands.send(json!({ "id": 99, "method": "Target.getTargets" })).unwrap();
        }
        commands.send(json!({ "id": 1, "method": "Target.setDiscoverTargets", "params": { "discover": true } })).unwrap();
        commands.send(json!({ "id": 2, "method": "Target.getTargets" })).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let (mut created, mut discovery, mut listing) = (None, None, None);
        while Instant::now() < deadline && (created.is_none() || discovery.is_none() || listing.is_none()) {
            let Ok(CdpEvent::Message(tag, message)) = events_rx.recv_timeout(Duration::from_secs(10)) else { panic!("timed out with created={created:?} discovery={discovery:?} listing={listing:?}") };
            assert_eq!(tag, "s1");
            if message["method"] == "Target.targetCreated" {
                created = Some(message);
            } else if message["id"] == 1 {
                discovery = Some(message);
            } else if message["id"] == 2 {
                listing = Some(message);
            }
        }
        // targetCreated precedes the setDiscoverTargets response, as upstream announces first.
        assert_eq!(created.as_ref().unwrap()["params"]["targetInfo"]["targetId"], "A");
        assert_eq!(created.as_ref().unwrap()["params"]["targetInfo"]["vscodeBrowserViewId"], "view-1");
        assert_eq!(discovery.unwrap(), json!({ "id": 1, "result": {} }));

        // getTargets lists only the tab's page, stamped with the view id.
        let infos = listing.unwrap()["result"]["targetInfos"].clone();
        assert_eq!(infos.as_array().unwrap().len(), 1);
        assert_eq!(infos[0]["targetId"], "A");
        assert_eq!(infos[0]["vscodeBrowserViewId"], "view-1");
    }

    #[test]
    fn the_proxy_guards_page_targets_like_upstream() {
        let mut proxy = Proxy::new("https://example.com/", "view-1", "Test");
        proxy.note_target(&json!({ "targetId": "P", "type": "page", "url": "https://example.com/", "title": "", "attached": false, "canAccessOpener": false }));
        proxy.note_target(&json!({ "targetId": "W", "type": "worker", "url": "https://example.com/w.js", "title": "w", "attached": false, "canAccessOpener": false }));

        // Unknown sessions and targets are server errors with upstream's messages.
        assert!(matches!(
            proxy.on_request(&json!({ "id": 1, "method": "Runtime.evaluate", "sessionId": "nope" })),
            Route::Respond(ref response) if response["error"]["message"] == "Session not found: nope" && response["error"]["code"] == SERVER_ERROR
        ));
        assert!(matches!(
            proxy.on_request(&json!({ "id": 2, "method": "Target.attachToTarget", "params": { "targetId": "P" } })),
            Route::Respond(ref response) if response["error"]["message"] == "This implementation only supports attachToTarget with flatten=true" && response["error"]["code"] == INVALID_PARAMS
        ));
        assert!(matches!(
            proxy.on_request(&json!({ "id": 3, "method": "Target.attachToTarget", "params": { "targetId": "nope", "flatten": true } })),
            Route::Respond(ref response) if response["error"]["message"] == "Unable to resolve target"
        ));
        assert!(matches!(
            proxy.on_request(&json!({ "id": 4, "method": "Target.activateTarget", "params": { "targetId": "W" } })),
            Route::Respond(ref response) if response["error"]["message"] == "Can only activate BrowserView page targets"
        ));
        assert!(matches!(
            proxy.on_request(&json!({ "id": 5, "method": "Browser.getWindowForTarget", "params": { "targetId": "W" } })),
            Route::Respond(ref response) if response["error"]["message"] == "Can only get window for BrowserView page targets"
        ));
        assert!(matches!(
            proxy.on_request(&json!({ "id": 6, "method": "Page.navigate" })),
            Route::Respond(ref response) if response["error"]["message"] == "Method not found: Page.navigate" && response["error"]["code"] == METHOD_NOT_FOUND
        ));
        // A page target forwards; attach bookkeeping tracks the requester.
        assert!(matches!(proxy.on_request(&json!({ "id": 7, "method": "Target.activateTarget", "params": { "targetId": "P" } })), Route::Forward));
        assert!(matches!(proxy.on_request(&json!({ "id": 8, "method": "Target.attachToTarget", "params": { "targetId": "P", "flatten": true } })), Route::ForwardTracked));
        let events = proxy.on_native(&json!({ "method": "Target.attachedToTarget", "params": { "sessionId": "flat-1", "targetInfo": { "targetId": "P", "type": "page" }, "waitingForDebugger": false } }));
        assert_eq!(events.len(), 1);
        let CdpEvent::Message(_, event) = &events[0] else { panic!("expected a message") };
        assert!(event["sessionId"].is_null(), "a root attach routes to the root session");
        let events = proxy.on_native(&json!({ "id": 8, "result": { "sessionId": "flat-1" } }));
        assert_eq!(events.len(), 1);
        // The page session forwards page-domain commands verbatim and keeps the sessionId.
        assert!(matches!(proxy.on_request(&json!({ "id": 9, "method": "Runtime.evaluate", "sessionId": "flat-1" })), Route::Forward));
        assert_eq!(proxy.forward_form(&json!({ "id": 9, "method": "Runtime.evaluate", "sessionId": "flat-1" }))["sessionId"], "flat-1");
        // closeTarget's failure becomes `{ success: false }`, upstream's catch-all.
        proxy.on_request(&json!({ "id": 10, "method": "Target.closeTarget", "params": { "targetId": "W" } }));
        let events = proxy.on_native(&json!({ "id": 10, "error": { "code": -32602, "message": "No target" } }));
        let [CdpEvent::Message(_, response)] = events.as_slice() else { panic!("expected one message") };
        assert_eq!(*response, json!({ "id": 10, "result": { "success": false } }));
        // The tab's page dying reports TabGone for the workbench.
        let events = proxy.on_native(&json!({ "method": "Target.targetDestroyed", "params": { "targetId": "P" } }));
        assert!(events.iter().any(|event| matches!(event, CdpEvent::TabGone(view) if view == "view-1")));
    }

    /// CEF reports a just-opened about:blank page with an empty url until the navigation commits:
    /// the proxy must adopt it as the tab's target anyway, or `Target.getTargets` stays empty.
    #[test]
    fn the_proxy_adopts_an_empty_url_page_as_the_tab() {
        let mut proxy = Proxy::new("about:blank", "view-1", "Test");
        proxy.note_target(&json!({ "targetId": "P", "type": "page", "url": "", "title": "", "attached": false, "canAccessOpener": false }));
        let Route::Respond(response) = proxy.on_request(&json!({ "id": 1, "method": "Target.getTargets" })) else {
            panic!("expected a local response");
        };
        let infos = response["result"]["targetInfos"].as_array().unwrap();
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0]["targetId"], "P");
        assert_eq!(infos[0]["vscodeBrowserViewId"], "view-1");
    }

    #[test]
    fn duplicate_url_tabs_keep_distinct_shared_target_assignments() {
        let assignments = SharedTargetAssignments::default();
        let first_target = json!({ "targetId": "A", "type": "page", "url": "https://example.com/same", "title": "Same", "attached": false, "canAccessOpener": false });
        let second_target = json!({ "targetId": "B", "type": "page", "url": "https://example.com/same", "title": "Same", "attached": false, "canAccessOpener": false });
        let mut first = Proxy::with_assignments("https://example.com/same", "view-1", "Test", assignments.clone());
        first.note_target(&first_target);
        first.note_target(&second_target);
        let mut second = Proxy::with_assignments("https://example.com/same", "view-2", "Test", assignments.clone());
        second.note_target(&first_target);
        second.note_target(&second_target);
        let first_again = Proxy::with_assignments("https://example.com/same", "view-1", "Test", assignments);
        assert_eq!(first.tab_target.as_deref(), Some("A"));
        assert_eq!(second.tab_target.as_deref(), Some("B"));
        assert_eq!(first_again.tab_target.as_deref(), Some("A"), "another session of the same tab reuses its target");
        let Route::Respond(first_listing) = first.on_request(&json!({ "id": 1, "method": "Target.getTargets" })) else { panic!("the first tab lists its target") };
        let Route::Respond(second_listing) = second.on_request(&json!({ "id": 1, "method": "Target.getTargets" })) else { panic!("the second tab lists its target") };
        assert_eq!(first_listing["result"]["targetInfos"].as_array().unwrap()[0]["targetId"], "A");
        assert_eq!(second_listing["result"]["targetInfos"].as_array().unwrap()[0]["targetId"], "B");
    }

    #[test]
    fn unique_empty_tab_urls_select_their_own_targets() {
        let assignments = SharedTargetAssignments::default();
        let first_url = "data:text/html,new-tab#view-1";
        let second_url = "data:text/html,new-tab#view-2";
        let mut first = Proxy::with_assignments(first_url, "view-1", "Test", assignments.clone());
        let mut second = Proxy::with_assignments(second_url, "view-2", "Test", assignments);
        for info in [
            json!({ "targetId": "A", "type": "page", "url": first_url, "title": "New Tab", "attached": false, "canAccessOpener": false }),
            json!({ "targetId": "B", "type": "page", "url": second_url, "title": "New Tab", "attached": false, "canAccessOpener": false }),
        ] {
            first.record_target(&info);
            second.record_target(&info);
        }
        first.resolve_tab();
        second.resolve_tab();
        assert_eq!(first.tab_target.as_deref(), Some("A"));
        assert_eq!(second.tab_target.as_deref(), Some("B"));
    }

    #[test]
    fn browser_sessions_attach_and_discover_without_cef() {
        let mut proxy = Proxy::new("", "view-1", "Test");
        // attachToBrowserTarget is root-only: a browser session's call is rejected. The attach is
        // announced on the root session before the response carries the session id (proxy.ts).
        let (browser_session, announce) = match proxy.on_request(&json!({ "id": 1, "method": "Target.attachToBrowserTarget" })) {
            Route::RespondWithEvents(events, response) => (
                response["result"]["sessionId"].as_str().unwrap().to_owned(),
                events,
            ),
            _ => panic!("expected a response with events"),
        };
        assert_eq!(announce.len(), 1);
        assert_eq!(announce[0]["method"], "Target.attachedToTarget");
        assert!(announce[0]["sessionId"].is_null(), "the root attach announces on the root session");
        assert_eq!(announce[0]["params"]["sessionId"], json!(browser_session));
        assert_eq!(announce[0]["params"]["targetInfo"]["type"], "browser");
        assert!(browser_session.starts_with("browser-session-"));
        assert!(matches!(
            proxy.on_request(&json!({ "id": 2, "method": "Target.attachToBrowserTarget", "sessionId": browser_session })),
            Route::Respond(ref response) if response["error"]["message"] == "This implementation only supports attachToBrowserTarget from the root session"
        ));
        // Discovery on the browser session announces the tab's page with that session's routing; a
        // url change is the info change forwarded (a page's document-title churn is not).
        proxy.note_target(&json!({ "targetId": "P", "type": "page", "url": "about:blank", "title": "", "attached": false, "canAccessOpener": false }));
        proxy.on_request(&json!({ "id": 3, "method": "Target.setDiscoverTargets", "params": { "discover": true }, "sessionId": browser_session }));
        let events = proxy.on_native(&json!({ "method": "Target.targetInfoChanged", "params": { "targetInfo": { "targetId": "P", "type": "page", "url": "https://example.com/", "title": "t", "attached": false, "canAccessOpener": false } } }));
        assert_eq!(events.len(), 1);
        let CdpEvent::Message(_, event) = &events[0] else { panic!("expected a message") };
        assert_eq!(event["sessionId"], json!(browser_session));
        assert_eq!(event["params"]["targetInfo"]["vscodeBrowserViewId"], "view-1");
        // A synthetic session id never reaches CEF on a forwarded command.
        proxy.on_request(&json!({ "id": 4, "method": "Target.closeTarget", "params": { "targetId": "P" }, "sessionId": browser_session }));
        assert!(proxy.forward_form(&json!({ "id": 4, "method": "Target.closeTarget", "params": { "targetId": "P" }, "sessionId": browser_session }))["sessionId"].is_null());
    }

    /// Drives the relay against a live CEF (`CDP_PROBE_PORT=9222`): seeds and one command.
    /// `CDP_PROBE_URL` skips the `/json/version` fetch and connects to that websocket URL directly.
    #[test]
    #[ignore]
    fn live_probe_against_real_cef() {
        let port: u16 = std::env::var("CDP_PROBE_PORT").unwrap_or_else(|_| "9222".into()).parse().unwrap();
        let (_commands, commands_rx) = channel::<Value>();
        let (events, events_rx) = channel::<CdpEvent>();
        std::thread::spawn(move || {
            let ws_url = std::env::var("CDP_PROBE_URL").unwrap_or_else(|_| browser_ws_on(port).expect("browser_ws_on"));
            relay(&ws_url, "about:blank", "probe-view", "Test", Arc::default(), commands_rx, events, "probe".to_owned());
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut native_seen = 0;
        while Instant::now() < deadline {
            match events_rx.recv_timeout(Duration::from_secs(2)) {
                Ok(CdpEvent::Message(tag, message)) => {
                    eprintln!("probe: event [{tag}] {message}");
                    native_seen += 1;
                }
                Ok(CdpEvent::TabGone(view)) => eprintln!("probe: tab gone {view}"),
                Err(_) => break,
            }
        }
        eprintln!("probe: {native_seen} events");
    }

    /// The EAGAIN retry of `http_get_json`: a read that WouldBlocks then delivers answers.
    #[test]
    fn http_get_retries_a_would_block_read() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0u8; 512];
            let _ = socket.read(&mut request);
            // Stay quiet a beat: the client's first read hits WouldBlock on an empty body.
            std::thread::sleep(Duration::from_millis(100));
            let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
            // Outlive the client's reads: a close with unread request bytes RSTs them away.
            std::thread::sleep(Duration::from_secs(5));
        });
        assert_eq!(http_get_json(port, "/json/version").unwrap(), json!({}));
    }

    #[test]
    fn broker_rejects_a_message_on_an_unknown_session() {
        let mut broker = CdpBroker::new("Test");
        assert!(broker.send("nope", json!({ "id": 1 })).is_err());
        // And a session that never connected: CEF is not listening in tests.
        assert!(broker.start_session("s1", "https://example.com", "view-1").is_ok());
        assert!(broker.send("s1", json!({ "id": 1, "method": "Page.navigate" })).is_ok());
        broker.close("s1");
        assert!(broker.send("s1", json!({ "id": 2, "method": "Page.navigate" })).is_err());
    }
}

//! Task 23 (FR-008): the facade's Tier-2 `vscode` API methods ride the existing proxies. Each test
//! names the MainThread route its facade method takes, then drives the parent's callback back into
//! the guest through `host_call`.

use exthost_qjs::{Engine, GuestCall};
use std::sync::Mutex;

/// The guest-call and host-settlement queues are process-wide (`rpc.rs`: llrt's `with_global`
/// takes plain `fn` pointers), so the tests in this binary must run one at a time or they drain
/// each other's calls.
static LOCK: Mutex<()> = Mutex::new(());

/// The guest calls since the last take, minus the per-extension `$initializeExtensionStorage`
/// preamble every activation emits (upstream initializes a memento before `activate`). The tests
/// below assert on the registration and command calls.
fn take_calls(engine: &Engine) -> Vec<GuestCall> {
    engine
        .take_guest_calls()
        .into_iter()
        .filter(|call| !(call.proxy == "MainThreadStorage" && call.method == "$initializeExtensionStorage"))
        .collect()
}

/// A one-file CJS fixture activated in a fresh engine (one shared context per engine, so every test
/// starts from the facade's initial handle counter).
fn fixture(test: &str, source: &str) -> (std::path::PathBuf, Engine) {
    fixture_proposals(test, source, &[])
}

/// `fixture` with the extension's `enabledApiProposals`, for the proposed-API-gated methods.
fn fixture_proposals(test: &str, source: &str, proposals: &[&str]) -> (std::path::PathBuf, Engine) {
    let dir = std::env::temp_dir().join(format!("qjs-tier2-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("entry.js"), source).unwrap();
    let mut engine = Engine::new("0.0.0-test");
    let proposals: Vec<String> = proposals.iter().map(|proposal| proposal.to_string()).collect();
    engine
        .activate_module("acme.tier2", &dir.join("entry.js"), &dir.join("entry.js").parent().unwrap(), &proposals)
        .unwrap();
    (dir, engine)
}

/// The parked async call's settlement: the facade's handlers return promises, so `host_call` parks
/// and the outcome crosses in the next drained settlement.
fn settled_reply(engine: &Engine, outcome: Option<String>) -> serde_json::Value {
    let outcome: serde_json::Value =
        serde_json::from_str(&outcome.expect("the facade serves the method")).unwrap();
    assert_eq!(outcome["settled"], false, "async handlers park: {outcome}");
    let call_id = outcome["callId"].as_u64().unwrap() as u32;
    let settlements = engine.take_host_settlements();
    let (_, ok, payload) = settlements
        .iter()
        .find(|(id, _, _)| *id == call_id)
        .expect("the parked call settles");
    assert!(ok, "the guest handler resolved: {payload}");
    serde_json::from_str(payload).unwrap()
}

/// `window.registerWebviewPanelSerializer` rides `MainThreadWebviewPanels` `$registerSerializer`,
/// and the parent's `ExtHostWebviewPanels` `$deserializeWebviewPanel` revive reaches the serializer.
#[test]
fn webview_panel_serializer_registers_and_deserializes() {
    let _guard = LOCK.lock().unwrap();
    let (dir, engine) = fixture(
        "webview",
        r#"const vscode = require('vscode');
        exports.activate = function () {
            vscode.window.registerWebviewPanelSerializer('cat', {
                deserializeWebviewPanel: async function (panel, state) {
                    panel.webview.html = 'revived:' + state;
                },
            });
        };
        "#,
    );
    let calls = take_calls(&engine);
    assert_eq!(calls.len(), 1, "one registration call: {calls:?}");
    assert_eq!(calls[0].proxy, "MainThreadWebviewPanels");
    assert_eq!(calls[0].method, "$registerSerializer");
    assert_eq!(calls[0].args, r#"["cat"]"#);

    let reply = settled_reply(
        &engine,
        engine
            .host_call(
                "ExtHostWebviewPanels",
                "$deserializeWebviewPanel",
                r#"["h1","cat",{"title":"T","state":"S","active":true},1]"#,
            )
            .unwrap(),
    );
    assert_eq!(reply, "revived:S");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `window.createWebviewPanel` rides `MainThreadWebviewPanels` `$createWebviewPanel` with
/// upstream's init-data shape; `webview.html` coalesces to one `MainThreadWebviews` `$setHtml`
/// per microtask; `asWebviewUri` builds the `vscode-resource.vscode-cdn.net` URL
/// `webview.rs resource_uri` decodes; and the `$onMessage`/`$onDidDisposeWebviewPanel` feeds
/// reach the panel's events.
#[test]
fn webview_panel_creates_sets_html_and_round_trips_messages() {
    let _guard = LOCK.lock().unwrap();
    let (dir, engine) = fixture(
        "webview-panel",
        r#"const vscode = require('vscode');
        exports.activate = function () {
            const panel = vscode.window.createWebviewPanel('cat', 'Cat Coding', vscode.ViewColumn.Active, {
                enableScripts: true,
                localResourceRoots: [vscode.Uri.file('/tmp')],
            });
            globalThis.__panel = panel;
            globalThis.__received = [];
            panel.webview.onDidReceiveMessage(message => globalThis.__received.push(message));
            panel.webview.html = 'first';
            panel.webview.html = '<html>final</html>';
            globalThis.__resource = panel.webview.asWebviewUri(vscode.Uri.file('/tmp/a b.png')).toString();
        };
        "#,
    );
    let calls = take_calls(&engine);
    let create = calls
        .iter()
        .find(|call| call.method == "$createWebviewPanel")
        .expect("the panel crosses as one call");
    assert_eq!(create.proxy, "MainThreadWebviewPanels");
    let args: serde_json::Value = serde_json::from_str(&create.args).unwrap();
    assert_eq!(args[0]["id"], "acme.tier2");
    let handle = args[1].as_str().expect("the handle is a uuid string");
    assert_eq!(handle.len(), 36, "uuid-shaped handle: {handle}");
    assert_eq!(args[2], "cat");
    assert_eq!(args[3]["title"], "Cat Coding");
    assert_eq!(args[3]["webviewOptions"]["enableScripts"], true);
    assert_eq!(args[3]["webviewOptions"]["localResourceRoots"][0]["scheme"], "file");
    assert_eq!(args[3]["webviewOptions"]["localResourceRoots"][0]["path"], "/tmp");
    assert_eq!(args[4]["preserveFocus"], false);

    let html_calls: Vec<_> = calls.iter().filter(|call| call.method == "$setHtml").collect();
    assert_eq!(html_calls.len(), 1, "two html assignments coalesce to one $setHtml: {calls:?}");
    assert_eq!(html_calls[0].proxy, "MainThreadWebviews");
    let html_args: serde_json::Value = serde_json::from_str(&html_calls[0].args).unwrap();
    assert_eq!(html_args, serde_json::json!([handle, "<html>final</html>"]));

    // asWebviewUri builds the URL webview.rs resource_uri decodes; the feed reaches the panel's event.
    // The path rides verbatim: percent-encoding is Uri.toString's job (the facade's simplified Uri
    // does not encode), and the webview HTTP layer decodes before resource_uri sees the path.
    engine
        .eval("if (globalThis.__resource !== 'https://file+.vscode-resource.vscode-cdn.net/tmp/a b.png') throw new Error('asWebviewUri: ' + globalThis.__resource)")
        .unwrap();
    engine
        .feed("ExtHostWebviews", "$onMessage", &serde_json::json!([handle, { "type": "done" }]).to_string())
        .unwrap();
    engine
        .eval("if (globalThis.__received.length !== 1 || globalThis.__received[0].type !== 'done') throw new Error('onDidReceiveMessage: ' + JSON.stringify(globalThis.__received))")
        .unwrap();

    // The parent's dispose fires the panel's onDidDispose and the extension reads the settled state.
    engine
        .eval("globalThis.__disposed = false; globalThis.__panel.onDidDispose(() => { globalThis.__disposed = true; });")
        .unwrap();
    engine
        .feed("ExtHostWebviewPanels", "$onDidDisposeWebviewPanel", &serde_json::json!([handle]).to_string())
        .unwrap();
    engine
        .eval("if (!globalThis.__disposed) throw new Error('onDidDispose did not fire')")
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `window.createTreeView` rides `MainThreadTreeViews` `$registerTreeViewDataProvider`, and the
/// parent's `ExtHostTreeViews` `$getChildren`/`$hasResolve` reach the provider.
#[test]
fn tree_view_registers_and_answers_get_children() {
    let _guard = LOCK.lock().unwrap();
    let (dir, engine) = fixture(
        "tree",
        r#"const vscode = require('vscode');
        exports.activate = function () {
            const provider = {
                getChildren(element) {
                    if (!element) return [new vscode.TreeItem('root', vscode.TreeItemCollapsibleState.Collapsed)];
                    return [];
                },
            };
            vscode.window.createTreeView('my.view', { treeDataProvider: provider, showCollapseAll: true });
        };
        "#,
    );
    let calls = take_calls(&engine);
    assert_eq!(calls.len(), 1, "one registration call: {calls:?}");
    assert_eq!(calls[0].proxy, "MainThreadTreeViews");
    assert_eq!(calls[0].method, "$registerTreeViewDataProvider");
    let args: serde_json::Value = serde_json::from_str(&calls[0].args).unwrap();
    assert_eq!(args[0], "my.view");
    assert_eq!(args[1], serde_json::json!({
        "showCollapseAll": true,
        "canSelectMany": false,
        "manuallyManageCheckboxes": false,
        "hasHandleDrag": false,
        "hasHandleDrop": false,
        "dropMimeTypes": [],
        "dragMimeTypes": [],
    }));

    // `$hasResolve` is synchronous: the answer is known inside the call's own eval.
    let outcome = engine
        .host_call("ExtHostTreeViews", "$hasResolve", r#"["my.view"]"#)
        .unwrap()
        .expect("the facade serves $hasResolve");
    let outcome: serde_json::Value = serde_json::from_str(&outcome).unwrap();
    assert_eq!(outcome, serde_json::json!({ "settled": true, "ok": true, "value": false }));

    let roots = settled_reply(
        &engine,
        engine
            .host_call("ExtHostTreeViews", "$getChildren", r#"["my.view",null]"#)
            .unwrap(),
    );
    assert_eq!(
        roots,
        serde_json::json!([[0, { "handle": "0", "collapsibleState": 1, "label": { "label": "root" } }]])
    );
    let children = settled_reply(
        &engine,
        engine
            .host_call("ExtHostTreeViews", "$getChildren", r#"["my.view",["0"]]"#)
            .unwrap(),
    );
    assert_eq!(children, serde_json::json!([[0]]));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `debug.registerDebugConfigurationProvider` rides `MainThreadDebugService`
/// `$registerDebugConfigurationProvider`, and the parent's `ExtHostDebugService`
/// `$resolveDebugConfiguration` reaches the provider.
#[test]
fn debug_configuration_provider_registers_and_resolves() {
    let _guard = LOCK.lock().unwrap();
    let (dir, engine) = fixture(
        "debug",
        r#"const vscode = require('vscode');
        exports.activate = function () {
            vscode.debug.registerDebugConfigurationProvider('node', {
                resolveDebugConfiguration(_folder, config) {
                    config.program = 'app.js';
                    return config;
                },
            });
        };
        "#,
    );
    let calls = take_calls(&engine);
    assert_eq!(calls.len(), 1, "one registration call: {calls:?}");
    assert_eq!(calls[0].proxy, "MainThreadDebugService");
    assert_eq!(calls[0].method, "$registerDebugConfigurationProvider");
    let args: serde_json::Value = serde_json::from_str(&calls[0].args).unwrap();
    assert_eq!(args, serde_json::json!(["node", 1, false, true, false, 0]));

    let reply = settled_reply(
        &engine,
        engine
            .host_call(
                "ExtHostDebugService",
                "$resolveDebugConfiguration",
                r#"[0,null,{"name":"Launch","type":"node"}]"#,
            )
            .unwrap(),
    );
    assert_eq!(reply, serde_json::json!({ "name": "Launch", "type": "node", "program": "app.js" }));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `languages.registerDocumentSymbolProvider` rides `MainThreadLanguageFeatures`
/// `$registerDocumentSymbolProvider` (and `$unregister` on dispose), and the parent's
/// `ExtHostLanguageFeatures` `$provideDocumentSymbols` answers 1-based symbol DTOs.
#[test]
fn document_symbol_provider_registers_and_provides() {
    let _guard = LOCK.lock().unwrap();
    let (dir, engine) = fixture(
        "symbols",
        r#"const vscode = require('vscode');
        exports.activate = function () {
            globalThis.__registration = vscode.languages.registerDocumentSymbolProvider('rust', {
                provideDocumentSymbols() {
                    return [new vscode.DocumentSymbol(
                        'main', '', vscode.SymbolKind.Function,
                        new vscode.Range(0, 0, 3, 1), new vscode.Range(0, 3, 0, 7))];
                },
            });
        };
        "#,
    );
    let calls = take_calls(&engine);
    assert_eq!(calls.len(), 1, "one registration call: {calls:?}");
    assert_eq!(calls[0].proxy, "MainThreadLanguageFeatures");
    assert_eq!(calls[0].method, "$registerDocumentSymbolProvider");
    let args: serde_json::Value = serde_json::from_str(&calls[0].args).unwrap();
    assert_eq!(args, serde_json::json!([0, [{ "language": "rust" }], "acme.tier2"]));

    engine
        .feed(
            "ExtHostDocumentsAndEditors",
            "$acceptDocumentsAndEditorsDelta",
            r#"[{"addedDocuments":[{"uri":{"scheme":"file","path":"/src/main.rs"},"languageId":"rust","versionId":1,"lines":["fn main() {}"],"eol":"\n"}]}]"#,
        )
        .unwrap();
    let reply = settled_reply(
        &engine,
        engine
            .host_call(
                "ExtHostLanguageFeatures",
                "$provideDocumentSymbols",
                r#"[0,{"scheme":"file","path":"/src/main.rs"}]"#,
            )
            .unwrap(),
    );
    assert_eq!(
        reply,
        serde_json::json!([{
            "name": "main", "detail": "", "kind": 11, "tags": [], "containerName": "",
            "range": { "startLineNumber": 1, "startColumn": 1, "endLineNumber": 4, "endColumn": 2 },
            "selectionRange": { "startLineNumber": 1, "startColumn": 4, "endLineNumber": 1, "endColumn": 8 },
            "children": [],
        }])
    );

    // Dispose rides `MainThreadLanguageFeatures` `$unregister` with the registration's handle.
    engine.eval("globalThis.__registration.dispose();").unwrap();
    let calls = take_calls(&engine);
    assert_eq!(calls.len(), 1, "the disposal call: {calls:?}");
    assert_eq!(calls[0].proxy, "MainThreadLanguageFeatures");
    assert_eq!(calls[0].method, "$unregister");
    assert_eq!(calls[0].args, "[0]");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `languages.registerCompletionItemProvider` rides `MainThreadLanguageFeatures`
/// `$registerCompletionsProvider`, the parent's `ExtHostLanguageFeatures` `$provideCompletionItems`
/// reaches the provider, and `$resolveCompletionItem` reaches it when supported.
#[test]
fn completion_item_provider_registers_and_provides() {
    let _guard = LOCK.lock().unwrap();
    let (dir, engine) = fixture(
        "completions",
        r#"const vscode = require('vscode');
        exports.activate = function () {
            globalThis.__registration = vscode.languages.registerCompletionItemProvider('rust', {
                provideCompletionItems(document, position) {
                    return [new vscode.CompletionItem('hello', vscode.CompletionItemKind.Function)];
                },
                resolveCompletionItem(item) {
                    item.detail = 'resolved';
                    return item;
                },
            }, '.', ':');
        };
        "#,
    );
    let calls = take_calls(&engine);
    assert_eq!(calls.len(), 1, "one registration call: {calls:?}");
    assert_eq!(calls[0].proxy, "MainThreadLanguageFeatures");
    assert_eq!(calls[0].method, "$registerCompletionsProvider");
    let args: serde_json::Value = serde_json::from_str(&calls[0].args).unwrap();
    assert_eq!(args[0], 0);
    assert_eq!(args[1], serde_json::json!([{ "language": "rust" }]));
    assert_eq!(args[2], serde_json::json!([".", ":"]));
    assert_eq!(args[3], true);

    engine
        .feed(
            "ExtHostDocumentsAndEditors",
            "$acceptDocumentsAndEditorsDelta",
            r#"[{"addedDocuments":[{"uri":{"scheme":"file","path":"/src/main.rs"},"languageId":"rust","versionId":1,"lines":["fn main() {}"],"eol":"\n"}]}]"#,
        )
        .unwrap();

    let provide = settled_reply(
        &engine,
        engine
            .host_call(
                "ExtHostLanguageFeatures",
                "$provideCompletionItems",
                r#"[0,{"scheme":"file","path":"/src/main.rs"},{"lineNumber":1,"column":1},{"triggerKind":0}]"#,
            )
            .unwrap(),
    );
    assert_eq!(provide["a"]["insert"]["startLineNumber"], 1);
    let items = provide["b"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["a"], "hello");
    assert_eq!(items[0]["b"], 2);
    let id = &items[0]["x"];

    let resolve = settled_reply(
        &engine,
        engine
            .host_call(
                "ExtHostLanguageFeatures",
                "$resolveCompletionItem",
                &format!(r#"[0,{},{{"a":"hello"}}]"#, id),
            )
            .unwrap(),
    );
    assert_eq!(resolve["a"], "hello");
    assert_eq!(resolve["c"], "resolved");

    // Dispose rides `MainThreadLanguageFeatures` `$unregister` with the registration's handle.
    engine.eval("globalThis.__registration.dispose();").unwrap();
    let calls = take_calls(&engine);
    assert_eq!(calls.len(), 1, "the disposal call: {calls:?}");
    assert_eq!(calls[0].proxy, "MainThreadLanguageFeatures");
    assert_eq!(calls[0].method, "$unregister");
    assert_eq!(calls[0].args, "[0]");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `languages.registerDefinitionProvider` rides `MainThreadLanguageFeatures`
/// `$registerDefinitionSupportProvider`, and the parent's `ExtHostLanguageFeatures`
/// `$provideDefinition` reaches the provider.
#[test]
fn definition_provider_registers_and_provides() {
    let _guard = LOCK.lock().unwrap();
    let (dir, engine) = fixture(
        "definition",
        r#"const vscode = require('vscode');
        exports.activate = function () {
            vscode.languages.registerDefinitionProvider('rust', {
                provideDefinition(document, position) {
                    return [new vscode.Location(document.uri, new vscode.Range(0, 0, 0, 1))];
                },
            });
        };
        "#,
    );
    let calls = take_calls(&engine);
    assert_eq!(calls.len(), 1, "one registration call: {calls:?}");
    assert_eq!(calls[0].proxy, "MainThreadLanguageFeatures");
    assert_eq!(calls[0].method, "$registerDefinitionSupportProvider");
    let args: serde_json::Value = serde_json::from_str(&calls[0].args).unwrap();
    assert_eq!(args, serde_json::json!([0, [{ "language": "rust" }], "acme.tier2"]));

    engine
        .feed(
            "ExtHostDocumentsAndEditors",
            "$acceptDocumentsAndEditorsDelta",
            r#"[{"addedDocuments":[{"uri":{"scheme":"file","path":"/src/main.rs"},"languageId":"rust","versionId":1,"lines":["fn main() {}"],"eol":"\n"}]}]"#,
        )
        .unwrap();
    let reply = settled_reply(
        &engine,
        engine
            .host_call(
                "ExtHostLanguageFeatures",
                "$provideDefinition",
                r#"[0,{"scheme":"file","path":"/src/main.rs"},{"lineNumber":1,"column":1}]"#,
            )
            .unwrap(),
    );
    assert_eq!(
        reply,
        serde_json::json!([{
            "uri": "file:///src/main.rs",
            "range": { "startLineNumber": 1, "startColumn": 1, "endLineNumber": 1, "endColumn": 2 },
        }])
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `languages.registerDocumentLinkProvider` rides `MainThreadLanguageFeatures`
/// `$registerDocumentLinkProvider`, and the parent's `ExtHostLanguageFeatures`
/// `$provideDocumentLinks` reaches the provider.
#[test]
fn document_link_provider_registers_and_provides() {
    let _guard = LOCK.lock().unwrap();
    let (dir, engine) = fixture(
        "links",
        r#"const vscode = require('vscode');
        exports.activate = function () {
            vscode.languages.registerDocumentLinkProvider('rust', {
                provideDocumentLinks(document) {
                    return [new vscode.DocumentLink(
                        new vscode.Range(0, 0, 0, 1),
                        vscode.Uri.file('/target.rs'))];
                },
            });
        };
        "#,
    );
    let calls = take_calls(&engine);
    assert_eq!(calls.len(), 1, "one registration call: {calls:?}");
    assert_eq!(calls[0].proxy, "MainThreadLanguageFeatures");
    assert_eq!(calls[0].method, "$registerDocumentLinkProvider");
    let args: serde_json::Value = serde_json::from_str(&calls[0].args).unwrap();
    assert_eq!(args, serde_json::json!([0, [{ "language": "rust" }], false]));

    engine
        .feed(
            "ExtHostDocumentsAndEditors",
            "$acceptDocumentsAndEditorsDelta",
            r#"[{"addedDocuments":[{"uri":{"scheme":"file","path":"/src/main.rs"},"languageId":"rust","versionId":1,"lines":["fn main() {}"],"eol":"\n"}]}]"#,
        )
        .unwrap();
    let reply = settled_reply(
        &engine,
        engine
            .host_call(
                "ExtHostLanguageFeatures",
                "$provideDocumentLinks",
                r#"[0,{"scheme":"file","path":"/src/main.rs"}]"#,
            )
            .unwrap(),
    );
    assert_eq!(
        reply,
        serde_json::json!({
            "links": [{
                "range": { "startLineNumber": 1, "startColumn": 1, "endLineNumber": 1, "endColumn": 2 },
                "url": "file:///target.rs",
            }]
        })
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An unserved parent→guest route returns `undefined` from `__rscodeHostCall` so the session falls
/// through to the honest `unknown_method` error without affecting the host.
#[test]
fn unserved_host_call_returns_undefined_and_host_survives() {
    let _guard = LOCK.lock().unwrap();
    let (dir, engine) = fixture(
        "notported",
        r#"const vscode = require('vscode');
        exports.activate = function () {
            // The facade exports not-implemented functions so extensions can feature-detect them.
            globalThis.__result = typeof vscode.languages.registerCallHierarchyProvider === 'function';
        };
        "#,
    );
    engine.eval("if (!globalThis.__result) throw new Error('registerCallHierarchyProvider missing');").unwrap();

    // Calling a method with no registered handler returns `undefined`, which the session turns
    // into the parent's unknown-method error shape.
    let outcome = engine
        .host_call("ExtHostLanguageFeatures", "$provideCallHierarchyItems", "[0,{}]")
        .unwrap();
    assert_eq!(outcome, None, "no guest handler: {outcome:?}");

    // The host remains callable for a known route; drain the settlement so it does not leak
    // into later tests that share the process-wide settlement queue.
    let still_alive = settled_reply(
        &engine,
        engine
            .host_call("ExtHostLanguageFeatures", "$provideDocumentSymbols", "[0,{}]")
            .unwrap(),
    );
    assert_eq!(still_alive, serde_json::json!([]));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// extHostBrowsers.ts `openBrowserTab`: `ViewColumn.from` shifts One..Nine to the group's zero index on
/// the wire (Beside is SIDE_GROUP, Active or nothing ACTIVE_GROUP), the answered DTO builds the tab and
/// announces it, and the state/active/close feeds reach its events — a repeated state dedupes.
#[test]
fn browser_tab_open_converts_the_column_and_reports_events() {
    let _guard = LOCK.lock().unwrap();
    let (dir, engine) = fixture_proposals(
        "browser-open",
        r#"const vscode = require('vscode');
        exports.activate = function () {
            // The public BrowserTab has no id (vscode.proposed.browser.d.ts); the url keys the events.
            vscode.window.onDidOpenBrowserTab(tab => vscode.commands.executeCommand('acme.opened', tab.url, tab.title, vscode.window.browserTabs.length));
            vscode.window.onDidChangeBrowserTabState(tab => vscode.commands.executeCommand('acme.state', tab.url, tab.title));
            vscode.window.onDidChangeActiveBrowserTab(tab => vscode.commands.executeCommand('acme.active', tab ? tab.url : 'none'));
            vscode.window.onDidCloseBrowserTab(tab => vscode.commands.executeCommand('acme.closed', tab.url));
            globalThis.__opened = vscode.window.openBrowserTab('https://example.com', { viewColumn: vscode.ViewColumn.Two, preserveFocus: true });
        };
        "#,
        &["browser"],
    );
    let calls = take_calls(&engine);
    let open = calls.iter().find(|call| call.method == "$openBrowserTab").expect("the open crosses");
    assert_eq!(open.proxy, "MainThreadBrowsers");
    // extHostTypeConverters.ts ViewColumn.from: ViewColumn.Two (2) is the group's index 1 on the wire.
    let args: serde_json::Value = serde_json::from_str(&open.args).unwrap();
    assert_eq!(args, serde_json::json!(["https://example.com", 1, { "preserveFocus": true }]));

    // mainThreadBrowsers.ts answers the tracked input's DTO; the tab is created and announced.
    engine
        .settle_guest_call(open.local_id, true, r#"{"id":"b1","url":"https://example.com","title":"example.com","favicon":null}"#)
        .unwrap();
    let calls = take_calls(&engine);
    let opened = calls.iter().find(|call| call.method == "$executeCommand").expect("onDidOpenBrowserTab fired");
    let args: serde_json::Value = serde_json::from_str(&opened.args).unwrap();
    assert_eq!(args, serde_json::json!(["acme.opened", ["https://example.com", "example.com", 1]]));

    // A state change reports once; the same state again dedupes in ExtHostBrowserTab.update.
    let state = r#"[{"id":"b1","url":"https://example.com","title":"New Title","favicon":"https://example.com/f.ico"}]"#;
    engine.feed("ExtHostBrowsers", "$onDidChangeBrowserTabState", state).unwrap();
    engine.feed("ExtHostBrowsers", "$onDidChangeBrowserTabState", state).unwrap();
    let calls = take_calls(&engine);
    let states: Vec<_> = calls.iter().filter(|call| call.method == "$executeCommand").collect();
    assert_eq!(states.len(), 1, "the deduped state does not refire: {calls:?}");
    let args: serde_json::Value = serde_json::from_str(&states[0].args).unwrap();
    assert_eq!(args, serde_json::json!(["acme.state", ["https://example.com", "New Title"]]));

    // The active feed resolves the tab; a close removes it.
    engine.feed("ExtHostBrowsers", "$onDidChangeActiveBrowserTab", r#"["b1"]"#).unwrap();
    engine.feed("ExtHostBrowsers", "$onDidCloseBrowserTab", r#"["b1"]"#).unwrap();
    let calls = take_calls(&engine);
    let args: serde_json::Value = serde_json::from_str(&calls[0].args).unwrap();
    assert_eq!(args, serde_json::json!(["acme.active", ["https://example.com"]]));
    let args: serde_json::Value = serde_json::from_str(&calls[1].args).unwrap();
    assert_eq!(args, serde_json::json!(["acme.closed", ["https://example.com"]]));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// extHostBrowsers.ts' CDP session: `startCDPSession` rides `$startCDPSession` with a fresh uuid,
/// `sendMessage` crosses and rejects once the parent's feed closed the session, and `tab.close()`
/// rides `$closeBrowserTab`.
#[test]
fn browser_tab_close_and_cdp_session_ride_the_proxy() {
    let _guard = LOCK.lock().unwrap();
    let (dir, engine) = fixture_proposals(
        "browser-cdp",
        r#"const vscode = require('vscode');
        exports.activate = function () {
            vscode.window.onDidOpenBrowserTab(tab => {
                globalThis.__tab = tab;
                tab.startCDPSession().then(session => {
                    globalThis.__session = session;
                    session.onDidClose(() => vscode.commands.executeCommand('acme.sessionClosed'));
                    session.sendMessage({ id: 1, method: 'Page.navigate', params: { url: 'https://x' } });
                });
            });
            globalThis.__opened = vscode.window.openBrowserTab('https://example.com');
        };
        "#,
        &["browser"],
    );
    let calls = take_calls(&engine);
    let open = calls.iter().find(|call| call.method == "$openBrowserTab").expect("the open crosses");
    // No options: ACTIVE_GROUP (-1) on the wire, the options object empty.
    let args: serde_json::Value = serde_json::from_str(&open.args).unwrap();
    assert_eq!(args, serde_json::json!(["https://example.com", -1, {}]));

    engine
        .settle_guest_call(open.local_id, true, r#"{"id":"b1","url":"https://example.com","title":"example.com","favicon":null}"#)
        .unwrap();
    let calls = take_calls(&engine);
    let start = calls.iter().find(|call| call.method == "$startCDPSession").expect("startCDPSession crosses");
    let args: serde_json::Value = serde_json::from_str(&start.args).unwrap();
    let session_id = args[0].as_str().expect("the session id is a string").to_owned();
    assert_eq!(session_id.len(), 36, "generateUuid-shaped session id: {session_id}");
    assert_eq!(args[1], "b1");

    engine.settle_guest_call(start.local_id, true, "null").unwrap();
    let calls = take_calls(&engine);
    let sent = calls.iter().find(|call| call.method == "$sendCDPMessage").expect("sendMessage crosses");
    let args: serde_json::Value = serde_json::from_str(&sent.args).unwrap();
    assert_eq!(args, serde_json::json!([session_id, { "id": 1, "method": "Page.navigate", "params": { "url": "https://x" } }]));
    engine.settle_guest_call(sent.local_id, true, "null").unwrap();

    // The parent's close feed fires onDidClose once; a second feed finds no session. Afterwards
    // sendMessage rejects with upstream's 'Session is closed'.
    let closed_feed = format!(r#"["{session_id}"]"#);
    engine.feed("ExtHostBrowsers", "$onCDPSessionClosed", &closed_feed).unwrap();
    engine.feed("ExtHostBrowsers", "$onCDPSessionClosed", &closed_feed).unwrap();
    let calls = take_calls(&engine);
    let closed: Vec<_> = calls.iter().filter(|call| call.method == "$executeCommand").collect();
    assert_eq!(closed.len(), 1, "onDidClose fires once: {calls:?}");
    engine
        .eval(
            "globalThis.__closedSend = ''; \
             globalThis.__session.sendMessage({ id: 2, method: 'Page.navigate' }).catch(e => { globalThis.__closedSend = e.message; });",
        )
        .unwrap();
    engine
        .eval("if (globalThis.__closedSend !== 'Session is closed') throw new Error('sendMessage after close: ' + globalThis.__closedSend);")
        .unwrap();

    // tab.close() rides $closeBrowserTab with the tab id.
    engine.eval("globalThis.__tab.close()").unwrap();
    let calls = take_calls(&engine);
    let close = calls.iter().find(|call| call.method == "$closeBrowserTab").expect("close crosses");
    let args: serde_json::Value = serde_json::from_str(&close.args).unwrap();
    assert_eq!(args, serde_json::json!(["b1"]));
    engine.settle_guest_call(close.local_id, true, "null").unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// extensions.ts:341: the browser API is gated on the `browser` proposal, with upstream's exact message.
#[test]
fn browser_api_requires_the_browser_proposal() {
    let _guard = LOCK.lock().unwrap();
    let dir = std::env::temp_dir().join(format!("qjs-tier2-browser-gate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("entry.js"),
        "const vscode = require('vscode');\nexports.activate = function () { vscode.window.openBrowserTab('https://example.com'); };",
    )
    .unwrap();
    let mut engine = Engine::new("0.0.0-test");
    let error = engine.activate_module("acme.tier2", &dir.join("entry.js"), &dir.join("entry.js").parent().unwrap(), &[]).unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("Extension 'acme.tier2' CANNOT use API proposal: browser."),
        "upstream's exact sentence naming the proposal, got: {message}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

//! The document mirror of design §5.3 (FR-004, C5): the one Rust copy of every open document's text and of
//! the editor tab model, shared by the JS, WASM and native guests so three engines never keep three mirrors.
//! The parent's queue order feeds the mirror before any request that depends on it (C4): documents arrive in
//! `$acceptDocumentsAndEditorsDelta` (upstream `extHostDocuments.ts` creates `ExtHostDocumentData` from that
//! same delta), change in `$acceptModelChanged` and show as tabs in `$acceptEditorTabModel`.
//!
//! The wire speaks UTF-16: `$acceptModelChanged` ranges are 1-based lines and 1-based UTF-16 columns
//! (`IModelContentChange`, sent by `app/src/host_sync.rs::send_model_change`), and the vscode API positions
//! the W5 facade will build are 0-based lines and 0-based UTF-16 characters. Inside, the mirror is all Rust:
//! lines of `char`s and `char`/`byte` offsets. The conversion lives in this module and nowhere else (C5) —
//! `utf16_to_char_column`/`char_to_utf16_column` per line, `utf16_to_char_offset`/`char_to_utf16_offset` over
//! whole text, and `Document::char_offset_at_utf16`/`Document::utf16_position_at_char_offset` at the
//! document's guest-API surface.

use std::collections::HashMap;

use serde_json::Value;

/// The UTF-16 length of one string: what a JS `String.length` would report for it.
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The char index a UTF-16 column names in one line, with the parent port's clamping
/// (`app/src/editor/edit.rs::char_column`): a column inside an astral character's surrogate pair resolves to
/// after the pair, and a column past the end resolves to the line's char count.
pub fn utf16_to_char_column(line: &str, utf16_column: usize) -> usize {
    let mut units = 0;
    for (index, c) in line.chars().enumerate() {
        if units >= utf16_column {
            return index;
        }
        units += c.len_utf16();
    }
    line.chars().count()
}

/// The UTF-16 column of a char index in one line (`app/src/editor/edit.rs::utf16_column`).
pub fn char_to_utf16_column(line: &str, char_column: usize) -> usize {
    line.chars().take(char_column).map(char::len_utf16).sum()
}

/// The char offset a UTF-16 offset names in a whole text, with the same clamping as the per-line conversion.
pub fn utf16_to_char_offset(text: &str, utf16_offset: usize) -> usize {
    utf16_to_char_column(text, utf16_offset)
}

/// The UTF-16 offset of a char offset in a whole text.
pub fn char_to_utf16_offset(text: &str, char_offset: usize) -> usize {
    char_to_utf16_column(text, char_offset)
}

/// The byte index of a char index, the only char→byte conversion the crate needs (C5).
fn byte_of_char(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(index, _)| index)
}

/// Percent-escape the characters that also delimit the key's own syntax, so a `?` or `#` inside a
/// path segment cannot be confused with the query/fragment separators. Upstream escapes the path and
/// query separately for the same reason (`uri.ts::_asFormatted`); without this, `scheme:virtual`,
/// path `/a?b` and path `/a`, query `b` both keyed as `virtual:///a?b` and shadowed each other.
fn escape_component(component: &str) -> String {
    let mut out = String::with_capacity(component.len());
    for c in component.chars() {
        match c {
            '%' => out.push_str("%25"),
            '?' => out.push_str("%3F"),
            '#' => out.push_str("%23"),
            _ => out.push(c),
        }
    }
    out
}

/// The key one `UriComponents` maps documents and tab resources by: upstream revives the components and
/// keys its maps by `uri.toString()`; this is the same shape (`scheme://authority/path?query#fragment`)
/// built straight from the JSON, so no revive round trip can drift the two sides apart.
fn uri_key(uri: &Value) -> String {
    let scheme = uri["scheme"].as_str().unwrap_or_default();
    let authority = uri["authority"].as_str().unwrap_or_default();
    let path = uri["path"].as_str().unwrap_or_default();
    let query = uri["query"].as_str().unwrap_or_default();
    let fragment = uri["fragment"].as_str().unwrap_or_default();
    let mut key = format!("{scheme}://{authority}{}", escape_component(path));
    if !query.is_empty() {
        key.push('?');
        key.push_str(&escape_component(query));
    }
    if !fragment.is_empty() {
        key.push('#');
        key.push_str(&escape_component(fragment));
    }
    key
}

/// One open document, the mirror's `ExtHostDocumentData`: the lines and EOL the parent's
/// `IModelAddedData` sent, advanced by every `$acceptModelChanged` in wire order.
#[derive(Debug, Clone)]
pub struct Document {
    /// The `UriComponents` as they arrived, handed back to guests that ask for the document's uri.
    uri: Value,
    key: String,
    /// The text as lines without their terminators (the parent's `TextDocument.lines`); never empty, as a
    /// VS Code model always has at least one line.
    lines: Vec<String>,
    /// The line terminator `\n` or `\r\n` (`IModelAddedData.EOL`); a document the parent syncs always
    /// breaks on `\n` (`model_events.rs`), but the field is kept faithful for the EOL-change event.
    eol: String,
    version_id: u32,
    dirty: bool,
    language_id: String,
    encoding: String,
    readonly: bool,
}

impl Document {
    /// `IModelAddedData` → the mirror's document (`app/src/host_sync.rs::model_added_data`).
    fn added(data: &Value) -> Option<Self> {
        let uri = data["uri"].clone();
        if uri.is_null() {
            return None;
        }
        let lines: Vec<String> = data["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let lines = if lines.is_empty() {
            vec![String::new()]
        } else {
            lines
        };
        Some(Document {
            key: uri_key(&uri),
            uri,
            lines,
            eol: data["EOL"].as_str().unwrap_or("\n").to_owned(),
            version_id: data["versionId"].as_u64().unwrap_or(0) as u32,
            dirty: data["isDirty"].as_bool().unwrap_or(false),
            language_id: data["languageId"].as_str().unwrap_or_default().to_owned(),
            encoding: data["encoding"].as_str().unwrap_or_default().to_owned(),
            readonly: data["isReadonly"].as_bool().unwrap_or(false),
        })
    }

    /// The uri as the wire carries it (`UriComponents`).
    pub fn uri(&self) -> &Value {
        &self.uri
    }

    /// The map key of `uri_key`.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The lines without terminators.
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// The whole text: the lines joined by the document's EOL, what `TextDocument.getText()` returns.
    pub fn text(&self) -> String {
        self.lines.join(&self.eol)
    }

    pub fn eol(&self) -> &str {
        &self.eol
    }

    /// `ITextModel.getVersionId`: advances on every `$acceptModelChanged`.
    pub fn version_id(&self) -> u32 {
        self.version_id
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn language_id(&self) -> &str {
        &self.language_id
    }

    pub fn encoding(&self) -> &str {
        &self.encoding
    }

    pub fn is_readonly(&self) -> bool {
        self.readonly
    }

    /// Wire → Rust (C5): the char offset into `text()` of a vscode `Position` — 0-based line, 0-based
    /// UTF-16 character — clamping into the document the way `TextDocument.offsetAt` clamps.
    pub fn char_offset_at_utf16(&self, line: usize, utf16_character: usize) -> usize {
        let line = line.min(self.lines.len() - 1);
        let prior: usize = self.lines[..line]
            .iter()
            .map(|text| text.chars().count() + self.eol.chars().count())
            .sum();
        prior + utf16_to_char_column(&self.lines[line], utf16_character)
    }

    /// Rust → wire (C5): the vscode `Position` (0-based line, 0-based UTF-16 character) of a char offset
    /// into `text()`, clamping at the document end as `TextDocument.positionAt` does.
    pub fn utf16_position_at_char_offset(&self, char_offset: usize) -> (usize, usize) {
        let eol = self.eol.chars().count();
        let mut remaining = char_offset;
        for (index, line) in self.lines.iter().enumerate() {
            let chars = line.chars().count();
            // An offset inside the line's terminator (the '\r' of a CRLF, the '\n' of either) names the
            // line's end, as `TextModel positionAt` clamps there.
            if remaining < chars + eol {
                return (index, char_to_utf16_column(line, remaining.min(chars)));
            }
            remaining -= chars + eol;
        }
        let last = self.lines.len() - 1;
        (
            last,
            char_to_utf16_column(&self.lines[last], self.lines[last].chars().count()),
        )
    }

    /// One `IModelContentChange`: the range is 1-based lines and 1-based UTF-16 columns against the text
    /// as the previous changes of the same event left it — sequential application in array order is how
    /// upstream's `ExtHostDocumentData` mirrors the model, so this is too. `rangeOffset`/`rangeLength`
    /// stay informational, as upstream treats them.
    fn apply_change(&mut self, change: &Value) {
        let range = &change["range"];
        let start_line = range["startLineNumber"]
            .as_u64()
            .unwrap_or(1)
            .saturating_sub(1) as usize;
        let end_line = range["endLineNumber"]
            .as_u64()
            .unwrap_or(1)
            .saturating_sub(1) as usize;
        let start_line = start_line.min(self.lines.len() - 1);
        let end_line = end_line.min(self.lines.len() - 1).max(start_line);
        let start = utf16_to_char_column(
            &self.lines[start_line],
            range["startColumn"].as_u64().unwrap_or(1).saturating_sub(1) as usize,
        );
        let end = utf16_to_char_column(
            &self.lines[end_line],
            range["endColumn"].as_u64().unwrap_or(1).saturating_sub(1) as usize,
        );
        let prefix =
            self.lines[start_line][..byte_of_char(&self.lines[start_line], start)].to_owned();
        let suffix = self.lines[end_line][byte_of_char(&self.lines[end_line], end)..].to_owned();
        let text = change["text"].as_str().unwrap_or_default();
        let inserted: Vec<&str> = text.split(&*self.eol).collect();
        let mut lines: Vec<String> = Vec::with_capacity(inserted.len());
        lines.push(format!("{prefix}{}", inserted[0]));
        lines.extend(inserted[1..].iter().map(|line| (*line).to_owned()));
        if let Some(last) = lines.last_mut() {
            last.push_str(&suffix);
        }
        self.lines.splice(start_line..=end_line, lines);
    }
}

/// One tab of `$acceptEditorTabModel`'s `IEditorTabGroupDto` (`app/src/host_sync.rs::tab_dto`): identity
/// and state, with the input kept as the wire sent it so custom/notebook/webview kinds survive for W5.
#[derive(Debug, Clone)]
pub struct Tab {
    id: String,
    label: String,
    /// The tab's resource keyed as `uri_key` when the input carries a uri (text and notebook kinds).
    resource: Option<String>,
    input: Value,
    editor_id: Option<String>,
    active: bool,
    pinned: bool,
    preview: bool,
    dirty: bool,
}

impl Tab {
    fn dto(tab: &Value) -> Self {
        let uri = &tab["input"]["uri"];
        let resource = if uri.is_object() {
            Some(uri_key(uri))
        } else {
            None
        };
        Tab {
            id: tab["id"].as_str().unwrap_or_default().to_owned(),
            label: tab["label"].as_str().unwrap_or_default().to_owned(),
            resource,
            input: tab["input"].clone(),
            editor_id: tab["editorId"].as_str().map(str::to_owned),
            active: tab["isActive"].as_bool().unwrap_or(false),
            pinned: tab["isPinned"].as_bool().unwrap_or(false),
            preview: tab["isPreview"].as_bool().unwrap_or(false),
            dirty: tab["isDirty"].as_bool().unwrap_or(false),
        }
    }

    /// The id `$moveTab`/`$closeTab` name a tab by.
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    /// The document key of the tab's resource, for tabs backed by one.
    pub fn resource(&self) -> Option<&str> {
        self.resource.as_deref()
    }

    /// The `TabInputKind` DTO as it arrived.
    pub fn input(&self) -> &Value {
        &self.input
    }

    pub fn editor_id(&self) -> Option<&str> {
        self.editor_id.as_deref()
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn is_pinned(&self) -> bool {
        self.pinned
    }

    pub fn is_preview(&self) -> bool {
        self.preview
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
}

/// One editor group of the tab model (`IEditorTabGroupDto`).
#[derive(Debug, Clone)]
pub struct TabGroup {
    group_id: u32,
    view_column: u32,
    active: bool,
    tabs: Vec<Tab>,
}

impl TabGroup {
    pub fn group_id(&self) -> u32 {
        self.group_id
    }

    pub fn view_column(&self) -> u32 {
        self.view_column
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// The group's tabs in their shown order (`EditorGroupDto.tabs`).
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// The group's active tab, if it has one.
    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.active)
    }
}

/// The mirror itself: every open document by its uri key, plus the editor tab model — both replaced or
/// advanced only by the session's dispatch, in wire order (C4).
#[derive(Debug, Default)]
pub struct Mirror {
    documents: HashMap<String, Document>,
    groups: Vec<TabGroup>,
}

impl Mirror {
    /// `$acceptDocumentsAndEditorsDelta` (ExtHostDocumentsAndEditors): removals first, then additions —
    /// `mainThreadDocumentsAndEditors.ts` sends one delta for a move between groups, and upstream applies
    /// removed before added so a re-added uri ends fresh. The editors half of the delta is W5's editor
    /// mirror, not this one.
    pub fn accept_documents_and_editors_delta(&mut self, delta: &Value) {
        for uri in delta["removedDocuments"].as_array().into_iter().flatten() {
            self.documents.remove(&uri_key(uri));
        }
        for data in delta["addedDocuments"].as_array().into_iter().flatten() {
            if let Some(document) = Document::added(data) {
                self.documents.insert(document.key.clone(), document);
            }
        }
    }

    /// `$acceptModelChanged` (ExtHostDocuments): the event's version and EOL change, then its changes in
    /// array order, then the dirty flag — `mainThreadDocuments.ts` sends exactly `[uri, event, isDirty]`
    /// (a notebook event appends metadata this mirror ignores). A change for a document the delta never
    /// added is dropped, as upstream's lookup misses are.
    pub fn accept_model_changed(&mut self, uri: &Value, event: &Value, dirty: bool) {
        let Some(document) = self.documents.get_mut(&uri_key(uri)) else {
            return;
        };
        document.version_id = event["versionId"]
            .as_u64()
            .unwrap_or(document.version_id as u64) as u32;
        if event["isEolChange"].as_bool().unwrap_or(false)
            && let Some(eol) = event["eol"].as_str()
        {
            document.eol = eol.to_owned();
        }
        for change in event["changes"].as_array().into_iter().flatten() {
            document.apply_change(change);
        }
        document.dirty = dirty;
    }

    /// `$acceptEditorTabModel` (ExtHostEditorTabs): the whole model replaces the old, as
    /// `ExtHostEditorTabs._acceptEditorTabModel` rebuilds its groups from the DTOs.
    pub fn accept_editor_tab_model(&mut self, model: &Value) {
        self.groups = model
            .as_array()
            .into_iter()
            .flatten()
            .map(|group| TabGroup {
                group_id: group["groupId"].as_u64().unwrap_or(0) as u32,
                view_column: group["viewColumn"].as_u64().unwrap_or(0) as u32,
                active: group["isActive"].as_bool().unwrap_or(false),
                tabs: group["tabs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(Tab::dto)
                    .collect(),
            })
            .collect();
    }

    /// The document of one `UriComponents`, if it is open.
    pub fn document(&self, uri: &Value) -> Option<&Document> {
        self.documents.get(&uri_key(uri))
    }

    /// The document of one `uri_key` string.
    pub fn document_by_key(&self, key: &str) -> Option<&Document> {
        self.documents.get(key)
    }

    /// Every open document (`workspace.textDocuments` in W5).
    pub fn documents(&self) -> impl Iterator<Item = &Document> {
        self.documents.values()
    }

    /// The tab model's groups in the order the model carries them.
    pub fn groups(&self) -> &[TabGroup] {
        &self.groups
    }

    /// The active group's active tab — `window.tabGroups.activeTabGroup.activeTab` in W5.
    pub fn active_tab(&self) -> Option<&Tab> {
        self.groups
            .iter()
            .find(|group| group.active)
            .and_then(TabGroup::active_tab)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A tiny deterministic generator (xorshift64*): the astral-plane property tests draw hundreds of
    /// documents and probe every position of each, with no dev-dependency (the workspace table has none).
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn astral_text(rng: &mut Rng) -> String {
        // An alphabet weighted toward what breaks UTF-16 bookkeeping: astral pairs (emoji, CJK extension
        // B, musical notation), BMP accents and CJK, combining marks and a ZWJ, joined at random lengths.
        const POOL: &[&str] = &[
            "a", "Z", "é", "中", "\u{0301}", "𝔘", "𝄞", "🚀", "\u{200D}", "👩", " ", "0",
        ];
        let len = 1 + rng.below(40);
        (0..len).map(|_| POOL[rng.below(POOL.len())]).collect()
    }

    /// FR-004/C5 round trips over astral-plane text: every char boundary survives char → UTF-16 → char,
    /// and every UTF-16 column survives UTF-16 → char → UTF-16 clamped to its char boundary — the exact
    /// semantics the parent's `char_column`/`utf16_column` define for columns inside a surrogate pair.
    #[test]
    fn position_conversion_round_trips_over_astral_plane_text() {
        let mut rng = Rng(0x5EED_5EED_5EED_5EED);
        for _ in 0..300 {
            let text = astral_text(&mut rng);
            let chars = text.chars().count();
            let units = utf16_len(&text);
            for c in 0..=chars {
                assert_eq!(
                    utf16_to_char_column(&text, char_to_utf16_column(&text, c)),
                    c,
                    "char boundary {c} of {text:?} round-trips"
                );
            }
            for u in 0..=units {
                let boundary = char_to_utf16_column(&text, utf16_to_char_column(&text, u));
                // A column is either on a char boundary (round-trips exactly) or inside one surrogate
                // pair (clamps to the pair's end, exactly one unit later — pairs are always two units).
                assert!(
                    boundary == u || boundary == u + 1,
                    "UTF-16 column {u} of {text:?} clamps to its char boundary"
                );
            }
            // The whole-text helpers are the same conversion without a line break in play.
            for c in 0..=chars {
                assert_eq!(
                    utf16_to_char_offset(&text, char_to_utf16_offset(&text, c)),
                    c
                );
            }
        }
    }

    /// The boundary cases by hand: empty text, a line that is one pair, columns at/inside/after the pair,
    /// and the parent port's own clamping of a column past the end.
    #[test]
    fn conversion_clamps_like_the_parents_boundary_code() {
        assert_eq!(utf16_to_char_column("", 0), 0);
        assert_eq!(char_to_utf16_column("", 0), 0);
        // "𝄞" is U+1D11E: two UTF-16 units, one char.
        assert_eq!(utf16_to_char_column("𝄞", 0), 0);
        assert_eq!(
            utf16_to_char_column("𝄞", 1),
            1,
            "inside the pair clamps to after it"
        );
        assert_eq!(utf16_to_char_column("𝄞", 2), 1);
        assert_eq!(
            utf16_to_char_column("𝄞", 99),
            1,
            "past the end clamps to the char count"
        );
        assert_eq!(char_to_utf16_column("𝄞", 1), 2);
        assert_eq!(char_to_utf16_column("a𝄞b", 2), 3);
        assert_eq!(utf16_to_char_column("a𝄞b", 3), 2);
        assert_eq!(utf16_len("a𝄞b"), 4);
    }

    /// The parent sends `IModelAddedData` (`host_sync.rs::model_added_data`); the mirror keys it by the
    /// uri and hands back text, version and the metadata fields.
    #[test]
    fn added_documents_are_mirrored_by_uri() {
        let mut mirror = Mirror::default();
        let uri = json!({ "$mid": 1, "scheme": "file", "authority": "", "path": "/w/a.rs", "query": "", "fragment": "" });
        mirror.accept_documents_and_editors_delta(&json!({
            "removedDocuments": [],
            "addedDocuments": [{ "uri": uri, "versionId": 7, "lines": ["héllo", "𝄞"], "EOL": "\n", "languageId": "rust", "isDirty": true, "isReadonly": false, "encoding": "utf8" }],
        }));
        let document = mirror
            .document(&uri)
            .expect("the added document is mirrored");
        assert_eq!(document.key(), "file:///w/a.rs");
        assert_eq!(document.text(), "héllo\n𝄞");
        assert_eq!(document.version_id(), 7);
        assert!(document.is_dirty());
        assert_eq!(document.language_id(), "rust");
        assert_eq!(document.encoding(), "utf8");
        assert!(!document.is_readonly());
        assert_eq!(mirror.documents().count(), 1);

        mirror.accept_documents_and_editors_delta(
            &json!({ "removedDocuments": [uri], "addedDocuments": [] }),
        );
        assert_eq!(
            mirror.documents().count(),
            0,
            "removal by the same UriComponents drops the document"
        );
        assert!(
            mirror
                .document(&json!({ "scheme": "file", "path": "/w/a.rs" }))
                .is_none()
        );
    }

    /// Distinct `UriComponents` whose concatenation would collide must key distinctly: a `?` in the
    /// path and a query both rendering as `...?b` are two documents, not one.
    #[test]
    fn uris_that_would_collide_keep_distinct_keys() {
        let mut mirror = Mirror::default();
        let path_query = json!({ "$mid": 1, "scheme": "virtual", "authority": "", "path": "/a?b", "query": "", "fragment": "" });
        let query_only = json!({ "$mid": 1, "scheme": "virtual", "authority": "", "path": "/a", "query": "b", "fragment": "" });
        mirror.accept_documents_and_editors_delta(&json!({ "addedDocuments": [
            { "uri": path_query, "versionId": 1, "lines": ["first"], "EOL": "\n", "languageId": "plaintext", "isDirty": false },
            { "uri": query_only, "versionId": 1, "lines": ["second"], "EOL": "\n", "languageId": "plaintext", "isDirty": false },
        ] }));
        assert_eq!(mirror.documents().count(), 2, "the two URIs are distinct documents");
        assert_eq!(mirror.document(&path_query).unwrap().text(), "first");
        assert_eq!(mirror.document(&query_only).unwrap().text(), "second");
    }

    /// `$acceptModelChanged` applies an event: UTF-16 range columns resolve through astral text, the
    /// version and dirty flag track, and an unknown uri is dropped the way upstream drops it.
    #[test]
    fn model_changes_apply_with_utf16_ranges() {
        let mut mirror = Mirror::default();
        let uri = json!({ "$mid": 1, "scheme": "file", "authority": "", "path": "/w/a.rs", "query": "", "fragment": "" });
        mirror.accept_documents_and_editors_delta(&json!({ "addedDocuments": [{ "uri": uri, "versionId": 1, "lines": ["a𝄞b", "second"], "EOL": "\n", "languageId": "rust", "isDirty": false }] }));
        let event = json!({
            // Replace "𝄞" (1-based UTF-16 columns 2..4 on line 1) with "é🚀", and delete line 2's "cond"
            // (columns 3..7) — two changes applied in array order, as upstream applies them.
            "changes": [
                { "range": { "startLineNumber": 1, "startColumn": 2, "endLineNumber": 1, "endColumn": 4 }, "rangeOffset": 1, "rangeLength": 2, "text": "é🚀" },
                { "range": { "startLineNumber": 2, "startColumn": 3, "endLineNumber": 2, "endColumn": 7 }, "rangeOffset": 8, "rangeLength": 4, "text": "" },
            ],
            "eol": "\n",
            "versionId": 2,
            "isUndoing": false,
            "isRedoing": false,
            "isFlush": false,
            "isEolChange": false,
        });
        mirror.accept_model_changed(&uri, &event, true);
        let document = mirror.document(&uri).expect("mirrored");
        assert_eq!(document.lines(), &["aé🚀b".to_string(), "se".to_string()]);
        assert_eq!(document.version_id(), 2);
        assert!(document.is_dirty());

        // A change for a document that was never added changes nothing and never panics.
        mirror.accept_model_changed(
            &json!({ "scheme": "file", "path": "/w/never-opened.rs" }),
            &event,
            false,
        );
        assert_eq!(mirror.documents().count(), 1);
    }

    /// Multi-line insertions and deletions across lines, in a CRLF document: the inserted text arrives in
    /// the document's EOL, and an EOL-change event flips the terminator.
    #[test]
    fn multi_line_changes_and_eol_changes_apply() {
        let mut mirror = Mirror::default();
        let uri = json!({ "$mid": 1, "scheme": "file", "authority": "", "path": "/w/a.txt", "query": "", "fragment": "" });
        mirror.accept_documents_and_editors_delta(&json!({ "addedDocuments": [{ "uri": uri, "versionId": 1, "lines": ["one", "two", "three"], "EOL": "\r\n", "languageId": "plaintext", "isDirty": false }] }));
        // Replace from "tw" through "thr" with "TW\r\nMIDDLE\r\nTH": lines merge and split.
        let event = json!({
            "changes": [{ "range": { "startLineNumber": 2, "startColumn": 1, "endLineNumber": 3, "endColumn": 4 }, "rangeOffset": 5, "rangeLength": 9, "text": "TW\r\nMIDDLE\r\nTH" }],
            "eol": "\r\n",
            "versionId": 2,
        });
        mirror.accept_model_changed(&uri, &event, true);
        assert_eq!(
            mirror.document(&uri).expect("mirrored").lines(),
            &[
                "one".to_string(),
                "TW".to_string(),
                "MIDDLE".to_string(),
                "THee".to_string()
            ]
        );
        assert_eq!(
            mirror.document(&uri).expect("mirrored").text(),
            "one\r\nTW\r\nMIDDLE\r\nTHee"
        );

        // The EOL-change event flips the terminator without touching the lines.
        let eol_event = json!({ "changes": [], "eol": "\n", "versionId": 3, "isEolChange": true });
        mirror.accept_model_changed(&uri, &eol_event, true);
        let document = mirror.document(&uri).expect("mirrored");
        assert_eq!(document.eol(), "\n");
        assert_eq!(document.text(), "one\nTW\nMIDDLE\nTHee");
        assert_eq!(document.version_id(), 3);
    }

    /// The document-level conversion API both ways: `char_offset_at_utf16` and
    /// `utf16_position_at_char_offset` invert each other over an astral multi-line document, at the
    /// positions the facade will ask about (0-based line, 0-based UTF-16 character).
    #[test]
    fn document_positions_convert_both_ways_over_astral_lines() {
        let mut mirror = Mirror::default();
        let uri = json!({ "$mid": 1, "scheme": "untitled", "authority": "", "path": "/Untitled-1", "query": "", "fragment": "" });
        mirror.accept_documents_and_editors_delta(&json!({ "addedDocuments": [{ "uri": uri, "versionId": 1, "lines": ["𝄞x", "é🚀"], "EOL": "\n", "languageId": "plaintext", "isDirty": false }] }));
        let document = mirror.document(&uri).expect("mirrored");
        // Line 0: "𝄞x" — (0, 0) → 0, (0, 2) → 1 (after the pair), (1, 0) → 3 (past "𝄞x\n").
        assert_eq!(document.char_offset_at_utf16(0, 0), 0);
        assert_eq!(document.char_offset_at_utf16(0, 2), 1);
        assert_eq!(document.char_offset_at_utf16(0, 3), 2, "the pair plus x");
        assert_eq!(document.char_offset_at_utf16(1, 0), 3);
        assert_eq!(
            document.char_offset_at_utf16(1, 3),
            5,
            "é is one unit, 🚀 two"
        );
        // Back: char offsets land on (line, UTF-16 character); inside a line, end-of-line clamps.
        assert_eq!(document.utf16_position_at_char_offset(0), (0, 0));
        assert_eq!(document.utf16_position_at_char_offset(1), (0, 2));
        assert_eq!(document.utf16_position_at_char_offset(3), (1, 0));
        assert_eq!(document.utf16_position_at_char_offset(5), (1, 3));
        assert_eq!(
            document.utf16_position_at_char_offset(99),
            (1, 3),
            "past the end clamps to the document end"
        );
        // Round trip across every char offset of the whole text.
        let text = document.text();
        for offset in 0..=text.chars().count() {
            let (line, character) = document.utf16_position_at_char_offset(offset);
            assert_eq!(
                document.char_offset_at_utf16(line, character),
                offset,
                "char offset {offset} round-trips"
            );
        }
    }

    /// `$acceptEditorTabModel` replaces the tab model: the empty group of the handshake, then a model
    /// with text and webview tabs, and the active tab lookup the facade's `tabGroups` API needs.
    #[test]
    fn the_tab_model_replaces_and_exposes_the_active_tab() {
        let mut mirror = Mirror::default();
        mirror.accept_editor_tab_model(
            &json!([{ "isActive": true, "viewColumn": 0, "groupId": 0, "tabs": [] }]),
        );
        assert_eq!(mirror.groups().len(), 1);
        assert!(mirror.groups()[0].is_active());
        assert!(mirror.groups()[0].tabs().is_empty());
        assert!(mirror.active_tab().is_none());

        let text_uri = json!({ "$mid": 1, "scheme": "file", "authority": "", "path": "/w/a.rs", "query": "", "fragment": "" });
        mirror.accept_editor_tab_model(&json!([{
            "isActive": true, "viewColumn": 1, "groupId": 2,
            "tabs": [
                { "id": "2~default-workbench.editors.files.fileEditorInput-file:///w/a.rs ", "label": "a.rs", "input": { "kind": 1, "uri": text_uri }, "editorId": "default", "isActive": true, "isPinned": false, "isPreview": true, "isDirty": true },
                { "id": "2~custom-webviewInput-1 ", "label": "Panel", "input": { "kind": 0 }, "editorId": "workbench.editors.webviewInput", "isActive": false, "isPinned": true, "isPreview": false, "isDirty": false },
            ],
        }]));
        let group = &mirror.groups()[0];
        assert_eq!(group.group_id(), 2);
        assert_eq!(group.view_column(), 1);
        assert_eq!(group.tabs().len(), 2);
        let tab = mirror.active_tab().expect("an active tab");
        assert_eq!(tab.label(), "a.rs");
        assert_eq!(tab.resource(), Some("file:///w/a.rs"));
        assert!(tab.is_preview() && tab.is_dirty() && !tab.is_pinned());
        assert_eq!(tab.input()["kind"], 1);
        let webview = &group.tabs()[1];
        assert_eq!(webview.editor_id(), Some("workbench.editors.webviewInput"));
        assert_eq!(
            webview.resource(),
            None,
            "a no-uri input kind has no document resource"
        );
        assert!(webview.is_pinned());
    }

    /// C5's structural half: the UTF-16 conversion primitives appear in this module and nowhere else in
    /// the crate — a sibling that starts converting would fail this test, keeping the boundary at the
    /// guest-API surface where the design puts it.
    #[test]
    fn utf16_conversion_lives_only_in_this_module() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders = Vec::new();
        let mut stack = vec![src];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).expect("src is readable") {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs")
                    && path.file_name().is_some_and(|name| name != "documents.rs")
                {
                    let text = std::fs::read_to_string(&path).expect("a source file is utf-8");
                    for token in ["encode_utf16", "len_utf16"] {
                        if text.contains(token) {
                            offenders.push(format!("{} uses {token}", path.display()));
                        }
                    }
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "UTF-16 conversion outside the mirror (C5):\n{}",
            offenders.join("\n")
        );
    }
}

//! The extension description registry (`ExtensionDescriptionRegistry`, extensionDescriptionRegistry.ts),
//! translated to the guest: init data's `allExtensions` + `activationEvents` seeded, deltas applied by
//! versionId exactly as `$deltaExtensions` carries them (C4 — a registry that disagrees with the main side is
//! an activation divergence). Order is upstream's `extensionCmp`: builtin, then user, then under development;
//! alphabetical by the location's last segment inside a bucket. "Mine" is init data's `myExtensions`: only
//! those descriptions ever activate here (upstream's `ExtensionDescriptionRegistry.isHostExtension` keeps
//! `api: none` host extensions out of the guest).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use crate::guest::ExtensionDescription;

/// `ExtensionIdentifier` as it serializes on the wire: `{ value, _lower }` (exthost::scan::extension_identifier).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Identifier {
    pub value: String,
    #[serde(rename = "_lower")]
    pub lower: String,
}

impl Identifier {
    pub fn parse(value: &Value) -> Option<Self> {
        serde_json::from_value(value.clone())
            .ok()
            .filter(|id: &Identifier| !id.value.is_empty())
    }

    /// The `{ value, _lower }` JSON the protocol expects back.
    pub fn to_json(&self) -> Value {
        serde_json::json!({ "value": self.value, "_lower": self.lower })
    }
}

/// One extension's registry entry: what the scanner put in `allExtensions`, plus the activation events
/// `readActivationEvents` resolves (explicit `activationEvents` plus the implicit ones the renderer derives
/// from contributions — activation_events.ts).
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: Identifier,
    /// The untouched `IExtensionDescription` (uuid, version, contributions, extensionDependencies…) for the
    /// ExtHost core's API surface (W5).
    pub description: Value,
    pub main: Option<PathBuf>,
    pub is_builtin: bool,
    pub is_under_development: bool,
    pub activation_events: Vec<String>,
}

impl Entry {
    /// Builds the guest-facing description handed to `GuestRuntime::activate`. The parent's
    /// `proposed_api::update` has already resolved `enabledApiProposals` on the stored description; the
    /// guest's `vscode` facade gates proposed API against that allowlist (upstream's checkProposedApiEnabled).
    pub fn guest_description(&self) -> ExtensionDescription {
        ExtensionDescription {
            id: self.id.lower.clone(),
            name: self.id.value.clone(),
            main: self.main.clone(),
            location: PathBuf::from(
                self.description["extensionLocation"]["path"]
                    .as_str()
                    .unwrap_or_default(),
            ),
            enabled_api_proposals: self.description["enabledApiProposals"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        }
    }

    /// The folder-name sort key of upstream's `extensionCmp` (path.posix.basename of the location).
    fn folder_name(&self) -> &str {
        let location = self.description["extensionLocation"]["path"]
            .as_str()
            .unwrap_or_default();
        location.rsplit('/').next().unwrap_or(location)
    }
}

/// The sorted registry with its activation-event index, at one applied `versionId`.
#[derive(Debug, Default)]
pub struct Registry {
    entries: Vec<Entry>,
    /// Lowercased id → index in `entries`.
    by_lower: HashMap<String, usize>,
    /// Activation event → indexes in `entries`, in registry order (the event map preserves it by construction).
    by_event: HashMap<String, Vec<usize>>,
    version_id: u64,
}

impl Registry {
    /// The init-data seed: `extensions.allExtensions` (already scanner-sorted, but sorted again here — the
    /// registry owns its invariant) with `extensions.activationEvents` (map id → events the renderer resolved).
    pub fn from_init(init: &Value) -> Self {
        let mut registry = Registry::default();
        let descriptions = init["extensions"]["allExtensions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let events = init["extensions"]["activationEvents"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let mut entries: Vec<Entry> = descriptions
            .iter()
            .filter_map(|description| entry(description, &events))
            .collect();
        sort(&mut entries);
        registry.rebuild(entries, 1);
        registry
    }

    /// `$startExtensionHost`'s delta and every later `$deltaExtensions`, in wire order (C4): a stale or
    /// repeated `versionId` is dropped, never applied twice or out of order — upstream's registries do the
    /// same through their monotonically increasing `_versionId`. Returns whether this delta was applied
    /// (false for a stale/repeated one), so the session can keep its own `mine` in step under one rule.
    #[must_use = "the caller keeps its own ownership set in step only when the delta applied"]
    pub fn apply_delta(&mut self, delta: &Value) -> bool {
        let version_id = delta["versionId"].as_u64().unwrap_or(0);
        if version_id <= self.version_id {
            return false;
        }
        // Removals first, then additions: upstream removes (an extension can be re-added at another version),
        // then drops extensions whose extensionDependencies loop, and re-indexes. Dependency-loop eviction is
        // W5's dependency handling; the scanner data here cannot construct one.
        let removed: HashSet<String> = delta["toRemove"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Identifier::parse)
            .map(|id| id.lower)
            .collect();
        let mut entries: Vec<Entry> = std::mem::take(&mut self.entries)
            .into_iter()
            .filter(|entry| !removed.contains(&entry.id.lower))
            .collect();
        let events = delta["addActivationEvents"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        entries.extend(
            delta["toAdd"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|description| entry(description, &events)),
        );
        sort(&mut entries);
        self.rebuild(entries, version_id);
        true
    }

    /// Every description, in registry order (upstream's `getAllExtensionDescriptions`).
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn get(&self, lower: &str) -> Option<&Entry> {
        self.by_lower.get(lower).map(|index| &self.entries[*index])
    }

    /// The extensions listening on `event`, in registry order (`getExtensionDescriptionsForActivationEvent`).
    pub fn on_activation_event(&self, event: &str) -> impl Iterator<Item = &Entry> {
        self.by_event
            .get(event)
            .into_iter()
            .flatten()
            .map(|index| &self.entries[*index])
    }

    /// The last applied `versionId` (init seed counts as 1, as upstream's first delta is versionId 1 over
    /// a registry whose initial versionId is 0 — the parent's `$startExtensionHost` delta matches).
    pub fn version_id(&self) -> u64 {
        self.version_id
    }

    /// Re-sorts and re-indexes after the entry list changed; `by_event` lists keep registry order because
    /// they are built walking `entries` in order.
    fn rebuild(&mut self, entries: Vec<Entry>, version_id: u64) {
        self.entries = entries;
        self.by_lower = self
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.id.lower.clone(), index))
            .collect();
        self.by_event.clear();
        for (index, entry) in self.entries.iter().enumerate() {
            for event in &entry.activation_events {
                self.by_event.entry(event.clone()).or_default().push(index);
            }
        }
        self.version_id = version_id;
    }
}

/// One `allExtensions`/`toAdd` description to an entry; descriptions without a parseable identifier are
/// dropped (upstream's scanner refuses them earlier, in extensionPoints.ts). The event map is keyed by id
/// (`ImplicitActivationEvents.createActivationEventsMap` lowercases, `SimpleExtensionService` keeps the
/// original case), so the lookup tries the id's own case first, then lowercase.
fn entry(description: &Value, events: &serde_json::Map<String, Value>) -> Option<Entry> {
    let id = Identifier::parse(&description["identifier"])?;
    let location = description["extensionLocation"]["path"].as_str()?;
    let main = description["main"]
        .as_str()
        .map(|main| resolve_main(Path::new(location), main));
    let events = events.get(&id.value).or_else(|| events.get(&id.lower));
    Some(Entry {
        activation_events: events
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        id,
        description: description.clone(),
        main,
        is_builtin: description["isBuiltin"].as_bool().unwrap_or(false),
        is_under_development: description["isUnderDevelopment"].as_bool().unwrap_or(false),
    })
}

/// `main` names no extension upstream: `./out/extension` means `./out/extension.js` (Node's file resolution
/// tries the file, the `.js` completion, then the folder's `index.js`). The first candidate that exists wins;
/// none-existing keeps the bare path so the error names what the manifest asked for.
fn resolve_main(location: &Path, main: &str) -> PathBuf {
    let base = location.join(main);
    for candidate in [
        base.clone(),
        PathBuf::from(format!("{}.js", base.display())),
        base.join("index.js"),
    ] {
        if candidate.is_file() {
            return candidate;
        }
    }
    base
}

/// `extensionCmp`: builtin < user < under development; alphabetical by folder name inside a bucket.
fn sort(entries: &mut [Entry]) {
    let bucket = |entry: &Entry| {
        if entry.is_builtin {
            0
        } else if entry.is_under_development {
            2
        } else {
            1
        }
    };
    entries.sort_by(|a, b| {
        bucket(a)
            .cmp(&bucket(b))
            .then_with(|| a.folder_name().cmp(b.folder_name()))
    });
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// One scanner-shaped `IExtensionDescription` in `dir/name`.
    fn description(publisher: &str, name: &str, is_builtin: bool) -> Value {
        json!({
            "identifier": { "value": format!("{publisher}.{name}"), "_lower": format!("{publisher}.{name}") },
            "extensionLocation": { "$mid": 1, "scheme": "file", "path": format!("/ext/{name}") },
            "main": "./out/main.js",
            "isBuiltin": is_builtin,
            "isUserBuiltin": false,
            "isUnderDevelopment": false,
        })
    }

    fn init(descriptions: Vec<Value>, events: Value) -> Value {
        json!({ "extensions": { "allExtensions": descriptions, "activationEvents": events, "myExtensions": [] } })
    }

    /// The init seed sorts into upstream's buckets and indexes the renderer-resolved events by id (the map's
    /// keys are the original-case ids, not lowercased).
    #[test]
    fn init_sorts_buckets_and_indexes_events() {
        let user = description("acme", "zebra", false);
        let builtin = description("vscode", "alpha", true);
        let registry = Registry::from_init(&init(
            vec![user, builtin],
            json!({ "vscode.alpha": ["onLanguage:rust", "*"] }),
        ));
        assert_eq!(registry.version_id(), 1);
        let order: Vec<&str> = registry
            .entries()
            .iter()
            .map(|entry| entry.id.value.as_str())
            .collect();
        assert_eq!(order, ["vscode.alpha", "acme.zebra"]);

        let on_rust: Vec<&str> = registry
            .on_activation_event("onLanguage:rust")
            .map(|entry| entry.id.value.as_str())
            .collect();
        assert_eq!(on_rust, ["vscode.alpha"]);
        let on_star: Vec<&str> = registry
            .on_activation_event("*")
            .map(|entry| entry.id.value.as_str())
            .collect();
        assert_eq!(on_star, ["vscode.alpha"]);
        assert!(
            registry
                .on_activation_event("onCommand:none")
                .next()
                .is_none()
        );
        assert!(
            registry
                .get("vscode.alpha")
                .is_some_and(|entry| entry.main.is_some())
        );
    }

    /// Delta application: removals before re-adds, additions take the delta's own `addActivationEvents`, and
    /// a stale or repeated versionId never applies (C4).
    #[test]
    fn deltas_apply_in_version_order() {
        let mut registry =
            Registry::from_init(&init(vec![description("vscode", "alpha", true)], json!({})));
        let applied = registry.apply_delta(&json!({
            "versionId": 2,
            "toRemove": [{ "value": "vscode.alpha", "_lower": "vscode.alpha" }],
            "toAdd": [description("vscode", "alpha", true), description("acme", "beta", false)],
            "addActivationEvents": { "vscode.alpha": ["onCommand:workbench.action.alpha"], "acme.beta": ["*"] },
        }));
        assert!(applied, "a newer versionId applies");
        assert_eq!(registry.version_id(), 2);
        assert_eq!(registry.entries().len(), 2);
        let on_command: Vec<&str> = registry
            .on_activation_event("onCommand:workbench.action.alpha")
            .map(|entry| entry.id.value.as_str())
            .collect();
        assert_eq!(on_command, ["vscode.alpha"]);

        // A stale versionId (replayed $startExtensionHost) changes nothing and reports not-applied.
        let applied = registry.apply_delta(&json!({ "versionId": 2, "toRemove": [{ "value": "acme.beta", "_lower": "acme.beta" }], "toAdd": [], "addActivationEvents": {} }));
        assert!(!applied, "a stale versionId does not apply");
        assert_eq!(registry.entries().len(), 2);
        assert!(registry.get("acme.beta").is_some());
    }
}

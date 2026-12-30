//! The guest-side activator (`ExtensionsActivator`, extHostExtensionActivator.ts): per-extension activation
//! operations (Pending → Activated | Failed), event → extensions resolution against the registry, and eager
//! (`*`) activation in registry order once `$startExtensionHost` lands. A failure poisons only its extension:
//! the operation is recorded `Failed`, reported through the host surface (`$onExtensionActivationError` plus
//! the Window-log line), and every later activation still runs (FR-005, design §5.2).
//!
//! Everything the activator would say to the main side comes back as `Report` data, in run order: `Session`
//! turns reports into protocol calls, and the tests drive the orchestration through the `FakeGuest` double
//! without a socket — the task's proof that orchestration stands without an engine.

use std::collections::{HashMap, HashSet};

use crate::guest::GuestRuntime;
use crate::registry::Registry;

/// Why an extension is being activated (the activation event, or `api` for a direct `$activate`); kept as a
/// plain string — the reason object the guest's API surface sees is W5's facade.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// `$activateByEvent` (or eager startup) with this activation event.
    Event(String),
    /// `$activate` by id (API-driven).
    Api,
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Reason::Event(event) => write!(f, "{event}"),
            Reason::Api => write!(f, "api"),
        }
    }
}

/// Where one extension's activation operation stands (upstream's `ActivationOperation` barrier, made
/// synchronous: this host's dispatch is one thread, so there is nothing to await). `Failed` is terminal for
/// the operation, as upstream's failed-operation promise is what later callers await.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Operation {
    Pending(Reason),
    Activated,
    Failed(String),
}

/// One report to the main side, in run order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Report {
    /// `$onWillActivateExtension` for the id (activation starts).
    WillActivate(String),
    /// `$onExtensionActivationError` for the id with the serialized error message; the same message goes to
    /// the Window log (upstream's `_logService.error` pair lands there through the same report).
    ActivationError { id: String, message: String },
    /// The Window-log line for a failed `deactivate()` (upstream logs and continues shutdown).
    DeactivateError { id: String, message: String },
}

/// How one `$activate` resolves (upstream's `$activate` boolean: did the extension end activated).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activation {
    Activated,
    Failed(String),
}

/// The activator over one registry and one guest engine. No guest (handshake-only build) fails every
/// activation honestly — the same surface an engine build uses for an extension that throws.
pub struct Activator {
    operations: HashMap<String, Operation>,
    /// Ids in the order their activation started: shutdown deactivates in reverse of it (design §5.2).
    activation_order: Vec<String>,
    /// Events already fired (`_alreadyActivatedEvents`): a repeated `$activateByEvent` does not re-run
    /// activations that already completed.
    fired_events: HashSet<String>,
}

impl Default for Activator {
    fn default() -> Self {
        Activator {
            operations: HashMap::new(),
            activation_order: Vec::new(),
            fired_events: HashSet::new(),
        }
    }
}

impl Activator {
    /// `ExtensionDescriptionRegistry.isHostExtension`: only `myExtensions` (the ids the parent assigned this
    /// host) ever activate here; an unknown or not-mine id resolves `None` with no reports, as upstream's
    /// `$activate` resolves false before touching activation.
    pub fn activate_by_id(
        &mut self,
        registry: &Registry,
        mine: &HashSet<String>,
        lower: &str,
        guest: &mut dyn GuestRuntime,
    ) -> (Option<Activation>, Vec<Report>) {
        if !mine.contains(lower) {
            return (None, Vec::new());
        }
        let (activation, reports) = self.activate_one(registry, mine, lower, &Reason::Api, guest);
        (activation, reports)
    }

    /// `$activateByEvent`: every extension listening on the event, in registry order. A repeated event
    /// re-fires nothing that already completed (failed operations stay failed — upstream awaits the same
    /// operation), matching the `_alreadyActivatedEvents` short-circuit.
    pub fn activate_by_event(
        &mut self,
        registry: &Registry,
        mine: &HashSet<String>,
        event: &str,
        guest: &mut dyn GuestRuntime,
    ) -> Vec<Report> {
        self.fired_events.insert(event.to_owned());
        let ids: Vec<String> = registry
            .on_activation_event(event)
            .filter(|entry| mine.contains(&entry.id.lower))
            .map(|entry| entry.id.lower.clone())
            .collect();
        self.activate_all(registry, mine, &ids, &Reason::Event(event.to_owned()), guest)
    }

    /// `$startExtensionHost`'s eager leg: every extension with a `*` activation event, in registry order
    /// (`_handleEagerExtensions`).
    pub fn activate_eager(
        &mut self,
        registry: &Registry,
        mine: &HashSet<String>,
        guest: &mut dyn GuestRuntime,
    ) -> Vec<Report> {
        self.activate_by_event(registry, mine, "*", guest)
    }

    /// `$startExtensionHost`'s startup-finished leg (`_activateAllStartupFinished`): every extension whose
    /// activation events list `onStartupFinished`, in registry order, run once the eager (`*`) leg has
    /// finished (upstream races the eager leg against a 10 s timeout, then always sweeps). The extension host
    /// itself owns this event — the renderer never sends `$activateByEvent('onStartupFinished')` — so an
    /// anchor extension declaring `onStartupFinished` (`port.anchor`) activates only through this sweep.
    /// Unlike `activate_by_event` the sweep does not record `onStartupFinished` as fired: upstream's
    /// `_activateOneStartupFinished` calls `_activateById` directly, so a later explicit `$activateByEvent`
    /// for it would still resolve (its operation is already `Activated`).
    pub fn activate_startup_finished(
        &mut self,
        registry: &Registry,
        mine: &HashSet<String>,
        guest: &mut dyn GuestRuntime,
    ) -> Vec<Report> {
        let ids: Vec<String> = registry
            .on_activation_event("onStartupFinished")
            .filter(|entry| mine.contains(&entry.id.lower))
            .map(|entry| entry.id.lower.clone())
            .collect();
        self.activate_all(
            registry,
            mine,
            &ids,
            &Reason::Event("onStartupFinished".to_owned()),
            guest,
        )
    }

    /// The reverse-of-activation-order deactivation of `terminate` (design §5.2): each activated extension's
    /// `deactivate` runs once; a failure logs and never stops the rest. The null guest deactivates nothing.
    pub fn deactivate_all(&mut self, guest: &mut dyn GuestRuntime) -> Vec<Report> {
        let mut reports = Vec::new();
        let ids: Vec<String> = self
            .activation_order
            .iter()
            .rev()
            .filter(|id| matches!(self.operations.get(id.as_str()), Some(Operation::Activated)))
            .cloned()
            .collect();
        for id in ids {
            if let Err(error) = guest.deactivate(&id) {
                reports.push(Report::DeactivateError {
                    id,
                    message: format!("{error:#}"),
                });
            }
        }
        reports
    }

    /// Whether the extension finished activating successfully (upstream's `isActivated`).
    pub fn is_activated(&self, lower: &str) -> bool {
        matches!(self.operations.get(lower), Some(Operation::Activated))
    }

    /// Whether the event already fired once (`_alreadyActivatedEvents`).
    pub fn has_fired(&self, event: &str) -> bool {
        self.fired_events.contains(event)
    }

    /// Activates each id in order, concatenating every run's reports.
    fn activate_all(
        &mut self,
        registry: &Registry,
        mine: &HashSet<String>,
        ids: &[String],
        reason: &Reason,
        guest: &mut dyn GuestRuntime,
    ) -> Vec<Report> {
        let mut reports = Vec::new();
        for id in ids {
            let (_, run) = self.activate_one(registry, mine, id, reason, guest);
            reports.extend(run);
        }
        reports
    }

    /// One extension's activation operation: an already-completed operation (Activated, or the terminal
    /// Failed) is reported back without re-running; a Pending or new one activates its declared
    /// dependencies first, fires `WillActivate`, runs the guest, and records the outcome. `None`
    /// activation when the id is not in the registry.
    fn activate_one(
        &mut self,
        registry: &Registry,
        mine: &HashSet<String>,
        lower: &str,
        reason: &Reason,
        guest: &mut dyn GuestRuntime,
    ) -> (Option<Activation>, Vec<Report>) {
        match self.operations.get(lower) {
            Some(Operation::Activated) => return (Some(Activation::Activated), Vec::new()),
            Some(Operation::Failed(message)) => {
                return (Some(Activation::Failed(message.clone())), Vec::new());
            }
            // A revisit of a `Pending` operation is a dependency cycle: activation is synchronous on
            // this one thread, so the only `Pending` entry reachable here is an ancestor still on the
            // call stack (A declares B, B declares A). Fail terminally and let the caller's dependency
            // loop report it and stop — recursing would run the stack out and abort the whole host,
            // taking every unrelated extension with it. Unrelated extensions still activate.
            Some(Operation::Pending(_)) => {
                let message = format!("dependency cycle detected while activating '{lower}'");
                self.operations
                    .insert(lower.to_owned(), Operation::Failed(message.clone()));
                return (Some(Activation::Failed(message)), Vec::new());
            }
            None => {}
        }
        let Some(entry) = registry.get(lower) else {
            return (None, Vec::new());
        };
        self.operations
            .insert(lower.to_owned(), Operation::Pending(reason.clone()));
        self.activation_order.push(lower.to_owned());

        let mut reports = vec![Report::WillActivate(entry.id.value.clone())];

        // Activate declared dependencies first (extHostExtensionActivator.ts
        // `_handleActivationRequest`'s dep loop): an extension must not run before a dependency it
        // declares, and a dependency that fails fails it too, without running its activation function.
        // A dependency this host does not own, or one with no `main` (descriptive only, as upstream
        // skips a main-less dependency), is not activated here.
        let dependency_ids: Vec<String> = entry.description["extensionDependencies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|dep| dep.as_str())
            .map(str::to_ascii_lowercase)
            .collect();
        for dependency in dependency_ids {
            let Some(dep_entry) = registry.get(&dependency) else {
                continue;
            };
            if dep_entry.main.is_none() || !mine.contains(&dependency) {
                continue;
            }
            let (dep_activation, dep_reports) =
                self.activate_one(registry, mine, &dependency, reason, guest);
            reports.extend(dep_reports);
            if let Some(Activation::Failed(message)) = dep_activation {
                let message = format!(
                    "Cannot activate '{}' because its dependency '{}' failed: {message}",
                    entry.id.value, dependency
                );
                reports.push(Report::ActivationError {
                    id: entry.id.value.clone(),
                    message: message.clone(),
                });
                self.operations
                    .insert(lower.to_owned(), Operation::Failed(message.clone()));
                return (Some(Activation::Failed(message)), reports);
            }
        }

        let activation = match guest.activate(&entry.guest_description(), &reason.to_string()) {
            Ok(()) => Activation::Activated,
            Err(error) => {
                let message = format!("{error:#}");
                reports.push(Report::ActivationError {
                    id: entry.id.value.clone(),
                    message: message.clone(),
                });
                Activation::Failed(message)
            }
        };
        self.operations.insert(
            lower.to_owned(),
            match &activation {
                Activation::Activated => Operation::Activated,
                Activation::Failed(message) => Operation::Failed(message.clone()),
            },
        );
        (Some(activation), reports)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::guest::FakeGuest;

    /// A registry of three code extensions: `one` and `three` on `onLanguage:rust`, `two` on `*`.
    fn registry() -> Registry {
        let descriptions: Vec<Value> = ["one", "two", "three"]
            .into_iter()
            .map(|name| {
                json!({
                    "identifier": { "value": format!("acme.{name}"), "_lower": format!("acme.{name}") },
                    "extensionLocation": { "$mid": 1, "scheme": "file", "path": format!("/ext/{name}") },
                    "main": "./out/main.js",
                    "isBuiltin": false, "isUserBuiltin": false, "isUnderDevelopment": false,
                })
            })
            .collect();
        Registry::from_init(&json!({
            "extensions": {
                "allExtensions": descriptions,
                "activationEvents": { "acme.one": ["onLanguage:rust"], "acme.two": ["*"], "acme.three": ["onLanguage:rust"] },
                "myExtensions": [],
            },
        }))
    }

    fn mine() -> HashSet<String> {
        ["acme.one", "acme.two", "acme.three"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// FR-003: `$activateByEvent` activates the event's extensions in registry order, firing
    /// `$onWillActivateExtension` before each run; a repeated event does not re-run completed operations.
    #[test]
    fn activation_by_event_in_registry_order() {
        let mut activator = Activator::default();
        let mut guest = FakeGuest::default();
        let reports =
            activator.activate_by_event(&registry(), &mine(), "onLanguage:rust", &mut guest);
        assert_eq!(guest.activated(), ["acme.one", "acme.three"]);
        assert_eq!(
            reports,
            vec![
                Report::WillActivate("acme.one".into()),
                Report::WillActivate("acme.three".into())
            ]
        );

        let reports =
            activator.activate_by_event(&registry(), &mine(), "onLanguage:rust", &mut guest);
        assert_eq!(
            guest.activated(),
            ["acme.one", "acme.three"],
            "no re-activation on a repeated event"
        );
        assert!(reports.is_empty());
        assert!(activator.has_fired("onLanguage:rust"));
    }

    /// Star activation fires every `*` listener in registry order; an extension activated by an earlier event
    /// is not re-run when the star sweep reaches it.
    #[test]
    fn star_activation_runs_once_per_extension() {
        let mut activator = Activator::default();
        let mut guest = FakeGuest::default();
        activator.activate_by_event(&registry(), &mine(), "onLanguage:rust", &mut guest);
        activator.activate_eager(&registry(), &mine(), &mut guest);
        assert_eq!(guest.activated(), ["acme.one", "acme.three", "acme.two"]);
    }

    /// A registry with one `*` extension and two `onStartupFinished` extensions (one also on `*`), the shape
    /// the packaged app shows: `port.anchor` declares `onStartupFinished` and is never sent by the renderer.
    fn startup_registry() -> Registry {
        let descriptions: Vec<Value> = ["star", "anchor", "both"]
            .into_iter()
            .map(|name| {
                json!({
                    "identifier": { "value": format!("acme.{name}"), "_lower": format!("acme.{name}") },
                    "extensionLocation": { "$mid": 1, "scheme": "file", "path": format!("/ext/{name}") },
                    "main": "./out/main.js",
                    "isBuiltin": false, "isUserBuiltin": false, "isUnderDevelopment": false,
                })
            })
            .collect();
        Registry::from_init(&json!({
            "extensions": {
                "allExtensions": descriptions,
                "activationEvents": {
                    "acme.star": ["*"],
                    "acme.anchor": ["onStartupFinished", "onView:anchor.SidebarProvider"],
                    "acme.both": ["*", "onStartupFinished"],
                },
                "myExtensions": [],
            },
        }))
    }

    fn startup_mine() -> HashSet<String> {
        ["acme.star", "acme.anchor", "acme.both"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// FR-005 / the packaged anchor smoke: the host owns `onStartupFinished`, so `$startExtensionHost` must
    /// sweep those extensions after the eager (`*`) leg. Without the sweep `acme.anchor` never activates and
    /// `port.anchor` (activationEvents `["onStartupFinished", "onView:…"]`) stays dark in the real app.
    #[test]
    fn startup_finished_sweep_activates_the_anchor() {
        let mut activator = Activator::default();
        let mut guest = FakeGuest::default();
        let registry = startup_registry();
        let mine = startup_mine();

        let mut reports = activator.activate_eager(&registry, &mine, &mut guest);
        reports.extend(activator.activate_startup_finished(&registry, &mine, &mut guest));

        // Registry order is by id (anchor, both, star): the `*` leg runs acme.both then acme.star; the sweep
        // then picks up acme.anchor (not on `*`) and re-reaches acme.both without re-running it.
        assert_eq!(
            guest.activated(),
            ["acme.both", "acme.star", "acme.anchor"],
            "the onStartupFinished anchor activates after the eager leg"
        );
        assert!(activator.is_activated("acme.anchor"));
        assert_eq!(
            reports,
            vec![
                Report::WillActivate("acme.both".into()),
                Report::WillActivate("acme.star".into()),
                Report::WillActivate("acme.anchor".into()),
            ]
        );
    }

    /// A registry of two code extensions where `acme.alpha` declares `acme.beta` as a dependency, and
    /// only `acme.alpha` listens for the event — so `acme.beta` activates solely through the dependency leg.
    fn dependency_registry() -> Registry {
        let descriptions: Vec<Value> = ["alpha", "beta"]
            .into_iter()
            .map(|name| {
                let mut description = json!({
                    "identifier": { "value": format!("acme.{name}"), "_lower": format!("acme.{name}") },
                    "extensionLocation": { "$mid": 1, "scheme": "file", "path": format!("/ext/{name}") },
                    "main": "./out/main.js",
                    "isBuiltin": false, "isUserBuiltin": false, "isUnderDevelopment": false,
                });
                if name == "alpha" {
                    description["extensionDependencies"] = json!(["acme.beta"]);
                }
                description
            })
            .collect();
        Registry::from_init(&json!({
            "extensions": {
                "allExtensions": descriptions,
                "activationEvents": { "acme.alpha": ["onCommand:workbench.action.alpha"] },
                "myExtensions": [],
            },
        }))
    }

    fn dependency_mine() -> HashSet<String> {
        ["acme.alpha", "acme.beta"].into_iter().map(str::to_owned).collect()
    }

    /// A declared dependency activates before its dependent, even when only the dependent listens.
    #[test]
    fn dependencies_activate_before_the_dependent() {
        let mut activator = Activator::default();
        let mut guest = FakeGuest::default();
        activator.activate_by_event(
            &dependency_registry(),
            &dependency_mine(),
            "onCommand:workbench.action.alpha",
            &mut guest,
        );
        assert_eq!(guest.activated(), ["acme.beta", "acme.alpha"]);
    }

    /// A failing dependency fails its dependent without running the dependent's activation function.
    #[test]
    fn a_failing_dependency_fails_the_dependent() {
        let mut activator = Activator::default();
        let mut guest = FakeGuest::default();
        guest.fail("acme.beta", "beta broke");
        activator.activate_by_event(
            &dependency_registry(),
            &dependency_mine(),
            "onCommand:workbench.action.alpha",
            &mut guest,
        );
        assert_eq!(guest.activated(), ["acme.beta"], "alpha's activation function never ran");
        assert!(!activator.is_activated("acme.alpha"));
    }

    /// A registry where `acme.a` and `acme.b` declare each other (a dependency cycle the scanner can
    /// preserve — `Registry::from_init` does not evict one) and `acme.c` is unrelated.
    fn cycle_registry() -> Registry {
        let make = |name: &str, deps: Option<Vec<&str>>| {
            let mut description = json!({
                "identifier": { "value": format!("acme.{name}"), "_lower": format!("acme.{name}") },
                "extensionLocation": { "$mid": 1, "scheme": "file", "path": format!("/ext/{name}") },
                "main": "./out/main.js",
                "isBuiltin": false, "isUserBuiltin": false, "isUnderDevelopment": false,
            });
            if let Some(deps) = deps {
                description["extensionDependencies"] = json!(deps);
            }
            description
        };
        let descriptions = vec![
            make("a", Some(vec!["acme.b"])),
            make("b", Some(vec!["acme.a"])),
            make("c", None),
        ];
        Registry::from_init(&json!({
            "extensions": {
                "allExtensions": descriptions,
                "activationEvents": {
                    "acme.a": ["onCommand:workbench.action.cycle"],
                    "acme.c": ["onCommand:workbench.action.cycle"],
                },
                "myExtensions": [],
            },
        }))
    }

    /// SC-003 / FR-005: a dependency cycle (`acme.a` ⇄ `acme.b`) must fail both terminals instead of
    /// recursing until the stack overflows and aborts the whole host; every unrelated extension still
    /// activates, and a later `$activate` of a cyclic id reports the failure without re-running.
    #[test]
    fn a_dependency_cycle_fails_terminal_instead_of_aborting() {
        let mut activator = Activator::default();
        let mut guest = FakeGuest::default();
        let mine: HashSet<String> = ["acme.a", "acme.b", "acme.c"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let reports = activator.activate_by_event(
            &cycle_registry(),
            &mine,
            "onCommand:workbench.action.cycle",
            &mut guest,
        );
        // Neither cyclic extension ran its activation function; the unrelated one did.
        assert_eq!(guest.activated(), ["acme.c"]);
        assert!(!activator.is_activated("acme.a"));
        assert!(!activator.is_activated("acme.b"));
        assert!(activator.is_activated("acme.c"));
        // The cycle is reported, not silent: both terminals carry an activation error.
        assert!(
            reports.iter().any(|report| matches!(
                report,
                Report::ActivationError { id, .. } if id == "acme.a"
            )),
            "the cycle origin is reported: {reports:?}"
        );
        assert!(
            reports.iter().any(|report| matches!(
                report,
                Report::ActivationError { id, .. } if id == "acme.b"
            )),
            "the dependent is reported: {reports:?}"
        );

        // The failed operation is terminal: a later `$activate` reports the failure without re-running.
        let (activation, later) = activator.activate_by_id(&cycle_registry(), &mine, "acme.a", &mut guest);
        assert!(matches!(activation, Some(Activation::Failed(_))));
        assert!(later.is_empty());
    }

    /// FR-005 / SC-003: one extension's throw is recorded `Failed` and reported, the next extension on the
    /// same event still activates, and the guest survives to serve the next call.
    #[test]
    fn a_failing_activation_is_isolated() {
        let mut activator = Activator::default();
        let mut guest = FakeGuest::default();
        guest.fail("acme.one", "one broke");
        let registry = registry();

        let reports =
            activator.activate_by_event(&registry, &mine(), "onLanguage:rust", &mut guest);
        // The fake records attempts: acme.one was called and threw, acme.three was still called after it.
        assert_eq!(
            guest.activated(),
            ["acme.one", "acme.three"],
            "the second listener still activated"
        );
        assert_eq!(
            reports,
            vec![
                Report::WillActivate("acme.one".into()),
                Report::ActivationError {
                    id: "acme.one".into(),
                    message: "one broke".into()
                },
                Report::WillActivate("acme.three".into()),
            ],
        );
        // The activator's bookkeeping carries the outcome: one Failed, three Activated.
        assert!(!activator.is_activated("acme.one"));
        assert!(activator.is_activated("acme.three"));

        // The failed operation is terminal: a later `$activate` reports the same failure without re-running.
        let (activation, reports) =
            activator.activate_by_id(&registry, &mine(), "acme.one", &mut guest);
        assert!(
            matches!(activation, Some(Activation::Failed(message)) if message.contains("one broke"))
        );
        assert!(reports.is_empty());
    }

    /// Deactivation runs every activated extension's `deactivate` in reverse activation order; a failing
    /// `deactivate` is reported and never stops the rest (shutdown parity, design §5.2).
    #[test]
    fn deactivation_on_shutdown_in_reverse_order() {
        let mut activator = Activator::default();
        let mut guest = FakeGuest::default();
        let registry = registry();
        activator.activate_by_event(&registry, &mine(), "onLanguage:rust", &mut guest);
        activator.activate_eager(&registry, &mine(), &mut guest);
        guest.fail_deactivate("acme.two", "two would not stop");

        let reports = activator.deactivate_all(&mut guest);
        assert_eq!(guest.deactivated(), ["acme.two", "acme.three", "acme.one"]);
        assert_eq!(
            reports,
            vec![Report::DeactivateError {
                id: "acme.two".into(),
                message: "two would not stop".into()
            }]
        );
    }
}

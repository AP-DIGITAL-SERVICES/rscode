//! gettingStartedContent.ts and gettingStartedService.ts: the built-in walkthroughs and start entries, extension
//! `contributes.walkthroughs`, step progress (`memento/gettingStartedService`), walkthrough metadata and the
//! completion events that mark steps done.
//!
//! Left out of the built-in content: the four Copilot setup steps of Setup (`createCopilotSetupStep`), Beginner's
//! `settingsAndSync` (settings sync), the web-only SetupWeb walkthrough and the remote start entries (Open
//! Repository..., Connect to..., Open Tunnel...).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::contextkey::{Context, Expr};

/// `Memento('gettingStartedService')` in the profile scope: `{ stepId: { done: true } }`.
pub const PROGRESS_KEY: &str = "memento/gettingStartedService";
pub const HIDDEN_KEY: &str = "workbench.welcomePage.hiddenCategories";
pub const METADATA_KEY: &str = "workbench.welcomePage.walkthroughMetadata";
#[cfg(test)]
pub const BUILT_IN_SOURCE: &str = "Built-In";
const DAY_MS: f64 = 24. * 60. * 60. * 1000.;
const NEW_WALKTHROUGH_TIME: f64 = 7. * DAY_MS;
/// gettingStartedService.ts resolves built-in media under this module folder.
pub const MEDIA_FOLDER: &str = "src/vs/workbench/contrib/welcomeGettingStarted/common/media";

pub struct StartEntry {
    pub id: &'static str,
    pub title: fn() -> String,
    pub description: fn() -> String,
    pub icon: &'static str,
    pub when: Option<&'static str>,
    pub command: &'static str,
}

/// `startEntries`, in order (`rankElement` is `-order`). CFactory IDE patch 15: the CFactory actions lead.
pub const START_ENTRIES: [StartEntry; 7] = [
    StartEntry {
        id: "cfactoryStartAgent",
        title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryStartAgent.title"), "Open CFactory Agent").into_owned(),
        description: || {
            crate::nls::localize_key(
                Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryStartAgent.description"),
                "Chat, plan, and edit from the CFactory side bar",
            )
            .into_owned()
        },
        icon: "comment-discussion",
        when: None,
        command: "command:cfactory.SidebarProvider.focus",
    },
    StartEntry {
        id: "cfactoryStartNewTask",
        title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryStartNewTask.title"), "New Agent Task").into_owned(),
        description: || {
            crate::nls::localize_key(
                Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryStartNewTask.description"),
                "Start from intent — describe what you want to build or fix",
            )
            .into_owned()
        },
        icon: "add",
        when: None,
        command: "command:cfactory.plusButtonClicked",
    },
    StartEntry {
        id: "cfactoryStartAgents",
        title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryStartAgents.title"), "Agent Manager").into_owned(),
        description: || {
            crate::nls::localize_key(
                Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryStartAgents.description"),
                "Run and switch between parallel agent sessions",
            )
            .into_owned()
        },
        icon: "organization",
        when: None,
        command: "command:cfactory.agentManagerOpen",
    },
    StartEntry {
        id: "cfactoryStartSettings",
        title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryStartSettings.title"), "CFactory Settings").into_owned(),
        description: || {
            crate::nls::localize_key(
                Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryStartSettings.description"),
                "Models, indexing, autocomplete, and permissions",
            )
            .into_owned()
        },
        icon: "settings-gear",
        when: None,
        command: "command:cfactory.settingsButtonClicked",
    },
    StartEntry {
        id: "topLevelOpenMac",
        title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.openMac.title"), "Open Folder...").into_owned(),
        description: || {
            crate::nls::localize_key(
                Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.openMac.description"),
                "Open a project so indexing and agents can work against your code",
            )
            .into_owned()
        },
        icon: "folder-opened",
        when: Some("!isWeb && isMac"),
        command: "command:workbench.action.files.openFileFolder",
    },
    StartEntry {
        id: "topLevelOpenFolder",
        title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.openFolder.title"), "Open Folder...").into_owned(),
        description: || {
            crate::nls::localize_key(
                Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.openFolder.description"),
                "Open a project so indexing and agents can work against your code",
            )
            .into_owned()
        },
        icon: "folder-opened",
        when: Some("!isWeb && !isMac"),
        command: "command:workbench.action.files.openFolder",
    },
    StartEntry {
        id: "topLevelGitClone",
        title: || {
            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.topLevelGitClone.title"), "Clone Git Repository...").into_owned()
        },
        description: || {
            crate::nls::localize_key(
                Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.topLevelGitClone.description"),
                "Clone a remote repository to start an agent-ready workspace",
            )
            .into_owned()
        },
        icon: "source-control",
        when: Some("config.git.enabled && !git.missing"),
        command: "command:git.clone",
    },
];

#[derive(Clone, Debug, PartialEq)]
pub enum Icon {
    Codicon(&'static str),
    Image(PathBuf),
}

/// An image or video per theme kind: `hcDark`, `hcLight`, `dark`, `light`.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemePaths {
    pub dark: String,
    pub light: String,
    pub hc_dark: String,
    pub hc_light: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Media {
    Image { paths: ThemePaths, alt_text: String },
    Svg { path: PathBuf, alt_text: String },
    /// `path` is a file, or a `gettingStartedContentRegistry` module of `common/media` (`theme_picker`, `empty`).
    Markdown { path: PathBuf, module: Option<&'static str>, base: PathBuf, root: PathBuf },
    Video { paths: ThemePaths, poster: Option<ThemePaths>, alt_text: String, root: PathBuf },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Text(String),
    Link { label: String, href: String, title: Option<String> },
}

/// A `LinkedText`: one line of a step description.
pub type LinkedText = Vec<Node>;

#[derive(Clone, Debug)]
pub struct Step {
    pub id: String,
    pub title: String,
    pub description: Vec<LinkedText>,
    pub when: Option<String>,
    pub completion_events: Vec<String>,
    pub media: Media,
}

#[derive(Clone, Debug)]
pub struct Walkthrough {
    pub id: String,
    pub title: String,
    pub description: String,
    pub is_featured: bool,
    pub next: Option<String>,
    pub icon: Icon,
    pub when: Option<String>,
    pub page_title: String,
    pub order: usize,
    pub source: String,
    pub steps: Vec<Step>,
}

/// `WalkthroughMetaDataType` values; `manaullyOpened` is upstream's spelling of the stored key.
#[derive(Clone, Debug, PartialEq)]
pub struct Metadata {
    pub first_seen: f64,
    pub step_ids: Vec<String>,
    pub manually_opened: bool,
}

/// `WalkthroughsService`: the registered walkthroughs and the session's progress state.
#[derive(Default)]
pub struct Walkthroughs {
    pub walkthroughs: Vec<Walkthrough>,
    progress: Map<String, Value>,
    metadata: Vec<(String, Metadata)>,
    session_events: HashSet<String>,
    /// `completionListeners`: event to step ids, in registration order.
    listeners: Vec<(String, String)>,
}

/// linkedText.ts `LINK_REGEX` (the title's quote backreference written as two alternatives).
fn link_regex() -> &'static Regex {
    static LINK: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    LINK.get_or_init(|| Regex::new(r#"(?i)\[([^\]]+)\]\(((?:https?://|command:|file:)[^\)\s]+)(?: (?:"(.+?)"|'(.+?)'))?\)"#).expect("link regex"))
}

/// `parseLinkedText`.
pub fn parse_linked_text(text: &str) -> LinkedText {
    let mut nodes = Vec::new();
    let mut index = 0;
    for captures in link_regex().captures_iter(text) {
        let whole = captures.get(0).expect("match");
        if whole.start() > index {
            nodes.push(Node::Text(text[index..whole.start()].to_owned()));
        }
        let title = captures.get(3).or(captures.get(4)).map(|title| title.as_str().to_owned());
        nodes.push(Node::Link { label: captures[1].to_owned(), href: captures[2].to_owned(), title });
        index = whole.end();
    }
    if index < text.len() {
        nodes.push(Node::Text(text[index..].to_owned()));
    }
    nodes
}

/// `parseDescription`: one linked text per non-empty line.
pub fn parse_description(description: &str) -> Vec<LinkedText> {
    description.split('\n').filter(|line| !line.is_empty()).map(parse_linked_text).collect()
}

/// A line that is a lone link renders as a button (`buildMarkdownDescription`).
pub fn as_button(line: &LinkedText) -> Option<(&str, &str, Option<&str>)> {
    match line.as_slice() {
        [Node::Link { label, href, title }] => Some((label, href, title.as_deref())),
        _ => None,
    }
}

/// `registerDoneListeners`: the step's events, derived from its button links when it declares none, normalized
/// as the listener keys `progressByEvent` is called with.
pub fn completion_events(step: &Step) -> Vec<String> {
    let mut declared = step.completion_events.clone();
    if declared.is_empty() {
        for line in &step.description {
            let Some((_, href, _)) = as_button(line) else { continue };
            if let Some(command) = href.strip_prefix("command:") {
                declared.push(format!("onCommand:{}", command.split('?').next().unwrap_or(command)));
            } else if href.starts_with("https://") || href.starts_with("http://") {
                declared.push(format!("onLink:{href}"));
            }
        }
    }
    if declared.is_empty() {
        declared.push("stepSelected".into());
    }
    let mut events = Vec::new();
    for event in declared {
        let (kind, argument) = event.split_once(':').unwrap_or((&event, ""));
        let normalized = match kind {
            "onLink" | "onEvent" | "onView" | "onSettingChanged" => event.clone(),
            "onContext" => match Expr::deserialize(argument) {
                Some(expression) => format!("onContext:{}", expression.serialize()),
                None => {
                    eprintln!("Unable to parse context key expression: {argument} in walkthrough step {}", step.id);
                    continue;
                }
            },
            "onStepSelected" | "stepSelected" => format!("stepSelected:{}", step.id),
            "onCommand" => format!("onCommand:{}", argument.strip_prefix("toSide:").unwrap_or(argument)),
            "onExtensionInstalled" | "extensionInstalled" => format!("extensionInstalled:{}", argument.to_lowercase()),
            _ => {
                eprintln!("Unknown completionEvent {event} when registering step {}", step.id);
                continue;
            }
        };
        events.push(normalized);
    }
    events
}

/// A `when` clause that is absent or holds.
pub fn when_holds(when: Option<&str>, context: &dyn Context) -> bool {
    when.and_then(Expr::deserialize).is_none_or(|when| when.evaluate(context))
}

impl Walkthroughs {
    /// The stored progress and metadata; values that do not parse start empty, as `JSON.parse` of a bad value would throw upstream.
    pub fn load(progress: Option<&str>, metadata: Option<&str>) -> Walkthroughs {
        let progress = progress.and_then(|text| serde_json::from_str::<Map<String, Value>>(text).ok()).unwrap_or_default();
        let metadata = metadata.and_then(|text| serde_json::from_str::<Vec<(String, Value)>>(text).ok()).unwrap_or_default();
        let metadata = metadata
            .into_iter()
            .map(|(id, value)| {
                let step_ids = value["stepIDs"].as_array().into_iter().flatten().filter_map(|id| id.as_str().map(str::to_owned)).collect();
                (id, Metadata { first_seen: value["firstSeen"].as_f64().unwrap_or(0.), step_ids, manually_opened: value["manaullyOpened"] == true })
            })
            .collect();
        Walkthroughs { progress, metadata, ..Walkthroughs::default() }
    }

    /// `_registerWalkthrough`: a second walkthrough with a known id is skipped; the steps' completion listeners
    /// are registered, and `onContext:` events whose expression already holds are spent for the session.
    pub fn register(&mut self, walkthrough: Walkthrough, context: &dyn Context) {
        if self.walkthroughs.iter().any(|known| known.id == walkthrough.id) {
            eprintln!("Skipping attempt to overwrite walkthrough. ({})", walkthrough.id);
            return;
        }
        for step in &walkthrough.steps {
            for event in completion_events(step) {
                if let Some(expression) = event.strip_prefix("onContext:").and_then(Expr::deserialize)
                    && expression.evaluate(context)
                {
                    self.session_events.insert(event.clone());
                }
                self.listeners.push((event, step.id.clone()));
            }
        }
        self.walkthroughs.push(walkthrough);
    }

    /// `unregisterExtensionWalkthroughContributions`.
    pub fn unregister(&mut self, id: &str) {
        let Some(index) = self.walkthroughs.iter().position(|walkthrough| walkthrough.id == id) else { return };
        let removed = self.walkthroughs.remove(index);
        self.listeners.retain(|(_, step)| !removed.steps.iter().any(|removed| removed.id == *step));
    }

    pub fn get(&self, id: &str) -> Option<&Walkthrough> {
        self.walkthroughs.iter().find(|walkthrough| walkthrough.id == id)
    }

    /// The step and its walkthrough.
    pub fn step(&self, id: &str) -> Option<(&Walkthrough, &Step)> {
        self.walkthroughs.iter().find_map(|walkthrough| walkthrough.steps.iter().find(|step| step.id == id).map(|step| (walkthrough, step)))
    }

    pub fn is_done(&self, step: &str) -> bool {
        self.progress.get(step).is_some_and(|progress| progress["done"] == true)
    }

    /// `progressByEvent`: once per session per event; returns the steps it marked done.
    pub fn progress_by_event(&mut self, event: &str) -> Vec<String> {
        if !self.session_events.insert(event.to_owned()) {
            return Vec::new();
        }
        let steps: Vec<String> = self.listeners.iter().filter(|(listened, _)| listened == event).map(|(_, step)| step.clone()).collect();
        steps.into_iter().filter(|step| self.progress_step(step)).collect()
    }

    /// `progressStep`: whether the step was not done before.
    pub fn progress_step(&mut self, step: &str) -> bool {
        if self.is_done(step) {
            return false;
        }
        self.progress.insert(step.to_owned(), json!({ "done": true }));
        true
    }

    pub fn deprogress_step(&mut self, step: &str) {
        self.progress.remove(step);
    }

    /// The memento's ids, for Reset Welcome Page Walkthrough Progress.
    pub fn progressed_steps(&self) -> Vec<String> {
        self.progress.keys().cloned().collect()
    }

    pub fn progress_json(&self) -> String {
        Value::Object(self.progress.clone()).to_string()
    }

    /// The listened events of one kind (`onSettingChanged`, `onContext`, `onView`), without the prefix.
    pub fn listened(&self, kind: &str) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        for (event, _) in &self.listeners {
            if let Some(argument) = event.strip_prefix(kind).and_then(|rest| rest.strip_prefix(':'))
                && !found.iter().any(|known| known == argument)
            {
                found.push(argument.to_owned());
            }
        }
        found
    }

    /// An extension walkthrough seen for the first time gets its metadata (`isNewlyInstalled`).
    pub fn note_seen(&mut self, walkthrough: &Walkthrough, now: f64) -> bool {
        if self.metadata.iter().any(|(id, _)| *id == walkthrough.id) {
            return false;
        }
        let step_ids = walkthrough.steps.iter().map(|step| step.id.rsplit('#').next().unwrap_or(&step.id).to_owned()).collect();
        self.metadata.push((walkthrough.id.clone(), Metadata { first_seen: now, step_ids, manually_opened: false }));
        true
    }

    /// `markWalkthroughOpened`.
    pub fn mark_opened(&mut self, id: &str) {
        let Some(steps) = self.get(id).map(|walkthrough| walkthrough.steps.iter().map(|step| step.id.clone()).collect::<Vec<_>>()) else { return };
        if let Some((_, metadata)) = self.metadata.iter_mut().find(|(known, _)| known == id) {
            metadata.manually_opened = true;
            metadata.step_ids = steps;
        }
    }

    pub fn metadata_json(&self) -> String {
        let entries: Vec<Value> = self.metadata.iter().map(|(id, metadata)| json!([id, { "firstSeen": metadata.first_seen, "stepIDs": metadata.step_ids, "manaullyOpened": metadata.manually_opened }])).collect();
        Value::Array(entries).to_string()
    }

    /// `resolveWalkthrough`: (newEntry, newItems, recencyBonus).
    pub fn freshness(&self, walkthrough: &Walkthrough, now: f64) -> (bool, bool, f64) {
        let Some((_, metadata)) = self.metadata.iter().find(|(id, _)| *id == walkthrough.id) else { return (false, false, 0.) };
        let is_new = metadata.first_seen > now - NEW_WALKTHROUGH_TIME;
        let current: Vec<&str> = walkthrough.steps.iter().map(|step| step.id.as_str()).collect();
        let new_items = current.len() != metadata.step_ids.len() || current.iter().zip(&metadata.step_ids).any(|(id, last)| id != last);
        let recency_bonus = ((NEW_WALKTHROUGH_TIME - (now - metadata.first_seen)) / NEW_WALKTHROUGH_TIME).max(0.);
        (is_new && !metadata.manually_opened, new_items, recency_bonus)
    }

    /// gettingStarted.ts `rankWalkthrough`: `None` for a hidden walkthrough.
    pub fn rank(&self, walkthrough: &Walkthrough, hidden: &[String], now: f64) -> Option<f64> {
        if hidden.iter().any(|id| *id == walkthrough.id) {
            return None;
        }
        let (new_entry, new_items, recency_bonus) = self.freshness(walkthrough, now);
        let mut rank = walkthrough.order as f64;
        if walkthrough.is_featured {
            rank += 7.;
        }
        if new_entry {
            rank += 3.;
        }
        if new_items {
            rank += 2.;
        }
        Some(rank + 4. * recency_bonus)
    }

    /// The Walkthroughs list: ranked (stable), then filtered by `when`, at most `limit`; and the count before the limit.
    pub fn ranked(&self, hidden: &[String], now: f64, context: &dyn Context, limit: usize) -> (Vec<&Walkthrough>, usize) {
        let mut ranked: Vec<(&Walkthrough, f64)> = self.walkthroughs.iter().filter(|walkthrough| !walkthrough.steps.is_empty()).filter_map(|walkthrough| Some((walkthrough, self.rank(walkthrough, hidden, now)?))).collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        let active: Vec<&Walkthrough> = ranked.into_iter().map(|(walkthrough, _)| walkthrough).filter(|walkthrough| when_holds(walkthrough.when.as_deref(), context)).collect();
        let count = active.len();
        (active.into_iter().take(limit).collect(), count)
    }

    /// `getWalkthroughCompletionStats`: done and total of the steps whose `when` holds.
    pub fn stats(&self, walkthrough: &Walkthrough, context: &dyn Context) -> (usize, usize) {
        let active: Vec<&Step> = walkthrough.steps.iter().filter(|step| when_holds(step.when.as_deref(), context)).collect();
        (active.iter().filter(|step| self.is_done(&step.id)).count(), active.len())
    }
}

/// `workbench.welcomePage.hiddenCategories`.
pub fn parse_hidden(stored: Option<&str>) -> Vec<String> {
    stored.and_then(|text| serde_json::from_str(text).ok()).unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StartupEditor {
    Readme,
    WelcomePage,
    Terminal,
}

/// startupPage.ts `isStartupPageEnabled` and `run`: what opens at startup. `user_set` is whether the user or
/// workspace sets `workbench.startupEditor`; `old_enabled` is `workbench.welcome.enabled`.
pub fn startup_editor(value: &str, user_set: bool, old_enabled: Option<&Value>, skip_welcome: bool, empty_workbench: bool, has_active_editor: bool) -> Option<StartupEditor> {
    if skip_welcome || has_active_editor {
        return None;
    }
    let old = old_enabled.filter(|value| !value.is_null() && !user_set);
    let enabled = match old {
        Some(old) => old.as_bool().unwrap_or(true),
        None => matches!(value, "welcomePage" | "readme" | "terminal") || (empty_workbench && value == "welcomePageInEmptyWorkbench"),
    };
    if !enabled {
        return None;
    }
    match value {
        "readme" => Some(StartupEditor::Readme),
        "welcomePage" | "welcomePageInEmptyWorkbench" => Some(StartupEditor::WelcomePage),
        "terminal" => Some(StartupEditor::Terminal),
        _ => None,
    }
}

/// The `common/media` module content providers (`gettingStartedContentRegistry`).
pub fn module_content(module: &str) -> &'static str {
    match module {
        "theme_picker" => THEME_PICKER,
        "notebookProfile" => NOTEBOOK_PROFILE,
        _ => "",
    }
}

const THEME_PICKER: &str = r#"
<checklist>
	<div class="theme-picker-row">
		<checkbox when-checked="setTheme:Dark 2026" checked-on="config.workbench.colorTheme == 'Dark 2026'">
			<img width="200" src="./dark.png"/>
			Dark Modern
		</checkbox>
		<checkbox when-checked="setTheme:Light 2026" checked-on="config.workbench.colorTheme == 'Light 2026'">
			<img width="200" src="./light.png"/>
			Light Modern
		</checkbox>
	</div>
	<div class="theme-picker-row">
		<checkbox when-checked="setTheme:Default High Contrast" checked-on="config.workbench.colorTheme == 'Default High Contrast'">
			<img width="200" src="./dark-hc.png"/>
			Dark High Contrast
		</checkbox>
		<checkbox when-checked="setTheme:Default High Contrast Light" checked-on="config.workbench.colorTheme == 'Default High Contrast Light'">
			<img width="200" src="./light-hc.png"/>
			Light High Contrast
		</checkbox>
	</div>
</checklist>
<checkbox class="theme-picker-link" when-checked="command:workbench.action.selectTheme" checked-on="false">
	See More Themes...
</checkbox>
"#;

const NOTEBOOK_PROFILE: &str = r#"
<vertically-centered>
<checklist>
	<checkbox on-checked="command:notebook.setProfile?%7B%22profile%22%3A%22default%22%7D" checked-on="config.notebook.cellFocusIndicator == 'border' && config.notebook.insertToolbarLocation == 'both' && config.notebook.globalToolbar == false && config.notebook.compactView == true && config.notebook.showCellStatusBar == 'visible'">
		<img width="400" src="./notebookThemes/default.png"/>
		Default
	</checkbox>
	<checkbox on-checked="command:notebook.setProfile?%7B%22profile%22%3A%22jupyter%22%7D" checked-on="config.notebook.cellFocusIndicator == 'gutter' && config.notebook.insertToolbarLocation == 'notebookToolbar' && config.notebook.globalToolbar == true && config.notebook.compactView == true  && config.notebook.showCellStatusBar == 'visible'">
		<img width="400" src="./notebookThemes/jupyter.png"/>
		Jupyter
	</checkbox>
	<checkbox on-checked="command:notebook.setProfile?%7B%22profile%22%3A%22colab%22%7D" checked-on="config.notebook.cellFocusIndicator == 'border' && config.notebook.insertToolbarLocation == 'betweenCells' && config.notebook.globalToolbar == false && config.notebook.compactView == false && config.notebook.showCellStatusBar == 'hidden'">
		<img width="400" src="./notebookThemes/colab.png"/>
		Colab
	</checkbox>
</checklist>
</vertically-centered>
"#;

struct BuiltInStep {
    id: &'static str,
    title: fn() -> String,
    description: fn() -> String,
    when: Option<&'static str>,
    completion_events: &'static [&'static str],
    /// `svg:<file>` with its alt text, or `markdown:<module>`.
    media: (&'static str, &'static str),
}

struct BuiltIn {
    id: &'static str,
    title: fn() -> String,
    description: fn() -> String,
    is_featured: bool,
    icon: &'static str,
    when: Option<&'static str>,
    next: Option<&'static str>,
    page_title: fn() -> String,
    steps: &'static [BuiltInStep],
}

const fn step(id: &'static str, title: fn() -> String, description: fn() -> String, when: Option<&'static str>, media: (&'static str, &'static str)) -> BuiltInStep {
    BuiltInStep { id, title, description, when, completion_events: &[], media }
}

const EMPTY: (&str, &str) = ("markdown:empty", "");

const BUILT_INS: [BuiltIn; 4] = [
    BuiltIn {
        id: "Setup",
        // CFactory IDE patch 15: Setup is the CFly Factory onboarding, not the editor's.
        title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.setup.title"), "Get started with CFly Factory").into_owned(),
        description: || {
            crate::nls::localize_key(
                Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.setup.description"),
                "Open the agent, start from a clear intent, and ship with specification-driven development",
            )
            .into_owned()
        },
        is_featured: true,
        icon: "zap",
        when: Some("!isWeb"),
        next: Some("Beginner"),
        page_title: || {
            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.setup.walkthroughPageTitle"), "Setup CFly Factory").into_owned()
        },
        steps: &[
            BuiltInStep {
                id: "cfactoryOpenAgent",
                title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryOpenAgent.title"), "Meet your coding agent").into_owned(),
                description: || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryOpenAgent.description.interpolated",
                        "Open the CFactory side bar to chat, review edits, and drive tasks from natural language.\n{0}",
                        &[&format!(
                            "[{}](command:cfactory.SidebarProvider.focus)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openCFactory"), "Open CFactory")
                        )],
                    )
                },
                when: None,
                completion_events: &["onCommand:cfactory.SidebarProvider.focus", "onView:workbench.view.extension.cfactory-ActivityBar"],
                media: ("svg:learn.svg", "CFactory agent"),
            },
            BuiltInStep {
                id: "cfactoryFirstTask",
                title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryFirstTask.title"), "Start from intent").into_owned(),
                description: || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryFirstTask.description.interpolated",
                        "Describe what you want to build or fix. The agent plans, edits, and runs commands against your workspace.\n{0}",
                        &[&format!(
                            "[{}](command:cfactory.plusButtonClicked)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#newTask"), "New Task")
                        )],
                    )
                },
                when: None,
                completion_events: &["onCommand:cfactory.plusButtonClicked"],
                media: ("svg:commandPalette.svg", "New task"),
            },
            step(
                "cfactoryOpenFolder",
                || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryOpenFolder.title"), "Open your project").into_owned(),
                || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryOpenFolder.description.interpolated",
                        "Indexing and agents work best with a real folder. Open a project to unlock search, edits, and git workflows.\n{0}",
                        &[&format!(
                            "[{}](command:workbench.action.files.openFolder)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openFolder"), "Open Folder")
                        )],
                    )
                },
                Some("workspaceFolderCount == 0"),
                ("svg:openFolder.svg", "Open folder"),
            ),
            BuiltInStep {
                id: "cfactorySettings",
                title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactorySettings.title"), "Tune CFactory settings").into_owned(),
                description: || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactorySettings.description.interpolated",
                        "Configure models, indexing, autocomplete, and permissions — or open native editor settings when you need them.\n{0}",
                        &[&format!(
                            "[{}](command:cfactory.settingsButtonClicked)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openCFactorySettings"), "Open CFactory Settings")
                        )],
                    )
                },
                when: None,
                completion_events: &["onCommand:cfactory.settingsButtonClicked"],
                media: ("svg:settings.svg", "Settings"),
            },
        ],
    },
    BuiltIn {
        id: "SetupAccessibility",
        title: || {
            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.setupAccessibility.title"), "Get Started with Accessibility Features")
                .into_owned()
        },
        description: || {
            crate::nls::localize_key(
                Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.setupAccessibility.description"),
                "Learn the tools and shortcuts that make VS Code accessible. Note that some actions are not actionable from within the context of the walkthrough.",
            )
            .into_owned()
        },
        is_featured: true,
        icon: "zap",
        when: Some("accessibilityModeEnabled"),
        next: Some("Setup"),
        page_title: || {
            crate::nls::localize_key(
                Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.setupAccessibility.walkthroughPageTitle"),
                "Setup VS Code Accessibility",
            )
            .into_owned()
        },
        steps: &[
            step(
                "accessibilityHelp",
                || {
                    crate::nls::localize_key(
                        Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.accessibilityHelp.title"),
                        "Use the accessibility help dialog to learn about features",
                    )
                    .into_owned()
                },
                || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.accessibilityHelp.description.interpolated",
                        "The accessibility help dialog provides information about what to expect from a feature and the commands/keybindings to operate them.\n With focus in an editor, terminal, notebook, chat response, comment, or debug console, the relevant dialog can be opened with the Open Accessibility Help command.\n{0}",
                        &[&format!(
                            "[{}](command:editor.action.accessibilityHelp)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openAccessibilityHelp"), "Open Accessibility Help")
                        )],
                    )
                },
                None,
                EMPTY,
            ),
            step(
                "accessibleView",
                || {
                    crate::nls::localize_key(
                        Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.accessibleView.title"),
                        "Screen reader users can inspect content line by line, character by character in the accessible view.",
                    )
                    .into_owned()
                },
                || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.accessibleView.description.interpolated",
                        "The accessible view is available for the terminal, hovers, notifications, comments, notebook output, chat responses, inline completions, and debug console output.\n With focus in any of those features, it can be opened with the Open Accessible View command.\n{0}",
                        &[&format!(
                            "[{}](command:editor.action.accessibleView)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openAccessibleView"), "Open Accessible View")
                        )],
                    )
                },
                None,
                EMPTY,
            ),
            step(
                "verbositySettings",
                || {
                    crate::nls::localize_key(
                        Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.verbositySettings.title"),
                        "Control the verbosity of aria labels",
                    )
                    .into_owned()
                },
                || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.verbositySettings.description.interpolated",
                        "Screen reader verbosity settings exist for features around the workbench so that once a user is familiar with a feature, they can avoid hearing hints about how to operate it. For example, features for which an accessibility help dialog exists will indicate how to open the dialog until the verbosity setting for that feature has been disabled.\n These and other accessibility settings can be configured by running the Open Accessibility Settings command.\n{0}",
                        &[&format!(
                            "[{}](command:workbench.action.openAccessibilitySettings)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openVerbositySettings"), "Open Accessibility Settings")
                        )],
                    )
                },
                None,
                EMPTY,
            ),
            step(
                "commandPaletteTaskAccessibility",
                || {
                    crate::nls::localize_key(
                        Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.commandPaletteAccessibility.title"),
                        "Unlock productivity with the Command Palette ",
                    )
                    .into_owned()
                },
                || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.commandPaletteAccessibility.description.interpolated",
                        "Run commands without reaching for your mouse to accomplish any task in VS Code.\n{0}",
                        &[&format!(
                            "[{}](command:workbench.action.showCommands)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#commandPalette"), "Open Command Palette")
                        )],
                    )
                },
                None,
                EMPTY,
            ),
            step(
                "keybindingsAccessibility",
                || {
                    crate::nls::localize_key(
                        Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.keyboardShortcuts.title"),
                        "Customize your keyboard shortcuts",
                    )
                    .into_owned()
                },
                || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.keyboardShortcuts.description.interpolated",
                        "Once you have discovered your favorite commands, create custom keyboard shortcuts for instant access.\n{0}",
                        &[&format!(
                            "[{}](command:toSide:workbench.action.openGlobalKeybindings)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#keyboardShortcuts"), "Keyboard Shortcuts")
                        )],
                    )
                },
                None,
                EMPTY,
            ),
            step(
                "accessibilitySignals",
                || {
                    crate::nls::localize_key(
                        Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.accessibilitySignals.title"),
                        "Fine tune which accessibility signals you want to receive via audio or a braille device",
                    )
                    .into_owned()
                },
                || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.accessibilitySignals.description.interpolated",
                        "Accessibility sounds and announcements are played around the workbench for different events.\n These can be discovered and configured using the List Signal Sounds and List Signal Announcements commands.\n{0}\n{1}",
                        &[
                            &format!(
                                "[{}](command:signals.sounds.help)",
                                crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#listSignalSounds"), "List Signal Sounds")
                            ),
                            &format!(
                                "[{}](command:accessibility.announcement.help)",
                                crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#listSignalAnnouncements"), "List Signal Announcements")
                            ),
                        ],
                    )
                },
                None,
                EMPTY,
            ),
            step(
                "hover",
                || {
                    crate::nls::localize_key(
                        Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.hover.title"),
                        "Access the hover in the editor to get more information on a variable or symbol",
                    )
                    .into_owned()
                },
                || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.hover.description.interpolated",
                        "While focus is in the editor on a variable or symbol, a hover can be focused with the Show or Open Hover command.\n{0}",
                        &[&format!(
                            "[{}](command:editor.action.showHover)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#showOrFocusHover"), "Show or Focus Hover")
                        )],
                    )
                },
                None,
                EMPTY,
            ),
            step(
                "goToSymbol",
                || {
                    crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.goToSymbol.title"), "Navigate to symbols in a file")
                        .into_owned()
                },
                || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.goToSymbol.description.interpolated",
                        "The Go to Symbol command is useful for navigating between important landmarks in a document.\n{0}",
                        &[&format!(
                            "[{}](command:editor.action.goToSymbol)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openGoToSymbol"), "Go to Symbol")
                        )],
                    )
                },
                None,
                EMPTY,
            ),
            step(
                "codeFolding",
                || {
                    crate::nls::localize_key(
                        Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.codeFolding.title"),
                        "Use code folding to collapse blocks of code and focus on the code you're interested in.",
                    )
                    .into_owned()
                },
                || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.codeFolding.description.interpolated",
                        "Fold or unfold a code section with the Toggle Fold command.\n{0}\n Fold or unfold recursively with the Toggle Fold Recursively Command\n{1}\n",
                        &[
                            &format!(
                                "[{}](command:editor.toggleFold)",
                                crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#toggleFold"), "Toggle Fold")
                            ),
                            &format!(
                                "[{}](command:editor.toggleFoldRecursively)",
                                crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#toggleFoldRecursively"), "Toggle Fold Recursively")
                            ),
                        ],
                    )
                },
                None,
                EMPTY,
            ),
            step(
                "intellisense",
                || {
                    crate::nls::localize_key(
                        Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.intellisense.title"),
                        "Use Intellisense to improve coding efficiency",
                    )
                    .into_owned()
                },
                || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.intellisense.description.interpolated",
                        "Intellisense suggestions can be opened with the Trigger Intellisense command.\n{0}\n Inline intellisense suggestions can be triggered with Trigger Inline Suggestion\n{1}\n Useful settings include editor.inlineCompletionsAccessibilityVerbose and editor.screenReaderAnnounceInlineSuggestion.",
                        &[
                            &format!(
                                "[{}](command:editor.action.triggerSuggest)",
                                crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#triggerIntellisense"), "Trigger Intellisense")
                            ),
                            &format!(
                                "[{}](command:editor.action.inlineSuggest.trigger)",
                                crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#triggerInlineSuggestion"), "Trigger Inline Suggestion")
                            ),
                        ],
                    )
                },
                None,
                EMPTY,
            ),
            step(
                "accessibilitySettings",
                || {
                    crate::nls::localize_key(
                        Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.accessibilitySettings.title"),
                        "Configure accessibility settings",
                    )
                    .into_owned()
                },
                || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.accessibilitySettings.description.interpolated",
                        "Accessibility settings can be configured by running the Open Accessibility Settings command.\n{0}",
                        &[&format!(
                            "[{}](command:workbench.action.openAccessibilitySettings)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openAccessibilitySettings"), "Open Accessibility Settings")
                        )],
                    )
                },
                None,
                EMPTY,
            ),
            step(
                "dictation",
                || {
                    crate::nls::localize_key(
                        Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.dictation.title"),
                        "Use dictation to write code and text in the editor and terminal",
                    )
                    .into_owned()
                },
                || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.dictation.description.interpolated",
                        "Dictation allows you to write code and text using your voice. It can be activated with the Voice: Start Dictation in Editor command.\n{0}\n For dictation in the terminal, use the Voice: Start Dictation in Terminal and Voice: Stop Dictation in Terminal commands.\n{1}\n{2}",
                        &[
                            &format!(
                                "[{}](command:workbench.action.editorDictation.start)",
                                crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#toggleDictation"), "Voice: Start Dictation in Editor")
                            ),
                            &format!(
                                "[{}](command:workbench.action.terminal.startVoice)",
                                crate::nls::localize_key(
                                    Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#terminalStartDictation"),
                                    "Terminal: Start Dictation in Terminal"
                                )
                            ),
                            &format!(
                                "[{}](command:workbench.action.terminal.stopVoice)",
                                crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#terminalStopDictation"), "Terminal: Stop Dictation in Terminal")
                            ),
                        ],
                    )
                },
                Some("hasSpeechProvider"),
                EMPTY,
            ),
        ],
    },
    BuiltIn {
        id: "Beginner",
        // CFactory IDE patch 15: the fundamentals are the agent workflow, featured beside Setup.
        is_featured: true,
        title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.beginner.title"), "Learn the Fundamentals").into_owned(),
        description: || {
            crate::nls::localize_key(
                Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.beginner.description"),
                "Agents, indexing, parallel sessions, and the SDD loop that keeps shipping",
            )
            .into_owned()
        },
        icon: "lightbulb",
        when: None,
        next: None,
        page_title: || {
            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.beginner.walkthroughPageTitle"), "CFly Factory Fundamentals").into_owned()
        },
        steps: &[
            BuiltInStep {
                id: "cfactoryAgentSessions",
                title: || {
                    crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryAgentSessions.title"), "Run parallel agent sessions")
                        .into_owned()
                },
                description: || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryAgentSessions.description.interpolated",
                        "Open Agent Manager to run multiple tasks side by side, switch sessions, and keep long-running work organized.\n{0}",
                        &[&format!(
                            "[{}](command:cfactory.agentManagerOpen)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openAgentManager"), "Open Agent Manager")
                        )],
                    )
                },
                when: None,
                completion_events: &["onCommand:cfactory.agentManagerOpen"],
                media: EMPTY,
            },
            BuiltInStep {
                id: "cfactoryHistory",
                title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryHistory.title"), "Resume from history").into_owned(),
                description: || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryHistory.description.interpolated",
                        "Pick up earlier conversations and continue where an agent left off without losing context.\n{0}",
                        &[&format!(
                            "[{}](command:cfactory.historyButtonClicked)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openHistory"), "Open History")
                        )],
                    )
                },
                when: None,
                completion_events: &["onCommand:cfactory.historyButtonClicked"],
                media: EMPTY,
            },
            BuiltInStep {
                id: "cfactoryIndexing",
                title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryIndexing.title"), "Index your codebase").into_owned(),
                description: || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryIndexing.description.interpolated",
                        "Local indexing with SQLite vector search is on by default so the agent can find the right files fast. Tune provider and models from CFactory Settings.\n{0}",
                        &[&format!(
                            "[{}](command:cfactory.settingsButtonClicked)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openIndexingSettings"), "Open Indexing Settings")
                        )],
                    )
                },
                when: None,
                completion_events: &["onCommand:cfactory.settingsButtonClicked"],
                media: EMPTY,
            },
            BuiltInStep {
                id: "cfactoryAutocomplete",
                title: || {
                    crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryAutocomplete.title"), "Ship faster with autocomplete")
                        .into_owned()
                },
                description: || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryAutocomplete.description.interpolated",
                        "CFactory autocomplete suggests the next edit as you type. Keep it on while the agent handles larger changes.\n{0}",
                        &[&format!(
                            "[{}](command:cfactory.settingsButtonClicked)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openAutocompleteSettings"), "Open Autocomplete Settings")
                        )],
                    )
                },
                when: None,
                completion_events: &["onCommand:cfactory.settingsButtonClicked"],
                media: EMPTY,
            },
            BuiltInStep {
                id: "cfactorySdd",
                title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactorySdd.title"), "Specify, Agent, Ship").into_owned(),
                description: || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactorySdd.description.interpolated",
                        "Write a clear intent, let the agent implement against your repo, then review diffs and iterate until it ships.\n{0}",
                        &[&format!(
                            "[{}](command:cfactory.plusButtonClicked)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#startSddTask"), "Start a Task")
                        )],
                    )
                },
                when: None,
                completion_events: &["onCommand:cfactory.plusButtonClicked"],
                media: EMPTY,
            },
            BuiltInStep {
                id: "cfactoryReviewGit",
                title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryReviewGit.title"), "Review agent edits in Git").into_owned(),
                description: || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryReviewGit.description.interpolated",
                        "Use Source Control to inspect, stage, and commit what the agent changed — keep humans in the loop before merge.\n{0}",
                        &[&format!(
                            "[{}](command:workbench.view.scm)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openScm"), "Open Source Control")
                        )],
                    )
                },
                when: Some("config.git.enabled && !git.missing"),
                completion_events: &["onCommand:workbench.view.scm"],
                media: EMPTY,
            },
            BuiltInStep {
                id: "cfactoryProfile",
                title: || {
                    crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryProfile.title"), "Sign in and manage your profile")
                        .into_owned()
                },
                description: || {
                    crate::nls::localize_args(
                        "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.cfactoryProfile.description.interpolated",
                        "Connect your CFactory account for models, sync, and team features from Profile.\n{0}",
                        &[&format!(
                            "[{}](command:cfactory.profileButtonClicked)",
                            crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#openProfile"), "Open Profile")
                        )],
                    )
                },
                when: None,
                completion_events: &["onCommand:cfactory.profileButtonClicked"],
                media: EMPTY,
            },
        ],
    },
    BuiltIn {
        id: "notebooks",
        title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.notebook.title"), "Customize Notebooks").into_owned(),
        description: String::new,
        is_featured: false,
        icon: "zap",
        when: Some("config.notebook.experimental.openGettingStarted && userHasOpenedNotebook"),
        next: None,
        page_title: || crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.notebook.walkthroughPageTitle"), "Notebooks").into_owned(),
        steps: &[BuiltInStep {
            id: "notebookProfile",
            title: || {
                crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.notebookProfile.title"), "Select the layout for your notebooks")
                    .into_owned()
            },
            description: || {
                crate::nls::localize_key(
                    Some("vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent#gettingStarted.notebookProfile.description"),
                    "Get notebooks to feel just the way you prefer",
                )
                .into_owned()
            },
            when: Some("userHasOpenedNotebook"),
            completion_events: &["onCommand:notebook.setProfile"],
            media: ("markdown:notebookProfile", ""),
        }],
    },
];

/// `registerWalkthroughs`: the built-in walkthroughs, `order` counting down so the first ranks highest.
pub fn built_in(app_root: &Path) -> Vec<Walkthrough> {
    let media_root = app_root.join(MEDIA_FOLDER);
    let count = BUILT_INS.len();
    BUILT_INS
        .iter()
        .enumerate()
        .map(|(index, walkthrough)| Walkthrough {
            id: walkthrough.id.into(),
            title: branded(&(walkthrough.title)()),
            description: branded(&(walkthrough.description)()),
            is_featured: walkthrough.is_featured,
            next: walkthrough.next.map(Into::into),
            icon: Icon::Codicon(walkthrough.icon),
            when: walkthrough.when.map(Into::into),
            page_title: branded(&(walkthrough.page_title)()),
            order: count - index,
            source: crate::nls::localize_key(Some("vs/workbench/contrib/welcomeGettingStarted/browser/gettingStartedService#builtin"), "Built-In").into_owned(),
            steps: walkthrough.steps.iter().map(|step| built_in_step(step, &media_root)).collect(),
        })
        .collect()
}

fn built_in_step(step: &BuiltInStep, media_root: &Path) -> Step {
    let (kind, alt_text) = step.media;
    let media = match kind.split_once(':') {
        Some(("svg", file)) => Media::Svg { path: media_root.join(file), alt_text: branded(alt_text) },
        Some(("markdown", module)) => Media::Markdown { path: media_root.join(module), module: Some(module_name(module)), base: media_root.to_owned(), root: media_root.to_owned() },
        _ => unreachable!("built-in media is svg or markdown"),
    };
    Step {
        id: step.id.into(),
        title: branded(&(step.title)()),
        description: parse_description(&branded(&(step.description)())),
        when: step.when.map(Into::into),
        completion_events: step.completion_events.iter().map(|event| event.to_string()).collect(),
        media,
    }
}

/// Upstream's built-in texts name the app "VS Code" outright; the port names itself.
fn branded(text: &str) -> String {
    text.replace("VS Code", crate::product::name_long())
}

fn module_name(module: &str) -> &'static str {
    match module {
        "theme_picker" => "theme_picker",
        "notebookProfile" => "notebookProfile",
        _ => "empty",
    }
}

/// The `featuredFor` globs of an extension's walkthroughs, by walkthrough id: `isFeatured` once one matches a file
/// of the workspace (`checkGlobFileExists`).
pub fn featured_for(extension_id: &str, manifest: &Value) -> Vec<(String, Vec<String>)> {
    let mut result = Vec::new();
    for walkthrough in manifest["contributes"]["walkthroughs"].as_array().into_iter().flatten() {
        let (Some(walkthrough_id), Some(globs)) = (walkthrough["id"].as_str(), walkthrough["featuredFor"].as_array()) else { continue };
        let globs: Vec<String> = globs.iter().filter_map(|glob| glob.as_str().map(str::to_owned)).collect();
        if !globs.is_empty() {
            result.push((format!("{extension_id}#{walkthrough_id}"), globs));
        }
    }
    result
}

/// `registerExtensionWalkthroughContributions` for one extension: ids `<extension id>#<walkthrough id>` and
/// `<extension id>#<walkthrough id>#<step id>`. A step without media is dropped with the error upstream throws.
pub fn from_extension(extension_id: &str, location: &Path, manifest: &Value) -> Vec<Walkthrough> {
    let Some(walkthroughs) = manifest["contributes"]["walkthroughs"].as_array() else { return Vec::new() };
    let name = manifest["displayName"].as_str().or(manifest["name"].as_str()).unwrap_or(extension_id).to_owned();
    let mut result = Vec::new();
    for walkthrough in walkthroughs {
        let Some(walkthrough_id) = walkthrough["id"].as_str() else { continue };
        let id = format!("{extension_id}#{walkthrough_id}");
        let mut steps = Vec::new();
        for step in walkthrough["steps"].as_array().into_iter().flatten() {
            let step_id = format!("{id}#{}", step["id"].as_str().unwrap_or_default());
            let Some(media) = extension_media(location, &step["media"], &step_id) else { continue };
            steps.push(Step {
                id: step_id,
                title: step["title"].as_str().unwrap_or_default().to_owned(),
                description: parse_description(step["description"].as_str().unwrap_or_default()),
                when: step["when"].as_str().map(str::to_owned),
                completion_events: step["completionEvents"].as_array().into_iter().flatten().filter_map(|event| event.as_str().map(str::to_owned)).collect(),
                media,
            });
        }
        let icon = walkthrough["icon"].as_str().or(manifest["icon"].as_str());
        result.push(Walkthrough {
            id,
            title: walkthrough["title"].as_str().unwrap_or_default().to_owned(),
            description: walkthrough["description"].as_str().unwrap_or_default().to_owned(),
            is_featured: false,
            next: None,
            icon: icon.map_or(Icon::Codicon("extensions"), |icon| Icon::Image(location.join(icon))),
            when: walkthrough["when"].as_str().map(str::to_owned),
            page_title: name.clone(),
            order: 0,
            source: name.clone(),
            steps,
        });
    }
    result
}

fn extension_media(location: &Path, media: &Value, step_id: &str) -> Option<Media> {
    if media.is_null() {
        eprintln!("missing media in walkthrough step: {step_id}");
        return None;
    }
    if !media["image"].is_null() {
        return Some(Media::Image { paths: theme_paths(location, &media["image"]), alt_text: media["altText"].as_str().unwrap_or_default().to_owned() });
    }
    if let Some(markdown) = media["markdown"].as_str() {
        let path = location.join(markdown);
        let base = path.parent().unwrap_or(location).to_owned();
        return Some(Media::Markdown { path, module: None, base, root: location.to_owned() });
    }
    if let Some(svg) = media["svg"].as_str() {
        return Some(Media::Svg { path: location.join(svg), alt_text: svg.to_owned() });
    }
    if !media["video"].is_null() {
        let poster = (!media["poster"].is_null()).then(|| theme_paths(location, &media["poster"]));
        return Some(Media::Video { paths: theme_paths(location, &media["video"]), poster, alt_text: media["altText"].as_str().unwrap_or_default().to_owned(), root: location.to_owned() });
    }
    eprintln!("Unknown walkthrough format detected for {step_id}");
    None
}

/// `convertExtensionRelativePathsToBrowserURIs`: one path for every theme kind, or `{ hc, hcLight?, dark, light }`.
fn theme_paths(location: &Path, value: &Value) -> ThemePaths {
    let convert = |path: &str| if path.starts_with("https://") { path.to_owned() } else { location.join(path).to_string_lossy().into_owned() };
    if let Some(path) = value.as_str() {
        let path = convert(path);
        return ThemePaths { dark: path.clone(), light: path.clone(), hc_dark: path.clone(), hc_light: path };
    }
    let field = |key: &str| value[key].as_str().map(convert).unwrap_or_default();
    let light = field("light");
    ThemePaths { dark: field("dark"), hc_dark: field("hc"), hc_light: value["hcLight"].as_str().map(convert).unwrap_or_else(|| light.clone()), light }
}

/// Context keys the walkthrough `when` clauses read that only exist in the web or remote workbench.
pub fn platform_context(context: &mut crate::contextkey::KeyContext) {
    context.insert_if_absent("openFolderWorkspaceSupport".into(), json!(true));
    context.insert_if_absent("workspacePlatform".into(), json!("mac"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(pairs: &[(&str, Value)]) -> crate::contextkey::KeyContext {
        let mut context: crate::contextkey::KeyContext = pairs.iter().map(|(key, value)| (key.to_string(), value.clone())).collect();
        platform_context(&mut context);
        context
    }

    fn walkthrough(id: &str, order: usize, featured: bool, steps: Vec<Step>) -> Walkthrough {
        Walkthrough { id: id.into(), title: id.into(), description: String::new(), is_featured: featured, next: None, icon: Icon::Codicon("zap"), when: None, page_title: id.into(), order, source: BUILT_IN_SOURCE.into(), steps }
    }

    fn plain_step(id: &str, description: &str, events: &[&str]) -> Step {
        Step { id: id.into(), title: id.into(), description: parse_description(description), when: None, completion_events: events.iter().map(|event| event.to_string()).collect(), media: Media::Svg { path: PathBuf::new(), alt_text: String::new() } }
    }

    #[test]
    fn parses_linked_text() {
        assert_eq!(parse_linked_text("[Open](command:a.b?%5B1%5D)"), vec![Node::Link { label: "Open".into(), href: "command:a.b?%5B1%5D".into(), title: None }]);
        assert_eq!(
            parse_linked_text("a [x](https://e.com \"T\") b [y](ftp://no)"),
            vec![Node::Text("a ".into()), Node::Link { label: "x".into(), href: "https://e.com".into(), title: Some("T".into()) }, Node::Text(" b [y](ftp://no)".into())]
        );
        assert_eq!(parse_description("one\n\ntwo").len(), 2);
    }

    #[test]
    fn derives_completion_events_from_buttons() {
        let step = plain_step("s", "text [inline](command:not.a.button)\n[Button](command:toSide:workbench.action.openSettings?%5B%5D)\n[Site](https://example.com)", &[]);
        assert_eq!(completion_events(&step), ["onCommand:workbench.action.openSettings", "onLink:https://example.com"]);
        assert_eq!(completion_events(&plain_step("s", "no links", &[])), ["stepSelected:s"]);
        let declared = plain_step("s", "[B](command:x)", &["onCommand:toSide:a.b", "extensionInstalled:Pub.Ext", "onContext:git.state == initialized", "bogus:x"]);
        assert_eq!(completion_events(&declared), ["onCommand:a.b", "extensionInstalled:pub.ext", "onContext:git.state == 'initialized'"]);
    }

    #[test]
    fn progresses_by_event_once_per_session() {
        let mut service = Walkthroughs::load(Some(r#"{"old":{"done":true}}"#), None);
        let steps = vec![plain_step("a", "[Run](command:x.run)", &[]), plain_step("b", "", &["onContext:ready", "onSettingChanged:editor.fontSize"])];
        service.register(walkthrough("w", 1, false, steps), &context(&[("ready", json!(true))]));
        assert!(service.is_done("old"));
        assert_eq!(service.progress_by_event("onCommand:x.run"), ["a"]);
        service.deprogress_step("a");
        assert!(service.progress_by_event("onCommand:x.run").is_empty(), "an event counts once per session");
        // The context already held at registration: the event is spent.
        assert!(service.progress_by_event("onContext:ready").is_empty());
        assert_eq!(service.listened("onSettingChanged"), ["editor.fontSize"]);
        assert_eq!(service.progress_by_event("onSettingChanged:editor.fontSize"), ["b"]);
        assert_eq!(serde_json::from_str::<Value>(&service.progress_json()).unwrap(), json!({ "old": { "done": true }, "b": { "done": true } }));
        let (done, total) = service.stats(service.get("w").unwrap(), &context(&[]));
        assert_eq!((done, total), (1, 2));
    }

    #[test]
    fn ranks_walkthroughs() {
        let now = 100. * DAY_MS;
        let mut service = Walkthroughs::default();
        let built_ins = built_in(Path::new("/app"));
        for walkthrough in built_ins {
            service.register(walkthrough, &context(&[]));
        }
        let extension = walkthrough("pub.ext#tour", 0, false, vec![plain_step("pub.ext#tour#one", "", &[])]);
        assert!(service.note_seen(&extension, now - DAY_MS));
        service.register(extension, &context(&[]));
        // Setup 4 + 7 featured; Beginner 2 + 7 featured; the extension 0 + 3 new + 2 new items (raw step ids stored) + 4 * 6/7 recency.
        let ids = |list: Vec<&Walkthrough>| list.iter().map(|walkthrough| walkthrough.id.clone()).collect::<Vec<_>>();
        let (shown, count) = service.ranked(&[], now, &context(&[]), 5);
        assert_eq!(ids(shown), ["Setup", "Beginner", "pub.ext#tour"]);
        assert_eq!(count, 3);
        let (shown, _) = service.ranked(&["Setup".into()], now, &context(&[("accessibilityModeEnabled", json!(true))]), 5);
        assert_eq!(ids(shown), ["SetupAccessibility", "Beginner", "pub.ext#tour"]);
        service.mark_opened("pub.ext#tour");
        let (new_entry, new_items, recency_bonus) = service.freshness(service.get("pub.ext#tour").unwrap(), now);
        assert_eq!((new_entry, new_items), (false, false));
        assert!((recency_bonus - 6. / 7.).abs() < 1e-9);
        let stored = Walkthroughs::load(None, Some(&service.metadata_json()));
        assert_eq!(stored.metadata, service.metadata);
    }

    #[test]
    fn localized_welcome_preserves_start_and_walkthrough_commands() {
        let _pack = crate::nls::test_pack::set(json!({
            "vs/workbench/contrib/welcomeGettingStarted/common/gettingStartedContent": {
                "gettingStarted.cfactoryStartAgent.title": "Otwórz agenta CFactory",
                "gettingStarted.cfactoryOpenAgent.description.interpolated": "{0}\nOtwórz panel boczny CFactory.",
                "openCFactory": "Otwórz CFactory"
            }
        }));
        assert_eq!((START_ENTRIES[0].title)(), "Otwórz agenta CFactory");
        assert_eq!(START_ENTRIES[0].command, "command:cfactory.SidebarProvider.focus");
        let entries = built_in(Path::new(""));
        assert_eq!(as_button(&entries[0].steps[0].description[0]), Some(("Otwórz CFactory", "command:cfactory.SidebarProvider.focus", None)));
    }

    #[test]
    fn filters_start_entries_and_steps_by_when() {
        let shown = |context: &crate::contextkey::KeyContext| START_ENTRIES.iter().filter(|entry| when_holds(entry.when, context)).map(|entry| entry.id).collect::<Vec<_>>();
        let cfactory: &[&str] = &["cfactoryStartAgent", "cfactoryStartNewTask", "cfactoryStartAgents", "cfactoryStartSettings"];
        let open: &[&str] = if cfg!(target_os = "macos") { &["topLevelOpenMac"] } else { &["topLevelOpenFolder"] };
        assert_eq!(shown(&context(&[("config.git.enabled", json!(true))])), [cfactory, open, &["topLevelGitClone"]].concat());
        assert_eq!(shown(&context(&[("config.git.enabled", json!(true)), ("git.missing", json!(true)), ("workbenchState", json!("workspace"))])), [cfactory, open].concat());
        let beginner = &built_in(Path::new("/app"))[2];
        let steps = |context: &crate::contextkey::KeyContext| beginner.steps.iter().filter(|step| when_holds(step.when.as_deref(), context)).map(|step| step.id.as_str()).collect::<Vec<_>>();
        let empty_window = context(&[("config.git.enabled", json!(true)), ("workspaceFolderCount", json!(0)), ("isWorkspaceTrusted", json!(false))]);
        assert_eq!(
            steps(&empty_window),
            ["cfactoryAgentSessions", "cfactoryHistory", "cfactoryIndexing", "cfactoryAutocomplete", "cfactorySdd", "cfactoryReviewGit", "cfactoryProfile"]
        );
    }

    #[test]
    fn decides_the_startup_editor() {
        assert_eq!(startup_editor("welcomePage", false, None, false, true, false), Some(StartupEditor::WelcomePage));
        assert_eq!(startup_editor("welcomePage", false, None, true, true, false), None);
        assert_eq!(startup_editor("welcomePage", false, None, false, true, true), None);
        assert_eq!(startup_editor("welcomePageInEmptyWorkbench", true, None, false, false, false), None);
        assert_eq!(startup_editor("welcomePageInEmptyWorkbench", true, None, false, true, false), Some(StartupEditor::WelcomePage));
        assert_eq!(startup_editor("none", true, None, false, true, false), None);
        // `workbench.welcome.enabled` decides while `workbench.startupEditor` is not set by the user.
        assert_eq!(startup_editor("welcomePage", false, Some(&json!(false)), false, true, false), None);
        assert_eq!(startup_editor("readme", true, Some(&json!(false)), false, false, false), Some(StartupEditor::Readme));
    }

    #[test]
    fn reads_extension_walkthroughs() {
        let manifest = json!({ "displayName": "Ext", "contributes": { "walkthroughs": [{ "id": "tour", "title": "Tour", "description": "D", "steps": [
            { "id": "one", "title": "One", "description": "[Go](command:ext.go)", "media": { "image": { "light": "l.png", "dark": "d.png", "hc": "h.png" }, "altText": "A" } },
            { "id": "two", "title": "Two", "description": "", "media": { "markdown": "docs/two.md" } },
            { "id": "bad", "title": "Bad", "description": "" }
        ] }] } });
        let walkthroughs = from_extension("pub.ext", Path::new("/ext"), &manifest);
        assert_eq!(walkthroughs[0].id, "pub.ext#tour");
        assert_eq!(walkthroughs[0].source, "Ext");
        let ids: Vec<&str> = walkthroughs[0].steps.iter().map(|step| step.id.as_str()).collect();
        assert_eq!(ids, ["pub.ext#tour#one", "pub.ext#tour#two"]);
        let media = |name: &str| Path::new("/ext").join(name).to_string_lossy().into_owned();
        assert_eq!(walkthroughs[0].steps[0].media, Media::Image { paths: ThemePaths { dark: media("d.png"), light: media("l.png"), hc_dark: media("h.png"), hc_light: media("l.png") }, alt_text: "A".into() });
        assert_eq!(walkthroughs[0].steps[1].media, Media::Markdown { path: "/ext/docs/two.md".into(), module: None, base: "/ext/docs".into(), root: "/ext".into() });
    }
}

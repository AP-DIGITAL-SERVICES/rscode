//! The CFactory IDE's title-bar action cluster (cfly-factory patches `13-layout-control-action-cluster` and
//! `14-titlebar-activity-bar-styles`, FR-018 of the rscode-support spec). Upstream VS Code has no contribution
//! point for `MenuId.LayoutControlMenu` from an extension — the patches register hardcoded `Action2`s — so the
//! port renders the same cluster natively, ahead of the layout toggles, while `cfly.cfactory` is installed and
//! `workbench.layoutControl.type` is not `"menu"`. The composition is a pure function so the window-shape
//! matrix (main / menu-type / auxiliary) is testable without a window.

use serde_json::Value;

/// The brand accent of patch 14: `color: #d2006f !important` on the cluster's codicons and the pill's
/// `background: #d2006f !important`.
pub(super) const ACCENT: u32 = 0xd2006f;

/// Patch 14's hover accent: `#ff2d97` on the codicons' `:hover` and the pill's hover background.
pub(super) const ACCENT_HOVER: u32 = 0xff2d97;

/// Patch 14's pill text and icon: `color: #ffffff !important`.
pub(super) const PILL_FOREGROUND: u32 = 0xffffff;

/// One cluster entry: the codicon, the hover title, the command the click runs, and whether the item renders
/// as the patch-14 pill (bordered label next to the icon) instead of an icon-only button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ClusterItem {
    pub icon: &'static str,
    pub title: &'static str,
    pub command: &'static str,
    pub label: Option<&'static str>,
}

/// The main window's cluster, in the patch-13 order: New Session, the Open Agents pill, then the five icon
/// buttons. Every command is one the `cfly.cfactory` extension registers; the port's `execute_command` dispatches
/// to the extension host when no local command claims the id.
const MAIN_CLUSTER: &[ClusterItem] = &[
    ClusterItem { icon: "add", title: "New Session", command: "cfactory.plusButtonClicked", label: None },
    ClusterItem { icon: "organization", title: "Open Agents", command: "cfactory.agentManagerOpen", label: Some("Open Agents") },
    ClusterItem { icon: "history", title: "Session History", command: "cfactory.historyButtonClicked", label: None },
    ClusterItem { icon: "comment-discussion", title: "CFactoryClaw", command: "cfactory.cfactoryClawOpen", label: None },
    ClusterItem { icon: "extensions", title: "Marketplace", command: "cfactory.marketplaceButtonClicked", label: None },
    ClusterItem { icon: "account", title: "Account", command: "cfactory.profileButtonClicked", label: None },
    ClusterItem { icon: "settings-gear", title: "Settings", command: "cfactory.settingsButtonClicked", label: None },
];

/// The auxiliary window's single entry (patch 14: the coding cluster is hidden and the Open Agents pill
/// relabels to `IDE`); the command focuses the main window's Agent Manager the same way the main window's pill
/// opens it.
const AUXILIARY_CLUSTER: &[ClusterItem] =
    &[ClusterItem { icon: "organization", title: "IDE", command: "cfactory.agentManagerOpen", label: Some("IDE") }];

/// The cluster a title bar shows, given whether `cfly.cfactory` is among the scanned extensions, the
/// `workbench.layoutControl.type` setting and whether the bar belongs to an auxiliary (editor) window. An empty
/// slice renders nothing: without the extension the buttons would be dead, and under `type: "menu"` upstream
/// moves the layout controls into a menu — the patch gates its cluster on the same context key
/// (`ContextKeyExpr.notEquals('config.workbench.layoutControl.type', 'menu')`).
pub(super) fn cluster_items(has_cfactory: bool, layout_control_type: Option<&str>, auxiliary: bool) -> &'static [ClusterItem] {
    if !has_cfactory || layout_control_type == Some("menu") {
        return &[];
    }
    match auxiliary {
        true => AUXILIARY_CLUSTER,
        false => MAIN_CLUSTER,
    }
}

/// Patch 14 hides Compact Mode in an auxiliary window while the product cluster is present; the main window
/// never shows Compact Mode (it is `MenuId.LayoutControlMenu` of the editor part), so only the auxiliary shape
/// reads this.
pub(super) fn compact_mode_hidden(has_cfactory: bool, auxiliary: bool) -> bool {
    has_cfactory && auxiliary
}

/// Whether the scanned extension list contains `cfly.cfactory`.
pub(super) fn has_cfactory_extension(extensions: &[exthost::scan::ScannedExtension]) -> bool {
    extensions.iter().any(|extension| extension.id == "cfly.cfactory")
}

/// The setting value as the predicate reads it: `None`/`"both"`/`"toggles"` keep the buttons.
pub(super) fn layout_control_type(setting: &Value) -> Option<&str> {
    setting.as_str()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_main_window_shows_the_seven_item_cluster() {
        let items = cluster_items(true, None, false);
        assert_eq!(items.len(), 7);
        let commands: Vec<_> = items.iter().map(|item| item.command).collect();
        assert_eq!(
            commands,
            [
                "cfactory.plusButtonClicked",
                "cfactory.agentManagerOpen",
                "cfactory.historyButtonClicked",
                "cfactory.cfactoryClawOpen",
                "cfactory.marketplaceButtonClicked",
                "cfactory.profileButtonClicked",
                "cfactory.settingsButtonClicked",
            ]
        );
        // Patch 14's pill: only Open Agents carries a label in the main window.
        let pills: Vec<_> = items.iter().filter_map(|item| item.label).collect();
        assert_eq!(pills, ["Open Agents"]);
    }

    #[test]
    fn the_menu_layout_control_type_hides_the_cluster() {
        assert!(cluster_items(true, Some("menu"), false).is_empty());
        assert!(cluster_items(true, Some("menu"), true).is_empty());
        // `both` and `toggles` keep the buttons (upstream's layoutActions.ts registers the cluster under the
        // same `notEquals('config.workbench.layoutControl.type', 'menu')` context).
        assert_eq!(cluster_items(true, Some("both"), false).len(), 7);
        assert_eq!(cluster_items(true, Some("toggles"), false).len(), 7);
    }

    #[test]
    fn without_the_cfactory_extension_no_window_shows_the_cluster() {
        assert!(cluster_items(false, None, false).is_empty());
        assert!(cluster_items(false, None, true).is_empty());
    }

    #[test]
    fn an_auxiliary_window_shows_only_the_ide_pill_and_no_compact_mode() {
        let items = cluster_items(true, None, true);
        assert_eq!(
            items,
            &[ClusterItem { icon: "organization", title: "IDE", command: "cfactory.agentManagerOpen", label: Some("IDE") }]
        );
        assert!(compact_mode_hidden(true, true));
        assert!(!compact_mode_hidden(true, false));
        assert!(!compact_mode_hidden(false, true));
    }

    #[test]
    fn the_setting_value_reads_as_the_predicate_expects() {
        assert_eq!(layout_control_type(&json!("menu")), Some("menu"));
        assert_eq!(layout_control_type(&json!(true)), None);
        assert_eq!(layout_control_type(&Value::Null), None);
    }
}

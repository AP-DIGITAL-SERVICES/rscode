use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use config::registry::Registry;
use config::service::Settings;
use exthost::scan::scan_extension;
use gpui::{TestAppContext, VisualTestContext};
use serde_json::{Value, json};

use crate::commands::Outcome;
use crate::host_sync::HostSync;
use crate::languages::Languages;
use crate::theme::load_theme;
use crate::workbench::Workbench;

fn workbench(cx: &mut TestAppContext) -> (gpui::Entity<Workbench>, &mut VisualTestContext) {
    let app_root = Path::new(env!("VSCODE_SRC")).to_path_buf();
    let themes = scan_extension(&app_root.join("extensions/theme-defaults"), true).unwrap();
    let theme = load_theme(&[themes], "Dark Modern").unwrap();
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!("code-gpui-notifications-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(dir.join("User")).unwrap();
    let settings = Arc::new(Mutex::new(Settings::load(Registry::with_extensions(&[]), dir.join("User"), None)));
    let host = HostSync::new(std::sync::mpsc::channel().0);
    let (workbench, cx) = cx.add_window_view(|_, cx| Workbench::new(theme, app_root.clone(), None, Languages::new(&[]), settings, host, cx));
    cx.run_until_parked();
    (workbench, cx)
}

fn show_message(workbench: &gpui::Entity<Workbench>, args: Vec<Value>, cx: &mut VisualTestContext) -> futures::channel::oneshot::Receiver<Result<Value, Value>> {
    let outcome = workbench.update_in(cx, |workbench, window, cx| workbench.show_extension_message(&args, window, cx));
    cx.run_until_parked();
    let Outcome::Pending(reply) = outcome else { panic!("a non-modal message answers when it closes") };
    reply
}

#[gpui::test]
fn modern_ui_remeasures_a_live_notification_with_its_details(cx: &mut TestAppContext) {
    use super::{Position::*, notification_insets};
    let (workbench, cx) = workbench(cx);
    let _reply = show_message(&workbench, vec![json!(1), json!("Hello"), json!({}), json!([{"title": "OK", "handle": 0}])], cx);
    let key = workbench.read_with(cx, |workbench, _| workbench.notifications.model.items[0].key);
    for (modern, row) in [(true, 34.), (false, 42.), (true, 34.)] {
        workbench.update_in(cx, |workbench, window, cx| {
            workbench.update_setting("workbench.experimental.modernUI", json!(modern));
            let mut item = workbench.notifications.model.item(key).unwrap().clone();
            assert!(item.expanded);
            assert_eq!(workbench.notification_height(&item, window), 2. * row);
            item.expanded = false;
            assert_eq!(workbench.notification_height(&item, window), row);
            cx.notify();
        });
        cx.run_until_parked();
    }
    assert_eq!(notification_insets(BottomLeft, false, false, true, true), (7., 29.));
    assert_eq!(notification_insets(BottomRight, false, true, false, true), (3., 3.));
    assert_eq!(notification_insets(BottomRight, false, false, false, true), (7., 11.));
    assert_eq!(notification_insets(TopRight, false, true, true, false), (3., 3.));
    assert_eq!(notification_insets(TopRight, false, false, true, true), (7., 42.));
    assert_eq!(notification_insets(TopRight, true, true, false, false), (4., 32.));
    assert_eq!(notification_insets(BottomRight, true, false, false, true), (8., 32.));
}

#[gpui::test]
fn classic_toasts_fit_whole_actions_and_keep_the_rest_in_the_center(cx: &mut TestAppContext) {
    use gpui::{Modifiers, px, size};
    let (workbench, cx) = workbench(cx);
    workbench.update(cx, |workbench, cx| {
        workbench.update_setting("workbench.experimental.modernUI", json!(false));
        workbench.update_setting("workbench.reduceMotion", json!("on"));
        workbench.update_setting("workbench.statusBar.visible", json!(true));
        cx.notify();
    });
    cx.simulate_resize(size(px(800.), px(300.)));
    let mut replies = ["First", "Second", "Third"].map(|message| {
        show_message(&workbench, vec![json!(1), json!(message), json!({}), json!([{"title": "OK", "handle": 0}])], cx)
    });
    let keys = workbench.read_with(cx, |workbench, _| {
        let ui = &workbench.notifications;
        assert_eq!(ui.model.items.len(), 3);
        ui.toasts.iter().map(|toast| toast.key).collect::<Vec<_>>()
    });
    assert_eq!(keys.len(), 3);
    // VisualTestContext takes static selectors. Reuse the same six across resizes.
    let selectors: Vec<(&'static str, &'static str)> = keys.iter().map(|key| {
        let toast: &str = format!("notification-toast-{key}").leak();
        let button: &str = format!("notification-button-{key}-0").leak();
        (toast, button)
    }).collect();
    for (height, count) in [(300., 1), (800., 3), (300., 1)] {
        cx.simulate_resize(size(px(800.), px(height)));
        cx.run_until_parked();
        for (index, &key) in keys.iter().enumerate() {
            let toast = cx.debug_bounds(selectors[index].0);
            let action = cx.debug_bounds(selectors[index].1);
            assert_eq!(toast.is_some(), index < count);
            assert_eq!(action.is_some(), index < count);
            workbench.read_with(cx, |workbench, _| assert_eq!(workbench.notifications.toast_shown(key), index < count));
            if let (Some(toast), Some(action)) = (toast, action) {
                assert!(toast.top() >= px(0.) && toast.bottom() <= px(height - 22.));
                assert!(action.top() >= toast.top() && action.bottom() <= toast.bottom());
            }
        }
        workbench.update_in(cx, |workbench, window, cx| {
            workbench.focus_toast(|visible, _| visible.last().copied(), window, cx);
            assert_eq!(workbench.notifications.focused, Some(keys[count - 1]));
        });
        cx.run_until_parked();
    }
    let button = cx.debug_bounds(selectors[0].1).unwrap();
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(replies[2].try_recv().unwrap(), Some(Ok(json!(0))));
    workbench.read_with(cx, |workbench, _| {
        let ui = &workbench.notifications;
        assert_eq!(ui.model.items.len(), 2);
        assert!(ui.toast_shown(keys[1]));
        assert!(!ui.toast_shown(keys[2]));
    });
}

#[gpui::test]
fn extension_message_answers_the_picked_item_and_shows_in_the_bell(cx: &mut TestAppContext) {
    let (workbench, cx) = workbench(cx);
    let commands = json!([{ "title": "Yes", "handle": 0, "isCloseAffordance": false }, { "title": "No", "handle": 1, "isCloseAffordance": false }]);
    let mut reply = show_message(&workbench, vec![json!(1), json!("Hello"), json!({}), commands], cx);
    workbench.update(cx, |workbench, _| {
        let item = &workbench.notifications.model.items[0];
        assert_eq!((item.message.raw.as_str(), item.source.as_deref(), item.expanded), ("Hello", Some("Extension"), true));
        assert!(workbench.notifications.toasts_visible());
        assert_eq!(workbench.notifications_tooltip(0), "1 New Notification");
    });
    let key = workbench.read_with(cx, |workbench, _| workbench.notifications.model.items[0].key);
    workbench.update_in(cx, |workbench, window, cx| workbench.run_notification_action(key, 1, window, cx));
    cx.run_until_parked();
    assert_eq!(reply.try_recv().unwrap(), Some(Ok(json!(1))));
    workbench.update(cx, |workbench, _| {
        assert!(workbench.notifications.model.items.is_empty());
        assert!(!workbench.notifications.toasts_visible());
    });
}

#[gpui::test]
fn closing_a_message_answers_undefined_and_center_hides_toasts(cx: &mut TestAppContext) {
    let (workbench, cx) = workbench(cx);
    let mut reply = show_message(&workbench, vec![json!(3), json!("Broken"), json!({}), json!([])], cx);
    workbench.update_in(cx, |workbench, window, cx| drop(workbench.execute_command("notifications.showList", Vec::new(), window, cx)));
    cx.run_until_parked();
    workbench.update_in(cx, |workbench, window, cx| {
        assert!(workbench.notifications.center_visible && !workbench.notifications.toasts_visible());
        assert_eq!(workbench.notifications_tooltip(0), "Hide Notifications");
        assert_eq!(workbench.key_context(window)["notificationCenterVisible"], json!(true));
        drop(workbench.execute_command("notifications.clearAll", Vec::new(), window, cx));
    });
    cx.run_until_parked();
    assert_eq!(reply.try_recv().unwrap(), Some(Ok(Value::Null)));
    workbench.update(cx, |workbench, _| assert!(!workbench.notifications.center_visible && workbench.notifications.model.items.is_empty()));
}

#[gpui::test]
fn do_not_disturb_keeps_info_out_of_toasts_but_not_errors(cx: &mut TestAppContext) {
    let (workbench, cx) = workbench(cx);
    workbench.update_in(cx, |workbench, window, cx| drop(workbench.execute_command("notifications.toggleDoNotDisturbMode", Vec::new(), window, cx)));
    drop(show_message(&workbench, vec![json!(1), json!("Quiet"), json!({}), json!([])], cx));
    workbench.update(cx, |workbench, _| assert!(!workbench.notifications.toasts_visible()));
    drop(show_message(&workbench, vec![json!(3), json!("Loud"), json!({}), json!([])], cx));
    workbench.update(cx, |workbench, _| assert!(workbench.notifications.toasts_visible()));
}

#[gpui::test]
fn run_commands_argument_errors_notify(cx: &mut TestAppContext) {
    let (workbench, cx) = workbench(cx);
    workbench.update_in(cx, |workbench, window, cx| drop(workbench.execute_command("runCommands", vec![json!(5)], window, cx)));
    cx.run_until_parked();
    workbench.update(cx, |workbench, _| {
        let item = &workbench.notifications.model.items[0];
        assert_eq!(item.severity, crate::notifications::Severity::Error);
        assert!(item.message.raw.starts_with("'runCommands' has received an argument with incorrect type"));
    });
}

fn progress(workbench: &gpui::Entity<Workbench>, method: &str, args: Vec<Value>, cx: &mut VisualTestContext) {
    workbench.update_in(cx, |workbench, window, cx| match method {
        "start" => drop(workbench.start_progress(&args, window, cx)),
        "report" => drop(workbench.report_progress(&args, window, cx)),
        _ => drop(workbench.end_progress(&args, window, cx)),
    });
    cx.run_until_parked();
}

#[gpui::test]
fn notification_progress_reports_into_its_toast_and_stays_800ms(cx: &mut TestAppContext) {
    let (workbench, cx) = workbench(cx);
    progress(&workbench, "start", vec![json!(1), json!({ "location": 15, "title": "Working", "cancellable": true }), json!("port.messages")], cx);
    progress(&workbench, "report", vec![json!(1), json!({ "message": "half", "increment": 50 })], cx);
    workbench.update(cx, |workbench, cx| {
        let item = &workbench.notifications.model.items[0];
        assert_eq!(item.message.raw, "Working: half");
        assert_eq!((item.progress.as_ref().unwrap().total, item.progress.as_ref().unwrap().worked), (Some(100.), Some(50.)));
        assert_eq!(item.primary[0].label, "Cancel");
        assert_eq!(item.secondary[0].label, "Manage Extension");
        assert!(workbench.notifications.toast_shown(item.key));
        assert!(workbench.window_progress_entry(cx.background_executor().now()).is_none());
    });
    progress(&workbench, "end", vec![json!(1)], cx);
    assert_eq!(workbench.read_with(cx, |workbench, _| workbench.notifications.model.items.len()), 1);
    cx.executor().advance_clock(std::time::Duration::from_millis(800));
    cx.run_until_parked();
    assert!(workbench.read_with(cx, |workbench, _| workbench.notifications.model.items.is_empty()));
}

#[gpui::test]
fn window_progress_is_a_silent_notification_shown_in_the_status_bar(cx: &mut TestAppContext) {
    let (workbench, cx) = workbench(cx);
    progress(&workbench, "start", vec![json!(2), json!({ "location": 10, "title": "Indexing", "source": { "label": "Port", "id": "port.messages" } })], cx);
    assert!(workbench.read_with(cx, |workbench, _| workbench.notifications.model.items.is_empty()));
    cx.executor().advance_clock(std::time::Duration::from_millis(150));
    cx.run_until_parked();
    progress(&workbench, "report", vec![json!(2), json!({ "message": "src" })], cx);
    workbench.update(cx, |workbench, _| {
        assert_eq!(workbench.notifications.model.items[0].message.raw, "Indexing: src");
        assert!(!workbench.notifications.toasts_visible());
    });
    cx.executor().advance_clock(std::time::Duration::from_millis(150));
    cx.run_until_parked();
    let entry = |cx: &mut VisualTestContext| workbench.read_with(cx, |workbench, cx| workbench.window_progress_entry(cx.background_executor().now()));
    let shown = entry(cx).unwrap();
    assert_eq!((shown.text.as_str(), shown.tooltip.as_ref().and_then(serde_json::Value::as_str), shown.show_progress), ("Indexing: src", Some("[Port] Indexing: src"), true));
    progress(&workbench, "end", vec![json!(2)], cx);
    assert!(workbench.read_with(cx, |workbench, _| workbench.notifications.model.items.is_empty()));
    // withWindowProgress keeps the entry 150ms after it showed.
    assert!(entry(cx).is_some());
    cx.executor().advance_clock(std::time::Duration::from_millis(150));
    cx.run_until_parked();
    assert!(entry(cx).is_none());
}

#[test]
fn the_purge_timeout_runs_in_the_background_and_waits_for_focus_only_once_it_ends() {
    use super::{PurgeTimer, next_purge_timer};
    use std::time::{Duration, Instant};
    let timeout = Duration::from_secs(10);
    let shown = Instant::now();
    let running = PurgeTimer::Running(shown + timeout);
    // A blur before the timeout ends leaves it running, as the reference's setTimeout does.
    assert_eq!(next_purge_timer(running, shown + Duration::from_secs(3), false, false, timeout), Some(running));
    assert_eq!(next_purge_timer(running, shown + timeout, true, false, timeout), None);
    assert_eq!(next_purge_timer(running, shown + timeout, false, false, timeout), Some(PurgeTimer::WaitingForFocus));
    let back = shown + Duration::from_secs(30);
    assert_eq!(next_purge_timer(PurgeTimer::WaitingForFocus, back, true, false, timeout), Some(PurgeTimer::Running(back + timeout)));
    assert_eq!(next_purge_timer(running, shown + timeout, true, true, timeout), Some(PurgeTimer::Running(shown + timeout * 2)));
}

#[gpui::test]
fn window_progress_moves_into_the_open_center_and_back(cx: &mut TestAppContext) {
    let (workbench, cx) = workbench(cx);
    progress(&workbench, "start", vec![json!(2), json!({ "location": 10, "title": "Window progress" })], cx);
    cx.executor().advance_clock(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    let entry = |cx: &mut VisualTestContext| workbench.read_with(cx, |workbench, cx| workbench.window_progress_entry(cx.background_executor().now()));
    assert!(entry(cx).is_some());
    workbench.update_in(cx, |workbench, window, cx| drop(workbench.execute_command("notifications.showList", Vec::new(), window, cx)));
    cx.run_until_parked();
    assert_eq!(workbench.read_with(cx, |workbench, _| workbench.notifications.model.items.len()), 1);
    assert!(entry(cx).is_none());
    workbench.update_in(cx, |workbench, window, cx| drop(workbench.execute_command("notifications.hideList", Vec::new(), window, cx)));
    cx.run_until_parked();
    assert!(entry(cx).is_some());
}

#[gpui::test]
fn localized_notification_preserves_extension_text_and_action_handles(cx: &mut TestAppContext) {
    let (workbench, cx) = workbench(cx);
    let _pack = crate::nls::test_pack::set(json!({
        "vs/workbench/api/browser/mainThreadMessageService": { "manageExtension": "Zarządzaj rozszerzeniem" },
        "vs/workbench/browser/parts/notifications/notificationsStatus": { "oneNotification": "Jedno nowe powiadomienie" }
    }));
    let source = json!({ "source": { "identifier": { "value": "pub.example" }, "label": "Example" } });
    let mut reply = show_message(&workbench, vec![json!(1), json!("Hello {1}"), source, json!([{ "title": "Open", "handle": 42 }])], cx);
    let key = workbench.read_with(cx, |workbench, _| {
        let item = &workbench.notifications.model.items[0];
        assert_eq!(item.message.raw, "Hello {1}");
        assert_eq!(item.primary[0].label, "Open");
        assert_eq!(item.secondary[0].label, "Zarządzaj rozszerzeniem");
        assert_eq!(workbench.notifications_tooltip(0), "Jedno nowe powiadomienie");
        item.key
    });
    workbench.update_in(cx, |workbench, window, cx| workbench.run_notification_action(key, 0, window, cx));
    cx.run_until_parked();
    assert_eq!(reply.try_recv().unwrap(), Some(Ok(json!(42))));
}

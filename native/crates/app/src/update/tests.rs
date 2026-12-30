use std::io::{Read, Write};
use std::net::TcpListener;

use serde_json::json;

use super::*;

fn build() -> Build {
    Build { version: semver::Version::parse("1.148.0").unwrap(), release: 0, commit: "aaaa".into(), timestamp: 1_000 }
}

/// The running platform, the key the manifest's `platforms` map carries (VS Code's target platform name).
const PLATFORM: &str = "darwin-arm64";

/// A manifest's `released` field: the test timestamps are ms since the epoch.
fn released(timestamp: i64) -> String {
    chrono::DateTime::from_timestamp_millis(timestamp).unwrap().to_rfc3339()
}

fn entry(version: &str, timestamp: i64) -> Vec<u8> {
    release(version, "1.148.0", timestamp)
}

/// A channel manifest: the Factory's `update-manifest.json`, one platform's artifact under `platforms`.
fn release(version: &str, product_version: &str, timestamp: i64) -> Vec<u8> {
    json!({
        "channel": "stable",
        "version": product_version,
        "commit": version,
        "quality": "stable",
        "released": released(timestamp),
        "platforms": { PLATFORM: { "name": "cfly-factory-darwin-arm64.zip", "url": "cfly-factory-darwin-arm64.zip", "sha256": "AB".repeat(32) } },
    })
    .to_string()
    .into_bytes()
}

const FEED: &str = "https://ide-downloads.cfly.ai/ide/rscode/stable/update-manifest.json";

#[test]
fn each_channel_has_its_manifest_under_the_factory_cdn() {
    let cdn = "https://ide-downloads.cfly.ai/ide/rscode";
    assert_eq!(feed_url(cdn, "latest"), FEED);
    assert_eq!(feed_url(&format!("{cdn}/"), "pre-release"), "https://ide-downloads.cfly.ai/ide/rscode/dev/update-manifest.json");
}

#[test]
fn a_higher_version_is_an_update_and_a_lower_one_never() {
    let on = |version: &str, timestamp: i64| Build { version: semver::Version::parse(version).unwrap(), release: 0, commit: "aaaa".into(), timestamp };
    let offered = |feed: &[u8], build: &Build| parse_feed(FEED, 200, feed, PLATFORM, build).unwrap().map(|update| update.product_version);
    // Only stable releases: the next stable.
    assert_eq!(offered(&release("bbbb", "1.148.0", 2_000), &on("1.147.0", 1_000)).as_deref(), Some("1.148.0"));
    // A newer Insiders build on the pre-release channel, then a later build of the same Insiders version.
    assert_eq!(offered(&release("bbbb", "1.149.0-insider", 3_000), &on("1.148.0", 2_000)).as_deref(), Some("1.149.0-insider"));
    assert_eq!(offered(&release("dddd", "1.149.0-insider", 3_500), &on("1.149.0-insider", 3_000)).as_deref(), Some("1.149.0-insider"));
    // The stable of the running Insiders version, on either channel.
    assert_eq!(offered(&release("cccc", "1.149.0", 4_000), &on("1.149.0-insider", 3_000)).as_deref(), Some("1.149.0"));
    // Switched to latest on an Insiders build newer than the latest stable: no downgrade, even from a later build.
    assert_eq!(offered(&release("cccc", "1.148.0", 4_000), &on("1.149.0-insider", 3_000)), None);
    // The same version: only a later build.
    assert_eq!(offered(&release("cccc", "1.148.0", 2_500), &on("1.148.0", 2_000)).as_deref(), Some("1.148.0"));
    assert!(parse_feed(FEED, 200, &release("cccc", "next", 4_000), PLATFORM, &on("1.148.0", 2_000)).is_err());
}

#[test]
fn the_vscode_version_then_the_release_then_the_timestamp_decide() {
    let on = |version: &str, release: u64, timestamp: i64| Build { version: semver::Version::parse(version).unwrap(), release, commit: "aaaa".into(), timestamp };
    // The manifest's `version` is the display version: its fourth number is the release (`with_release`).
    let offered = |display: &str, timestamp: i64, build: &Build| parse_feed(FEED, 200, &release("bbbb", display, timestamp), PLATFORM, build).unwrap().map(|update| update.product_version);
    // The same VS Code version, a higher release: an update even when built earlier.
    assert_eq!(offered("1.148.0.2", 500, &on("1.148.0", 1, 1_000)).as_deref(), Some("1.148.0.2"));
    // A lower release is never one, even built later.
    assert_eq!(offered("1.148.0.1", 2_000, &on("1.148.0", 2, 1_000)), None);
    // The same release: only a later build.
    assert_eq!(offered("1.148.0.2-insider", 2_000, &on("1.148.0-insider", 2, 1_000)).as_deref(), Some("1.148.0.2-insider"));
    assert_eq!(offered("1.148.0.2", 1_000, &on("1.148.0", 2, 1_000)), None);
    // A higher VS Code version with release 1 beats a lower one with release 9, and never the other way.
    assert_eq!(offered("1.149.0.1", 500, &on("1.148.0", 9, 1_000)).as_deref(), Some("1.149.0.1"));
    assert_eq!(offered("1.148.0.9", 2_000, &on("1.149.0", 1, 1_000)), None);
    // A display version without a release is release 0, as is a build without one.
    assert_eq!(offered("1.148.0", 2_000, &on("1.148.0", 1, 1_000)), None);
    assert_eq!(offered("1.148.0.1", 500, &on("1.148.0", 0, 1_000)).as_deref(), Some("1.148.0.1"));
    assert_eq!(offered("1.148.0", 2_000, &on("1.148.0", 0, 1_000)).as_deref(), Some("1.148.0"));
}

#[test]
fn a_release_that_is_not_a_non_negative_integer_is_refused() {
    for display in ["1.148.0.x", "1.148.0.1.2"] {
        assert!(parse_feed(FEED, 200, &release("bbbb", display, 2_000), PLATFORM, &build()).is_err(), "{display}");
    }
}

#[test]
fn a_later_build_is_an_update_with_its_zip_beside_the_manifest() {
    let update = parse_feed(FEED, 200, &entry("bbbb", 2_000), PLATFORM, &build()).unwrap().unwrap();
    assert_eq!(update.url, "https://ide-downloads.cfly.ai/ide/rscode/stable/cfly-factory-darwin-arm64.zip");
    assert_eq!(update.sha256hash, "ab".repeat(32));
    assert_eq!((update.version.as_str(), update.product_version.as_str(), update.timestamp), ("bbbb", "1.148.0", 2_000));
}

#[test]
fn the_same_or_an_older_build_is_no_update() {
    assert_eq!(parse_feed(FEED, 200, &entry("bbbb", 1_000), PLATFORM, &build()).unwrap(), None);
    assert_eq!(parse_feed(FEED, 200, &entry("bbbb", 500), PLATFORM, &build()).unwrap(), None);
}

#[test]
fn no_content_and_a_missing_or_private_manifest_are_no_update() {
    for status in [204, 401, 403, 404] {
        assert_eq!(parse_feed(FEED, status, b"Not Found", PLATFORM, &build()).unwrap(), None, "{status}");
    }
    assert!(parse_feed(FEED, 500, b"", PLATFORM, &build()).is_err());
    assert!(parse_feed(FEED, 200, b"<html>", PLATFORM, &build()).is_err());
}

#[test]
fn a_manifest_without_a_version_commit_release_date_or_platforms_is_no_update() {
    for key in ["version", "commit", "released", "platforms"] {
        let mut feed: Value = serde_json::from_slice(&entry("bbbb", 2_000)).unwrap();
        feed.as_object_mut().unwrap().remove(key);
        assert_eq!(parse_feed(FEED, 200, feed.to_string().as_bytes(), PLATFORM, &build()).unwrap(), None, "{key}");
    }
    // A manifest without an artifact for the running platform is no update either.
    let other = json!({ "version": "1.148.0", "commit": "bbbb", "released": released(2_000), "platforms": { "darwin-x64": { "url": "x.zip", "sha256": "ab".repeat(32) } } });
    assert_eq!(parse_feed(FEED, 200, other.to_string().as_bytes(), PLATFORM, &build()).unwrap(), None);
}

#[test]
fn a_manifest_without_a_sha256_or_with_a_plain_http_zip_is_refused() {
    let mut feed: Value = serde_json::from_slice(&entry("bbbb", 2_000)).unwrap();
    feed["platforms"][PLATFORM]["sha256"] = json!("abc");
    assert!(parse_feed(FEED, 200, feed.to_string().as_bytes(), PLATFORM, &build()).is_err());
    feed["platforms"][PLATFORM]["sha256"] = json!("ab".repeat(32));
    feed["platforms"][PLATFORM]["url"] = json!("http://example.com/cfly-factory.zip");
    assert!(parse_feed(FEED, 200, feed.to_string().as_bytes(), PLATFORM, &build()).is_err());
    feed["platforms"][PLATFORM]["url"] = json!("file:///tmp/cfly-factory.zip");
    assert!(parse_feed(FEED, 200, feed.to_string().as_bytes(), PLATFORM, &build()).is_err());
    let local = parse_feed("http://127.0.0.1:8080/stable/update-manifest.json", 200, &entry("bbbb", 2_000), PLATFORM, &build()).unwrap().unwrap();
    assert_eq!(local.url, "http://127.0.0.1:8080/stable/cfly-factory-darwin-arm64.zip");
}

/// Answers each request with the next reply, on 127.0.0.1: the releases URL and the requested paths.
fn serve(replies: &'static [&'static str]) -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (paths, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for reply in replies {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 1024];
            let read = stream.read(&mut request).unwrap();
            let _ = paths.send(String::from_utf8_lossy(&request[..read]).split(' ').nth(1).unwrap_or_default().to_owned());
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });
    (url, received)
}

fn service_with(config: Result<Config, DisablementReason>, cx: &mut gpui::TestAppContext) -> (Entity<UpdateService>, std::rc::Rc<std::cell::RefCell<Vec<State>>>) {
    let service = cx.new(|_| UpdateService { state: State::Uninitialized, config, mode: None, channel: "latest".into(), schedule: 0, metered: false, deferred: false });
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = events.clone();
    cx.update(|cx| cx.subscribe(&service, move |_, state: &State, _| seen.borrow_mut().push(state.clone())).detach());
    (service, events)
}

fn config(update_url: String, bundle: &std::path::Path) -> Config {
    let platform = exthost::stores::CURRENT_TARGET_PLATFORM.to_owned();
    Config { update_url, build: build(), bundle: bundle.to_path_buf(), staging: bundle.with_file_name("staging"), platform, in_place: cfg!(target_os = "macos") }
}

fn writable_bundle(name: &str) -> PathBuf {
    let bundle = std::env::temp_dir().join(format!("rscode-service-{name}-{}/RSCode.app", std::process::id()));
    std::fs::create_dir_all(&bundle).unwrap();
    bundle
}

#[gpui::test]
fn a_build_without_a_feed_or_bundle_stays_disabled(cx: &mut gpui::TestAppContext) {
    let (service, events) = service_with(Err(DisablementReason::MissingConfiguration), cx);
    service.update(cx, |service, cx| {
        service.reconfigure("default", "latest", cx);
        service.check_for_updates(true, cx);
    });
    assert_eq!(*events.borrow(), [State::Disabled(DisablementReason::MissingConfiguration)]);
}

#[gpui::test]
fn update_mode_none_disables_and_manual_enables_again(cx: &mut gpui::TestAppContext) {
    let bundle = writable_bundle("mode");
    let (service, events) = service_with(Ok(config("http://127.0.0.1:9/feed.json".into(), &bundle)), cx);
    service.update(cx, |service, cx| {
        service.reconfigure("none", "latest", cx);
        service.check_for_updates(true, cx);
        service.reconfigure("none", "latest", cx);
        service.reconfigure("manual", "latest", cx);
    });
    let idle = State::Idle { error: None, not_available: false };
    assert_eq!(*events.borrow(), [State::Disabled(DisablementReason::ManuallyDisabled), idle.clone()]);
    assert_eq!(service.read_with(cx, |service, _| service.state().clone()), idle);
}

#[gpui::test]
fn an_explicit_check_without_an_update_says_so_once(cx: &mut gpui::TestAppContext) {
    let bundle = writable_bundle("none");
    let (url, _) = serve(&["HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found"]);
    let (service, events) = service_with(Ok(config(url, &bundle)), cx);
    service.update(cx, |service, cx| {
        service.reconfigure("manual", "latest", cx);
        service.check_for_updates(true, cx);
        // Only from Idle: a second check while one runs does nothing.
        service.check_for_updates(true, cx);
    });
    cx.run_until_parked();
    let events = events.borrow();
    assert_eq!(events[1..], [State::CheckingForUpdates { explicit: true }, State::Idle { error: None, not_available: true }]);
    assert_eq!(service.read_with(cx, |service, _| service.state().clone()), State::Idle { error: None, not_available: false });
}

#[gpui::test]
#[cfg(target_os = "macos")]
fn a_read_only_bundle_fails_the_check_with_squirrels_message_when_explicit(cx: &mut gpui::TestAppContext) {
    let bundle = PathBuf::from("/System/Applications/Calculator.app");
    let (service, events) = service_with(Ok(Config { bundle, staging: std::env::temp_dir().join("rscode-service-unused"), ..config("http://127.0.0.1:9".into(), std::path::Path::new("/unused")) }), cx);
    service.update(cx, |service, cx| {
        service.reconfigure("manual", "latest", cx);
        service.check_for_updates(false, cx);
    });
    cx.run_until_parked();
    service.update(cx, |service, cx| service.check_for_updates(true, cx));
    cx.run_until_parked();
    let events = events.borrow();
    assert_eq!(events[2], State::Idle { error: None, not_available: false });
    let State::Idle { error: Some(error), .. } = &events[4] else { panic!("{:?}", events[4]) };
    assert!(error.starts_with("Cannot update while running on a read-only volume."));
}

#[gpui::test]
fn the_release_channel_picks_the_feed_from_the_next_check(cx: &mut gpui::TestAppContext) {
    let bundle = writable_bundle("channel");
    const NONE: &str = "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
    let (url, paths) = serve(&[NONE, NONE]);
    let (service, _) = service_with(Ok(config(url, &bundle)), cx);
    service.update(cx, |service, cx| {
        service.reconfigure("manual", "pre-release", cx);
        service.check_for_updates(true, cx);
    });
    cx.run_until_parked();
    service.update(cx, |service, cx| {
        service.reconfigure("manual", "latest", cx);
        service.check_for_updates(true, cx);
    });
    cx.run_until_parked();
    assert_eq!(paths.try_iter().collect::<Vec<_>>(), ["/dev/update-manifest.json", "/stable/update-manifest.json"]);
}

#[gpui::test]
fn a_metered_connection_defers_the_automatic_check_until_it_is_not_metered(cx: &mut gpui::TestAppContext) {
    let bundle = writable_bundle("metered-check");
    let (url, paths) = serve(&["HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"]);
    let (service, events) = service_with(Ok(config(url, &bundle)), cx);
    service.update(cx, |service, cx| {
        service.reconfigure("default", "latest", cx);
        service.set_metered(true, cx);
        service.check_for_updates(false, cx);
    });
    cx.run_until_parked();
    assert_eq!(service.read_with(cx, |service, _| (service.state().type_name(), service.deferred)), ("idle", true));
    assert_eq!(paths.try_iter().count(), 0);
    service.update(cx, |service, cx| service.set_metered(false, cx));
    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    assert_eq!(paths.try_iter().collect::<Vec<_>>(), ["/stable/update-manifest.json"]);
    assert!(events.borrow().contains(&State::CheckingForUpdates { explicit: false }));
}

#[gpui::test]
#[cfg(target_os = "macos")]
fn an_update_found_on_a_metered_connection_waits_for_download(cx: &mut gpui::TestAppContext) {
    let bundle = writable_bundle("metered-download");
    let body = String::from_utf8(release("bbbb", "1.149.0", 2_000)).unwrap();
    let reply: &'static str = Box::leak(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).into_boxed_str());
    let (url, _) = serve(Box::leak(Box::new([reply])));
    let (service, events) = service_with(Ok(config(url, &bundle)), cx);
    service.update(cx, |service, cx| {
        service.reconfigure("manual", "latest", cx);
        service.check_for_updates(false, cx);
        // The connection turns metered while the feed is fetched.
        service.set_metered(true, cx);
    });
    cx.run_until_parked();
    let available = service.read_with(cx, |service, _| (service.state().type_name(), service.deferred));
    assert_eq!(available, ("available for download", true));
    service.update(cx, |service, cx| {
        service.download_update(false, cx);
        assert_eq!(service.state().type_name(), "available for download", "an automatic download waits");
        service.download_update(true, cx);
        assert_eq!(service.state().type_name(), "downloading", "Download Update (1) downloads on a metered connection");
    });
    let State::AvailableForDownload { update } = &events.borrow()[2] else { panic!("{:?}", events.borrow()) };
    assert_eq!(update.product_version, "1.149.0");
}

#[gpui::test]
#[cfg(target_os = "macos")]
fn a_deferred_download_starts_once_the_connection_is_not_metered(cx: &mut gpui::TestAppContext) {
    let bundle = writable_bundle("metered-resume");
    let (service, _) = service_with(Ok(config("http://127.0.0.1:9/feed.json".into(), &bundle)), cx);
    let update = Update { version: "bbbb".into(), product_version: "1.149.0".into(), timestamp: 2_000, url: "http://127.0.0.1:9/a.zip".into(), sha256hash: "ab".repeat(32) };
    service.update(cx, |service, cx| {
        service.reconfigure("manual", "latest", cx);
        service.set_metered(true, cx);
        service.state = State::AvailableForDownload { update };
        service.deferred = true;
        service.set_metered(false, cx);
        assert_eq!(service.state().type_name(), "available for download", "update.mode manual resumes nothing");
        service.mode = Some("default".into());
        service.set_metered(true, cx);
        service.set_metered(false, cx);
        assert_eq!(service.state().type_name(), "downloading");
    });
}

#[gpui::test]
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn an_update_found_on_linux_waits_and_download_opens_the_download_page(cx: &mut gpui::TestAppContext) {
    let bundle = writable_bundle("linux-download");
    let body = String::from_utf8(release("bbbb", "1.149.0", 2_000)).unwrap();
    let reply: &'static str = Box::leak(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).into_boxed_str());
    let (url, _) = serve(Box::leak(Box::new([reply])));
    let (service, _) = service_with(Ok(config(url, &bundle)), cx);
    service.update(cx, |service, cx| {
        service.reconfigure("manual", "latest", cx);
        service.check_for_updates(true, cx);
    });
    cx.run_until_parked();
    assert_eq!(service.read_with(cx, |service, _| service.state().type_name()), "available for download");
    service.update(cx, |service, cx| service.download_update(true, cx));
    // port/product.json `downloadUrl`: the feed's archive would not upgrade a .deb, .rpm or AppImage install.
    assert_eq!(cx.opened_url().as_deref(), Some("https://factory.cfly.ai/docs/getting-started/installing"));
    assert_eq!(service.read_with(cx, |service, _| service.state().type_name()), "idle");
}

/// updateService.win32.ts on a user setup install: the `-user` feed, the setup downloaded into the cache folder and
/// checked against the feed's hash, then Ready.
#[gpui::test]
#[cfg(windows)]
fn a_user_setup_install_downloads_the_setup_of_its_feed(cx: &mut gpui::TestAppContext) {
    use sha2::Digest;
    let bundle = writable_bundle("user-setup");
    let setup = "MZ the next setup";
    let hash: String = sha2::Sha256::digest(setup).iter().map(|byte| format!("{byte:02x}")).collect();
    let platform = format!("{}-user", exthost::stores::CURRENT_TARGET_PLATFORM);
    let feed = json!({ "version": "1.149.0", "commit": "bbbb", "quality": "stable", "released": released(2_000), "platforms": { platform: { "name": "CFly-FactoryUserSetup.exe", "url": "CFly-FactoryUserSetup.exe", "sha256": hash } } }).to_string();
    let reply = |body: &str| -> &'static str { Box::leak(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).into_boxed_str()) };
    let (url, paths) = serve(Box::leak(Box::new([reply(&feed), reply(setup)])));
    let (service, _) = service_with(Ok(Config { platform: platform.clone(), in_place: true, ..config(url, &bundle) }), cx);
    service.update(cx, |service, cx| {
        service.reconfigure("manual", "latest", cx);
        service.check_for_updates(true, cx);
    });
    // curl runs in real time; the progress timer on the test clock.
    for _ in 0..200 {
        cx.executor().advance_clock(PROGRESS_INTERVAL);
        cx.run_until_parked();
        if service.read_with(cx, |service, _| matches!(service.state(), State::Ready { .. })) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let State::Ready { app, .. } = service.read_with(cx, |service, _| service.state().clone()) else { panic!("not ready") };
    assert_eq!(app, bundle.with_file_name("staging").join(format!("{}Setup-bbbb.exe", crate::product::name_short())));
    assert_eq!(std::fs::read_to_string(&app).unwrap(), setup);
    assert_eq!(paths.try_iter().collect::<Vec<_>>(), ["/stable/update-manifest.json".to_owned(), "/stable/CFly-FactoryUserSetup.exe".to_owned()]);
}

#[gpui::test]
fn restart_starts_only_from_ready_and_a_veto_puts_ready_back(cx: &mut gpui::TestAppContext) {
    let bundle = writable_bundle("restart");
    let (service, _) = service_with(Ok(config("http://127.0.0.1:9/feed.json".into(), &bundle)), cx);
    let update = Update { version: "bbbb".into(), product_version: "1.148.0".into(), timestamp: 2_000, url: "https://example.com/a.zip".into(), sha256hash: "ab".repeat(32) };
    let ready = State::Ready { update: update.clone(), app: bundle.clone() };
    service.update(cx, |service, cx| {
        assert!(!service.begin_restart(cx));
        service.state = ready.clone();
        assert!(service.begin_restart(cx));
        assert_eq!(service.state().type_name(), "restarting");
        service.cancel_restart(cx);
        assert_eq!(*service.state(), ready);
    });
}

#[test]
fn the_content_length_is_the_last_responses() {
    assert_eq!(content_length("HTTP/1.1 302 Found\r\ncontent-length: 0\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 1234\r\n\r\n"), Some(1234));
    let redirect = "HTTP/1.1 302 Found\r\nContent-Length: 32\r\n\r\n";
    for final_response in ["", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", "HTTP/1.1 200 OK\r\nContent-Length: 1"] {
        assert_eq!(content_length(&format!("{redirect}{final_response}")), None);
    }
    assert_eq!(content_length(""), None);
}

#[test]
fn fetch_feed_reads_the_status_and_body_of_a_local_feed() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/update-manifest.json", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for reply in ["HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found", "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n{\n}\n"] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 1024];
            let _ = stream.read(&mut request).unwrap();
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });
    assert_eq!(fetch_feed(&url).unwrap(), (404, b"Not Found".to_vec()));
    assert_eq!(fetch_feed(&url).unwrap(), (200, b"{\n}\n".to_vec()));
    server.join().unwrap();
}

#[test]
fn a_refused_feed_is_explained_in_the_display_language() {
    let _pack = crate::nls::test_pack::set(crate::nls::test_pack::gaps("de"));
    let refused = |status, value: Value| {
        parse_feed(FEED, status, value.to_string().as_bytes(), PLATFORM, &build()).unwrap_err().to_string()
    };
    let valid = || serde_json::from_slice::<Value>(&entry("bbbb", 2_000)).unwrap();
    assert_eq!(refused(500, valid()), "Der Server hat 500 zurückgegeben");
    assert_eq!(parse_feed(FEED, 200, b"<html>", PLATFORM, &build()).unwrap_err().to_string(), "Der Updatefeed ist kein JSON");
    let mut feed = valid();
    feed["platforms"][PLATFORM]["sha256"] = json!("ab");
    assert_eq!(refused(200, feed), "Der Updatefeed enthält keinen SHA-256-Hash");
    let mut feed = valid();
    feed["platforms"][PLATFORM]["url"] = json!("http://example.com/a.zip");
    assert_eq!(refused(200, feed), "Die Update-URL muss https verwenden: http://example.com/a.zip");
    let mut feed = valid();
    feed["version"] = json!("next");
    assert_eq!(refused(200, feed), "Die Version next des Updates ist keine semantische Version");
    let mut feed = valid();
    feed["version"] = json!("1.148.0.x");
    assert_eq!(refused(200, feed), "Die Releasenummer x des Updates ist keine nicht negative ganze Zahl");
}

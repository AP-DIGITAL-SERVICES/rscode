//! Parent-death supervision (design §10.1, FR-021, task 27): the host dies with the app, even when the
//! app is SIGKILLed and can neither send Terminate nor close the socket gracefully. Upstream's
//! `extensionHostProcess.ts` does this with a 1-second `process.kill(parentPid, 0)` poll armed when the
//! init data carries `parentPid` (plus the optional `@vscode/native-watchdog` native module, which the
//! Bun host skips — `port/patches/src-extensionHostProcess.patch`). This module replaces the poll on
//! macOS with a kernel-delivered watch and keeps the upstream poll as the logged fallback:
//!
//! - **macOS**: a dedicated thread registers `EVFILT_PROC`/`NOTE_EXIT` on the parent pid with a `kqueue`;
//!   the kernel delivers the event on any parent exit, SIGKILL included, with no polling — the
//!   documented worst-case orphan lifetime is kernel delivery latency (sub-second, closing P5's gap).
//!   When registration fails — or the wait breaks afterwards — the watch degrades to the upstream poll,
//!   logged (`Session` mirrors the fallback into the Window log).
//! - **other Unix**: the upstream poll as-is. Linux's real guarantee is the parent's
//!   `setpriv --pdeathsig KILL` spawn (`exthost/src/lib.rs::background_command`), delivered by the
//!   kernel to the direct child; the poll is the same backstop upstream runs on every platform.
//! - **Windows**: no watch here — the parent's job object (`exthost/src/job.rs::spawn`) kills the host
//!   when the app dies, and there is no `kill(2)` poll to mirror.
//!
//! The watch fires once: [`watch_parent`]'s callback reports the death with the reason in upstream's
//! wording, and `Session` injects it into its socket loop as `Inbound::ParentDied` so deactivation runs
//! on the session thread exactly like a Terminate (task 6's fast path). `parentPid` 0 arms nothing,
//! mirroring upstream's `if (initData.parentPid)` guard.
//!
//! `ParentWatch`'s `Drop` stops the thread promptly — an `EVFILT_USER` trigger wakes the kqueue wait,
//! the poll checks its flag every 50 ms — so the sessions tests create never leak a blocked thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// Upstream's poll cadence: `setInterval(function () { ... }, 1000)` in `extensionHostProcess.ts`.
#[cfg(unix)]
const POLL_INTERVAL: Duration = Duration::from_millis(1000);
/// The poll's `Drop` latency: it wakes this often to notice its stop flag.
#[cfg(unix)]
const STOP_CHECK: Duration = Duration::from_millis(50);
/// Upstream's antivirus allowance: only 3 *consecutive* EPERM probes count as a dead parent
/// (`epermErrors >= 3` in `extensionHostProcess.ts`).
const EPERM_LIMIT: u32 = 3;

/// Diagnostic override for the mechanism: `RSCODE_EXTHOST_PARENT_WATCH=poll` skips the kqueue
/// registration, exercising the fallback tier (the task-27 acceptance test has a variant for it).
pub const WATCH_ENV: &str = "RSCODE_EXTHOST_PARENT_WATCH";

/// How an armed watch detects the parent's death; tests assert the tier that ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mechanism {
    /// macOS's kernel-delivered `EVFILT_PROC`/`NOTE_EXIT`.
    Kqueue,
    /// Upstream's 1-second `kill(pid, 0)` poll (the fallback tier, and the normal tier off macOS).
    Poll,
}

/// One armed parent-death watch (see the module docs); `None` from [`watch_parent`] means no watch —
/// pid 0, or a platform whose guarantee is the parent's (the Windows job object).
pub struct ParentWatch {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// Which tier is armed, for the tests that assert the kqueue ran where it should.
    mechanism: Mechanism,
    /// Why the kqueue tier was skipped for the poll; `Some` only when the poll is a fallback, never
    /// when it is the platform's normal tier — that is the line the session logs.
    fallback_reason: Option<String>,
    /// The kqueue fd, open until `Drop`: the wait thread borrows it, and closing happens after the join.
    #[cfg(target_os = "macos")]
    kqueue_fd: Option<std::os::unix::io::RawFd>,
}

impl ParentWatch {
    /// The fallback cause, when the armed poll is standing in for a failed kqueue tier.
    pub fn fallback_reason(&self) -> Option<&str> {
        self.fallback_reason.as_deref()
    }

    /// Which tier armed — the session logs the poll fallback, and the tests assert the kqueue ran on
    /// macOS and the poll stood in when forced. Private: a diagnostic, not part of the session contract.
    #[allow(dead_code, reason = "read by the module's tests and the W7 diagnostics; not yet surfaced")]
    fn mechanism(&self) -> Mechanism {
        self.mechanism
    }
}

impl Drop for ParentWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        #[cfg(target_os = "macos")]
        if let Some(fd) = self.kqueue_fd {
            macos::trigger_stop(fd);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        #[cfg(target_os = "macos")]
        if let Some(fd) = self.kqueue_fd.take() {
            macos::close(fd);
        }
    }
}

/// What a watch thread does when its watch fires.
type OnDeath = Box<dyn FnOnce(String) + Send + 'static>;

/// Arms the watch for the init data's `parentPid`; `on_death` runs once, on the watch thread. Returns
/// `None` for pid 0 (upstream's guard) and on non-Unix platforms (see the module docs).
pub fn watch_parent(pid: u32, on_death: impl FnOnce(String) + Send + 'static) -> Option<ParentWatch> {
    // The env read happens once here; the testable decision lives in `watch_parent_tier` so the
    // forced-poll test never mutates a process-wide variable (parallel tests would race on it).
    #[cfg(target_os = "macos")]
    let forced_poll = std::env::var_os(WATCH_ENV).as_deref() == Some(std::ffi::OsStr::new("poll"));
    #[cfg(not(target_os = "macos"))]
    let forced_poll = false;
    watch_parent_tier(pid, forced_poll, on_death)
}

/// The tier decision, separated from the environment so tests drive it directly. `forced_poll` on
/// macOS skips the kqueue registration, exercising the fallback tier.
fn watch_parent_tier(pid: u32, #[allow(unused_variables, reason = "read only under cfg(target_os = \"macos\")")] forced_poll: bool, on_death: impl FnOnce(String) + Send + 'static) -> Option<ParentWatch> {
    if pid == 0 {
        return None;
    }
    let on_death: OnDeath = Box::new(on_death);
    #[cfg(target_os = "macos")]
    {
        if forced_poll {
            return spawn_poll(pid, on_death, Some(format!("forced by {WATCH_ENV}=poll")));
        }
        match macos::register(pid) {
            Ok(fd) => {
                let stop = Arc::new(AtomicBool::new(false));
                let thread_stop = stop.clone();
                // The watch thread and the thread-spawn-failure fallback both need the callback; park it
                // behind a cell so whichever path runs takes it (the watch thread takes it for both the
                // kqueue fire and the Broken→poll handoff).
                let cell = std::sync::Arc::new(std::sync::Mutex::new(Some(on_death)));
                let thread_cell = cell.clone();
                let thread = std::thread::Builder::new()
                    .name("exthost-rt-parent-watch".into())
                    .spawn(move || match macos::wait(fd, &thread_stop) {
                        macos::Wait::ParentGone => {
                            if let Some(on_death) = thread_cell.lock().unwrap().take() {
                                on_death(format!(
                                    "parent process {pid} does not exist anymore (kqueue NOTE_EXIT)"
                                ));
                            }
                        }
                        macos::Wait::Stopped => {}
                        macos::Wait::Broken(error) => {
                            // A broken watch must not become the orphan gap it exists to close.
                            eprintln!(
                                "rscode-exthost: parent watch lost its kernel queue ({error}); falling back to the 1s kill(0) poll"
                            );
                            if let Some(on_death) = thread_cell.lock().unwrap().take() {
                                poll::run(pid, &thread_stop, on_death);
                            }
                        }
                    });
                match thread {
                    Ok(thread) => {
                        Some(ParentWatch {
                            stop,
                            thread: Some(thread),
                            mechanism: Mechanism::Kqueue,
                            fallback_reason: None,
                            kqueue_fd: Some(fd),
                        })
                    }
                    Err(error) => {
                        macos::close(fd);
                        let on_death = cell.lock().unwrap().take().expect("callback present");
                        spawn_poll(pid, on_death, Some(format!("watch thread failed to spawn: {error}")))
                    }
                }
            }
            Err(error) => spawn_poll(pid, on_death, Some(format!("kqueue registration failed: {error}"))),
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        spawn_poll(pid, on_death, None)
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, on_death);
        None
    }
}

/// The poll tier, with the same thread shape as the kqueue watch so `Drop` is uniform.
#[cfg(unix)]
fn spawn_poll(pid: u32, on_death: OnDeath, fallback_reason: Option<String>) -> Option<ParentWatch> {
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = stop.clone();
    match std::thread::Builder::new()
        .name("exthost-rt-parent-poll".into())
        .spawn(move || poll::run(pid, &thread_stop, on_death))
    {
        Ok(thread) => Some(ParentWatch {
            stop,
            thread: Some(thread),
            mechanism: Mechanism::Poll,
            fallback_reason,
            #[cfg(target_os = "macos")]
            kqueue_fd: None,
        }),
        Err(error) => {
            eprintln!("rscode-exthost: parent-death watch failed to spawn ({error}); the host is unsupervised");
            None
        }
    }
}

/// One probe's outcome, upstream's `process.kill(pid, 0)` result mapping: success and EPERM mean the
/// parent exists (EPERM is another user's process — upstream's antivirus case), anything else is gone.
enum Probe {
    Alive,
    Foreign,
    Gone(std::io::Error),
}

/// One poll tick against the upstream rule; `Some(reason)` ends the watch. Pure, so the EPERM rule is
/// testable without root.
fn poll_step(probe: Probe, pid: u32, eperm_errors: &mut u32) -> Option<String> {
    match probe {
        Probe::Alive => {
            *eperm_errors = 0;
            None
        }
        Probe::Foreign => {
            *eperm_errors += 1;
            if *eperm_errors >= EPERM_LIMIT {
                Some(format!(
                    "parent process {pid} does not exist anymore ({EPERM_LIMIT} x EPERM)"
                ))
            } else {
                None
            }
        }
        Probe::Gone(error) => Some(format!(
            "parent process {pid} does not exist anymore: {error} (errno: {:?})",
            error.raw_os_error()
        )),
    }
}

#[cfg(unix)]
mod poll {
    use super::{OnDeath, POLL_INTERVAL, STOP_CHECK, Probe, poll_step};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// The watch loop: the first probe fires after one interval, as upstream's `setInterval` does.
    pub fn run(pid: u32, stop: &AtomicBool, on_death: OnDeath) {
        let mut eperm_errors = 0;
        loop {
            if sleep_stoppable(POLL_INTERVAL, stop) {
                return;
            }
            if let Some(reason) = poll_step(probe(pid), pid, &mut eperm_errors) {
                on_death(reason);
                return;
            }
        }
    }

    /// `kill(pid, 0)`: pure error checking, no signal delivered.
    fn probe(pid: u32) -> Probe {
        // SAFETY: kill(2) takes the pid and signal by value, and signal 0 delivers nothing — the call
        // performs error checking only. No pointers, no buffers, no caller memory is accessed.
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return Probe::Alive;
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EPERM) => Probe::Foreign,
            _ => Probe::Gone(error),
        }
    }

    /// Sleeps `total` in `STOP_CHECK` slices; `true` when the stop flag ended the sleep early.
    fn sleep_stoppable(total: Duration, stop: &AtomicBool) -> bool {
        let deadline = Instant::now() + total;
        loop {
            if stop.load(Ordering::Relaxed) {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            std::thread::sleep(remaining.min(STOP_CHECK));
        }
    }
}

/// The macOS kernel watch: one kqueue carries the one-shot `NOTE_EXIT` on the parent pid and the
/// user-event the watch's `Drop` triggers to wake the wait thread.
#[cfg(target_os = "macos")]
mod macos {
    use std::io;
    use std::os::unix::io::RawFd;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// The stop user-event's ident; real pids never reach it.
    const STOP_IDENT: usize = usize::MAX;

    fn event(ident: usize, filter: i16, flags: u16, fflags: u32) -> libc::kevent {
        libc::kevent {
            ident,
            filter,
            flags,
            fflags,
            data: 0,
            udata: std::ptr::null_mut(),
        }
    }

    /// A kqueue armed with `EVFILT_PROC`/`NOTE_EXIT` on `pid` (one-shot — the first exit is the only
    /// event the watch needs) plus the stop user-event. Fails, and the caller falls back to the logged
    /// poll, when the kernel refuses the registration (an already-dead pid is ESRCH here).
    pub fn register(pid: u32) -> io::Result<RawFd> {
        // SAFETY: kqueue(2) creates a kernel queue and returns its fd; no pointers, no caller memory.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let changes = [
            event(pid as usize, libc::EVFILT_PROC, libc::EV_ADD | libc::EV_ONESHOT, libc::NOTE_EXIT),
            event(STOP_IDENT, libc::EVFILT_USER, libc::EV_ADD, 0),
        ];
        // SAFETY: fd is a live kqueue; `changes` points at two initialized kevents, and the null
        // eventlist with 0 events performs registration only.
        let rc = unsafe { libc::kevent(fd, changes.as_ptr(), 2, std::ptr::null_mut(), 0, std::ptr::null()) };
        if rc < 0 {
            let error = io::Error::last_os_error();
            // SAFETY: fd is still owned here and open; nothing else can have closed it.
            unsafe { libc::close(fd) };
            return Err(error);
        }
        Ok(fd)
    }

    pub enum Wait {
        /// NOTE_EXIT arrived: the parent is gone by any means, SIGKILL included.
        ParentGone,
        /// `trigger_stop` fired the user-event (the watch's `Drop`).
        Stopped,
        /// kevent(2) failed after a successful registration; the caller degrades to the poll.
        Broken(io::Error),
    }

    /// Blocks until NOTE_EXIT or the stop event. The fd stays open across the wait: the owning
    /// `ParentWatch` closes it in `Drop`, after joining this thread.
    pub fn wait(fd: RawFd, stop: &AtomicBool) -> Wait {
        loop {
            let mut out = event(0, 0, 0, 0);
            // SAFETY: fd is a live kqueue (see above); `out` is valid for one kevent.
            let rc = unsafe { libc::kevent(fd, std::ptr::null(), 0, &mut out, 1, std::ptr::null()) };
            if rc < 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                if stop.load(Ordering::Relaxed) {
                    return Wait::Stopped;
                }
                return Wait::Broken(error);
            }
            // The queue carries exactly two registrations, so any delivered event is one of them.
            if out.filter == libc::EVFILT_USER {
                return Wait::Stopped;
            }
            return Wait::ParentGone;
        }
    }

    /// Wakes a thread blocked in `wait` (the watch's `Drop`).
    pub fn trigger_stop(fd: RawFd) {
        let trigger = event(STOP_IDENT, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER);
        // SAFETY: fd is open (the caller closes it only after joining the wait thread) and `trigger`
        // points at one initialized kevent; the null eventlist performs the trigger only.
        unsafe { libc::kevent(fd, &trigger, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
    }

    pub fn close(fd: RawFd) {
        // SAFETY: fd is open and owned; the wait thread was joined before this call, so no other
        // thread can still be inside kevent(2) on it.
        unsafe { libc::close(fd) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Instant;

    #[test]
    fn poll_step_alive_resets_eperm() {
        let mut errors = 2;
        assert_eq!(poll_step(Probe::Alive, 42, &mut errors), None);
        assert_eq!(errors, 0);
    }

    #[test]
    fn poll_step_gone_ends_immediately() {
        let mut errors = 0;
        let reason = poll_step(Probe::Gone(std::io::Error::from_raw_os_error(3)), 42, &mut errors)
            .expect("a gone parent ends the watch");
        assert!(reason.contains("parent process 42 does not exist anymore"), "{reason}");
    }

    #[test]
    fn poll_step_needs_three_consecutive_eperm() {
        let mut errors = 0;
        assert_eq!(poll_step(Probe::Foreign, 42, &mut errors), None);
        assert_eq!(poll_step(Probe::Foreign, 42, &mut errors), None);
        let reason =
            poll_step(Probe::Foreign, 42, &mut errors).expect("the third consecutive EPERM ends the watch");
        assert!(reason.contains("(3 x EPERM)"), "{reason}");
    }

    #[test]
    fn poll_step_eperm_streak_broken_by_alive() {
        let mut errors = 0;
        assert_eq!(poll_step(Probe::Foreign, 42, &mut errors), None);
        assert_eq!(poll_step(Probe::Foreign, 42, &mut errors), None);
        assert_eq!(poll_step(Probe::Alive, 42, &mut errors), None);
        assert_eq!(poll_step(Probe::Foreign, 42, &mut errors), None);
        assert_eq!(poll_step(Probe::Foreign, 42, &mut errors), None);
    }

    #[test]
    fn pid_zero_arms_nothing() {
        assert!(watch_parent(0, |_| {}).is_none());
    }

    /// A watch on a live pid drops promptly (kqueue trigger / poll stop flag) and never fires.
    #[cfg(unix)]
    #[test]
    fn drop_stops_the_watch() {
        let (sender, receiver) = channel::<String>();
        let watch = watch_parent(std::process::id(), move |reason| sender.send(reason).unwrap())
            .expect("a live pid arms a watch");
        let started = Instant::now();
        drop(watch);
        assert!(started.elapsed() < Duration::from_secs(2), "Drop joins promptly");
        assert!(receiver.recv_timeout(Duration::from_millis(200)).is_err());
    }

    /// The real kernel path: a SIGKILLed child fires NOTE_EXIT (kqueue) or the poll's ESRCH — either
    /// way the callback runs well inside the 5 s bound the acceptance test names. On macOS the kqueue
    /// tier is what armed, with no fallback.
    #[cfg(unix)]
    #[test]
    fn parent_death_fires_the_callback() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("sleep spawns");
        let pid = child.id();
        let (sender, receiver) = channel();
        let watch = watch_parent(pid, move |reason| sender.send(reason).unwrap())
            .expect("a live pid arms a watch");
        #[cfg(target_os = "macos")]
        {
            assert_eq!(watch.mechanism(), Mechanism::Kqueue);
            assert_eq!(watch.fallback_reason(), None);
        }
        child.kill().unwrap();
        child.wait().unwrap();
        let reason = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("the watch reports the death within the bound");
        assert!(
            reason.contains(&format!("parent process {pid} does not exist anymore")),
            "{reason}"
        );
    }

    /// The forced-poll diagnostic arms the poll tier with its reason, and still reports the death.
    /// It drives the tier decision directly (no env mutation — parallel tests would race on it).
    #[cfg(target_os = "macos")]
    #[test]
    fn forced_poll_fallback_arms_the_poll() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("sleep spawns");
        let pid = child.id();
        let (sender, receiver) = channel();
        let watch = watch_parent_tier(pid, true, move |reason| sender.send(reason).unwrap())
            .expect("a live pid arms a watch");
        assert_eq!(watch.mechanism(), Mechanism::Poll);
        assert_eq!(
            watch.fallback_reason().as_deref(),
            Some(format!("forced by {WATCH_ENV}=poll").as_str())
        );
        child.kill().unwrap();
        child.wait().unwrap();
        let reason = receiver
            .recv_timeout(Duration::from_secs(3))
            .expect("the poll reports the death on its first tick");
        assert!(
            reason.contains(&format!("parent process {pid} does not exist anymore")),
            "{reason}"
        );
    }

    /// The poll tier detects an already-dead pid on its first tick.
    #[cfg(unix)]
    #[test]
    fn poll_detects_a_dead_pid() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("sleep spawns");
        let pid = child.id();
        child.kill().unwrap();
        child.wait().unwrap();
        let (sender, receiver) = channel();
        let _watch = spawn_poll(pid, Box::new(move |reason| sender.send(reason).unwrap()), None)
            .expect("the poll arms");
        let reason = receiver
            .recv_timeout(Duration::from_secs(3))
            .expect("the first poll tick reports the death");
        assert!(
            reason.contains(&format!("parent process {pid} does not exist anymore")),
            "{reason}"
        );
    }

    /// Registration on a dead pid fails with ESRCH, which is what routes `watch_parent` to the
    /// logged poll fallback.
    #[cfg(target_os = "macos")]
    #[test]
    fn kqueue_registration_refuses_a_dead_pid() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("sleep spawns");
        child.kill().unwrap();
        child.wait().unwrap();
        let error =
            macos::register(child.id()).expect_err("a dead pid refuses NOTE_EXIT registration");
        assert_eq!(error.raw_os_error(), Some(libc::ESRCH), "{error}");
    }
}

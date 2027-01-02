# Memory safety

RSCode is Rust, so memory safety is the default. It stops being the default in two places: `unsafe` blocks in the port's own code, and code the port links but does not own (GPUI, the OS frameworks, Oniguruma, SQLite, libghostty-vt through libghostty-rs, tree-sitter's C runtime and wasmtime through the `tree-sitter` crate). This file sets the rules for the first place, lists every file that has `unsafe` code, and names the checks that fail on a violation. [ARCHITECTURE.md](../ARCHITECTURE.md) has the map of the code.

## The rules

1. `unsafe` code is allowed for one purpose: a call across a boundary that Rust cannot check. That is FFI to the OS (libc, AppKit and WebKit through `objc2`, Win32 and COM through `windows`, GTK), and the process calls that Rust marks unsafe (`pre_exec`, `set_var`).
2. `unsafe` code is not allowed for speed, for a borrow the compiler rejects, or to silence the compiler: no unchecked indexing, no `transmute` between Rust types, no `static mut`, no `unsafe impl Send` or `Sync` for a port type.
3. `unsafe` code sits in the platform glue of `app` and the extension-host crates (`exthost` and its `exthost_rt`, `exthost_qjs`, `exthost_napi`, `exthost_wasm` and `exthost_native` layers): the file named after the OS beside the portable module (ARCHITECTURE.md, "Platform glue per OS"), or one small function with `cfg` in the module that needs it. The crates `config`, `diff`, `files`, `ghostty_vt`, `pixeldiff`, `search`, `stdio`, `storage`, `textmate` and `treesitter` have none.
4. Each `unsafe` block and each `unsafe impl` has a `// SAFETY:` comment on the line before it. The comment states the fact that makes the block sound: why each pointer is valid, who owns and frees the object, which thread runs the call, how long a buffer lives. It does not repeat what the call does.
5. The function around the block is safe to call. Its signature and its body make the `SAFETY` fact true for every caller. If that is not possible, the function is an `unsafe fn` and each caller states the fact.

## Add an unsafe block

1. Look for a safe API first: `std`, a safe method of `objc2` or `windows`, a helper that is already in the port.
2. Put the code in the OS file of the feature. If the feature has no OS file, add one beside the portable module.
3. Keep the block small: one call, or one group of calls that share one fact.
4. Write the `// SAFETY:` comment. If the fact needs more than two lines, the block does too much.
5. Check each value that comes from outside the process before the call: a pid, a length, a string from a file or from a terminal.
6. If the file is new to `unsafe` code, add a row to the [inventory](#inventory).
7. Add a test that runs the path on its OS.
8. Run the checks of [The checks](#the-checks).

## What a reviewer checks

- The `SAFETY` comment is true, and the code near the block shows it. A fact that depends on a distant caller is a defect.
- Ownership: an object from a Create or Copy function has exactly one release. A leak on purpose (`Box::into_raw` for a callback that lives as long as the app) says so.
- Threads: an API that needs the main thread takes a `MainThreadMarker` or runs in a GPUI main thread callback.
- Lifetimes across the call: a buffer, a block or an `OVERLAPPED` that the OS uses after the call returns must outlive that use.
- Input: a value from outside the process cannot select a wider effect. `kill` with pid 0 or -1 signals many processes.
- The diff adds no file to the inventory without a reason in the review.

## Inventory

Every file of `native/crates` that has `unsafe` code, with what it calls and the facts its blocks rely on. The per-block fact is the `SAFETY` comment in the file. If this table and the code disagree on the set of files, `bun port/tools/ci/docs-check.ts` fails.

| File | Calls | Relies on |
|---|---|---|
| `app/src/accessibility_signals.rs` | MCI `mciSendStringW` | A NUL-terminated command alive for the call, no return buffer. |
| `app/src/app_icon.rs` | AppKit: the Dock icon | Main thread. |
| `app/src/cli.rs` | Win32 console, standard handles, code page and screen buffer | The process owns the inherited handles and the opened console handle. NUL-terminated strings and local structs live for each call. |
| `app/src/clipboard.rs` | AppKit pasteboard name constants | The constants are set before `main`. |
| `app/src/diagnostics.rs` | libc `getloadavg`, `getifaddrs`; `GlobalMemoryStatusEx`, `GetAdaptersAddresses` | Fixed-size buffers. The interface list is read before `freeifaddrs`, and a macOS link address only inside the `sa_len` bytes of its record. The adapter list lies in a buffer grown to the size `ERROR_BUFFER_OVERFLOW` reports and is read while it lives. |
| `app/src/diagnostics/tests.rs` | macOS link address records given to `link_mac` | Each record is a vector that states its own length in `sa_len` and lives through the call. |
| `app/src/dialog.rs` | The `NSView` behind a GPUI window handle | The view lives as long as the window. |
| `app/src/dialog/linux.rs` | GTK dialog destroy, an X display query | The dialog and the display are the port's own and are not used after. |
| `app/src/dialog/windows.rs` | `TaskDialogIndirect` | Strings and the button array outlive the modal call. |
| `app/src/file_dialog/macos.rs` | An Objective-C class for the format popup | The class declares NSObject as its superclass. |
| `app/src/file_dialog/windows.rs` | COM file dialogs | Each successful `CoInitializeEx` has one `CoUninitialize` on that thread after the dialog interfaces drop. Shell strings are freed once. |
| `app/src/keyboard_layout/macos.rs` | Text Input Sources, `UCKeyTranslate` | The input source is released once. Layout data lives while its source does. |
| `app/src/keyboard_layout/windows.rs` | `GetKeyboardLayout`, `GetKeyboardLayoutNameW`, `MapVirtualKeyW`, `ToUnicode`, `VkKeyScanW` | Buffers of the length each call writes; the key state array lives for the call. |
| `app/src/launch.rs` | `AllowSetForegroundWindow`, Unix `socket`, `fcntl`, `connect`, `poll` and test `listen` | A process id, no pointers. Each Unix descriptor has one live owner. The path fits the zeroed address including the terminator, and the poll array has one entry. |
| `app/src/nls.rs` | `GetUserPreferredUILanguages` | The buffer has the length the first call asked for. |
| `app/src/main.rs` | `std::env::set_var` and `remove_var` at startup | `remove_var` runs before any thread starts. At `set_var` only the launch listener and its client workers can be running, and none reads the environment. See [Known weak points](#known-weak-points). |
| `app/src/metered_connection.rs` | Network.framework path monitor; `INetworkCostManager` through COM | The monitor is never released. It copies the handler block. The cost manager and its event sink live on one shared STA thread initialized with `CoInitializeEx` and uninitialized on exit. |
| `app/src/policy/macos.rs` | CFPreferences, FSEvents | CF objects are released once. The callback box is leaked for the life of the app. |
| `app/src/policy/windows.rs` | `RegNotifyChangeKeyValue` on the policy keys | The keys and events are owned by the shared watcher thread and closed once on failure or exit. |
| `app/src/power/macos.rs` | IOKit power, notifications, `notify_register_dispatch` | Copy-rule objects go into owning wrappers. Blocks are copied by the centers. |
| `app/src/power/windows.rs` | Power requests, idle and battery queries, the input desktop, `SystemParametersInfoW`, a hidden window for power and session events | The request and desktop handles are closed once. Each query writes a struct with its size set or one BOOL. The window and its thread live as long as the app. |
| `app/src/ps.rs` | Toolhelp process snapshot, `OpenProcess`, `NtQueryInformationProcess`, memory and CPU times | Each handle is closed once. Entry structs have their size set. The command line is read only after checking its UTF-16 alignment and range within the returned buffer. |
| `app/src/recently_opened.rs` | AppKit: clear the recent documents | Main thread. A nil sender, which the action ignores. |
| `app/src/shell_env.rs` | `pre_exec` with `setsid` | Only async-signal-safe calls between fork and exec. |
| `app/src/portable.rs` | `std::env::set_var` / `remove_var` in `configure` | Called from main before `launch::listen` starts the launch thread: no other thread exists yet. |
| `app/src/system_wide_keybindings/macos.rs` | Carbon hot keys | The sender box is leaked for the life of the app. A hot key is unregistered once. |
| `app/src/system_wide_keybindings/windows.rs` | `RegisterHotKey` on a message-only window | The app makes one `HotKeys` for all its workbench windows, a message-only window on the main thread; dropping a `HotKeys` unregisters its hot keys and destroys its window once. A hot key is unregistered once. |
| `app/src/terminal/profiles.rs` | `getpwuid_r` | The buffer belongs to the caller, so the call is safe on any thread. |
| `app/src/terminal/pty.rs` | `openpty`, termios, `ioctl`, `poll`, `waitid`, `kill`, `proc_pidinfo`, `pre_exec` | The nonblocking master and cancellation pipe stay open in each worker while it polls. The waiter uses `WNOWAIT` and disables signals under the same lock as `kill` before reaping the child. Kernel structs are valid when zeroed. Only async-signal-safe calls between fork and exec. |
| `app/src/terminal/pty/conpty.rs` | ConPTY, pipes, `CreateProcessW` | Each handle is closed once. The attribute list outlives the process start. Disposal transfers the console to a guard even if a worker fails to start. |
| `app/src/touch_bar.rs` | `-[NSObject removeObserver:forKeyPath:]` and `removeObserver:forKeyPath:context:` replaced at run time, Objective-C exceptions caught | The replacements have the signatures of the originals, which are stored before the replacements are installed, and call them with the caller's arguments. Only an `NSRangeException` of a `_NSTouchBarFinderObservation` observer is caught; every other exception is thrown again. |
| `app/src/update.rs` | `NSProcessInfo` activity token | The token is the one `beginActivity` returned. |
| `app/src/update/install.rs` | libc `access`, `kill` with signal 0 | A NUL-terminated path. Signal 0 only tests for the process. |
| `app/src/webview/linux.rs` | WebKitGTK and GTK through `ffi`, synthesized GDK events, Xlib on GDK's display, XCB on GPUI's connection | GTK calls on the GTK thread. Boxed callback data is taken back once. Xlib errors are trapped by GDK. GPUI's XCB connection is borrowed, not closed. |
| `app/src/webview/linux/pump.rs` | GLib's poll fds (`g_main_context_prepare`/`query`/`check`), an eventfd and `poll(2)` on the pump's doorbell thread | GLib's prepare, query and check with the default context acquired; the check keeps GDK's Wayland source from holding its announced display read past the call. The doorbell's thread only polls descriptor numbers and never closes them; a descriptor closed meanwhile reads as ready (`POLLNVAL`), which rings once. |
| `app/src/webview/macos.rs` | The Escape-handling WKWebView subclass, scheme and message handlers, UI and navigation delegates, a method swizzle and a GPUI `NativeView` | Main thread. WebKit retains the handlers. `Native` retains the delegate and clears it on drop. The file input takes its copied WebKit block before cancelling the sheet or delivering a selection, so a reentrant callback cannot answer twice. The URL array lives through the call. Delayed callbacks retain the initiating `WKFrameInfo` for its security origin and script target, check the live document generation and use weak references to the view and window. A scheme task is answered only before WebKit stops it. The swizzled method keeps the original signature. An attached view is in no other hierarchy, and GPUI alone sets its frame, hidden state and superview. |
| `app/src/webview/windows.rs` | WebView2 through COM, child windows | The controller and its window are used on their thread while the webview lives. |
| `app/src/win32.rs` | Window style, z-order and minimized state of an `HWND`, CryptoAPI root enumeration and chain validation | The window is alive. The TLS usage identifier lives through chain construction. Each chain is freed once and certificate bytes are copied before enumeration releases the context. The store is closed once. |
| `app/src/workbench/accessibility.rs` | Two `NSApplication` accessibility methods replaced at run time | The replacements have the signatures of the originals and call them for other attributes. The class of a value an accessibility client sets is checked before it is read. |
| `app/src/workbench/dialogs.rs` | libc `uname` | The call writes only into the zeroed struct it is given; the strings are read from it without `unsafe`. |
| `app/src/workbench/external_terminal/windows.rs` | `CreateProcessW`, process wait and exit query in the Windows test | The writable command line and terminated UTF-16 buffers live through creation. Each returned handle has one owner. The test holds its process handle through both calls. |
| `app/src/workbench/menubar.rs` | `NSMenuItem` with a selector | The selectors are ones AppKit answers. Main thread. |
| `app/src/workbench/process_explorer.rs` | libc `kill`, `sysconf` | The pid is a row of the process list. |
| `app/src/workbench/terminal_quick_fix.rs` | libc `kill` | The pid is a field of digits from `lsof`, never 0 or negative (`capture_pid`). |
| `app_cef/src/platform.rs` | The `NSView` behind a CEF window handle and behind a GPUI window handle | CEF retains the browser's view while the browser is open; GPUI's view lives as long as the window. All calls run on the main thread. |
| `exthost/src/job.rs` | Windows job creation, limits and process assignment. Tests query the console and wait for a process. | Each unnamed job has a single non-inheritable owned handle. The limit buffer and both handles stay live through their calls. |
| `exthost/src/lib.rs` | libc `kill`: SIGTERM to a host process past its grace time | The reaper holds the child mutex from the live-status check through the signal, excluding concurrent waits and PID reuse. |
| `exthost/src/main_thread_secret_state/windows.rs` | Credential Manager | Credentials that the system allocates are freed once with `CredFree`. |
| `exthost/src/pipe.rs` | Named pipes with overlapped I/O | A buffer and its `OVERLAPPED` outlive the operation: the function returns only after the operation ends. |
| `exthost/src/request/macos.rs` | NSURLSession, CFNetwork proxies and PAC, GSS | Copy-rule objects are released once. The PAC callback writes into a slot that outlives its run loop. |
| `exthost/src/request/windows.rs` | WinHTTP proxy settings | Strings that WinHTTP allocates are freed once. |
| `exthost_napi/src/async_work.rs` | Worker threads running `napi_async_execute_callback`s, completions posted onto the JS-thread queue, tsfn dispatch across threads | An env pointer is validated by `env_from_raw` before any use; the type-level note in the file and the `SAFETY` comment at each hop name why the env and the callback data outlive that hop. |
| `exthost_native/src/loader.rs` | `libloading::Library::new` (`dlopen`), `get` for the `rscode_extension_v1` descriptor getter, `std::ptr::read` of the descriptor, calls through the guest's `activate`/`deactivate` | The D4 trust gate admits the artifact before `dlopen`, so its code may run in the process. Only the ABI version and build id are read before `activate`; both matching is what makes the getter/activate/deactivate signatures the agreed ones. The library field drops after the descriptor so the mapping outlives the shutdown hook. |
| `exthost_native/src/vtable.rs` | No unsafe operation; the file declares the C-ABI types whose `extern "C" fn` pointer members are spelled `unsafe` | Calling through those pointers is `exthost_native/src/loader.rs`'s row; the declarations only name the agreed signatures the ABI version and build id pin down. |
| `exthost_native/tests/trust_gate.rs` | `libloading` symbol resolution of the fixture's counter getters and calls through them | Each `SAFETY` comment names that the symbols resolve in the still-mapped fixture library the test owns and that the getters are plain C functions with no pointers crossing. |
| `rscode_sdk/src/native.rs` | The `export_native_descriptor!` macro expansion: `#[unsafe(no_mangle)]` on the descriptor getter and the `unsafe extern "C" fn` activate/deactivate trampolines it installs | The trampolines ignore the raw vtable pointer (the SDK's native surface is not yet read) and only construct the author's `Extension` and call its safe trait methods, so no pointer is dereferenced; the attribute and fn bodies live inside the macro so the crate keeps `#![forbid(unsafe_code)]` and authors write no unsafe. |
| `exthost_napi/src/helpers.rs` | `CStr::from_ptr` and `slice::from_raw_parts` over pointers a C caller hands in | The N-API contract: a `const char*` is NUL-terminated, and a (pointer, length) pair names that many valid bytes for the call. |
| `exthost_napi/src/lib.rs` | No unsafe operation of its own; the crate-level `unsafe_op_in_unsafe_fn` allow | The `reason` on the attribute: N-API C entry points are unsafe as a whole, and the per-operation fact sits on each function. |
| `exthost_napi/src/loader.rs` | `libloading::Library::new` (`dlopen`) and `get` for `napi_register_module_v1` | The path names a valid platform dynamic library; an N-API addon exports `napi_register_module_v1` with the documented signature. The library is forgotten after the load so the mapping outlives the addon's exports, Node's semantics. |
| `exthost_napi/src/shim.rs` | The exported `extern "C"` `napi_*` entry points over raw `napi_env`/`napi_value` pointers | Every entry point validates its env through `env_from_raw` and its pointer arguments through the `check_arg!` guards before any dereference; the per-block fact is the `SAFETY` comment beside it. |
| `exthost_napi/src/state.rs` | `Ctx::from_raw`, `Box::into_raw`/`from_raw` on `NapiEnv`, the raw context pointer behind `EngineHold` | An `Owned` env keeps its engine handles alive; a `Borrowed` env wraps a context the guest engine is already executing on and never outlives that engine. `env_from_raw` rejects null and returns the unique live pointer. |
| `exthost_napi/src/types.rs` | No unsafe blocks; `unsafe extern "C"` function-pointer aliases for the N-API callbacks | Declarations only; each signature mirrors `node_api.h` so an addon's function pointers are called with the ABI they were compiled against. |
| `exthost_napi/tests/fixture-napi-rs/src/lib.rs` | `napi::sys::napi_run_script` with null arguments, as the out-of-subset probe | The probe only observes the returned status: the host's shim marks the symbol deferred and answers `napi_generic_failure` without touching the arguments. The addon's real functions go through napi-rs's safe wrappers. |
| `exthost_napi/tests/fixture_load.rs` | `load_addon` on the C fixture bundle, `NapiEnv::new_borrowed`, `env_from_raw`, `with_ctx` | Each `SAFETY` comment names it: the path is the bundle `cc` built a moment earlier and the env is the live shared (or borrowed) test env. |
| `exthost_napi/tests/fixture_napi_rs.rs` | `load_addon` on the napi-rs cdylib, `env_from_raw` | The path is the cdylib cargo just built and the env is the live boxed test env. |
| `exthost_napi/tests/supported_table.rs` | `Box::from_raw` on the shared test env | The env came from `Box::into_raw` in the same file and is taken back once, when the conformance walk ends. |
| `exthost_qjs/src/builtins.rs` | `std::env::set_var`/`remove_var` in a test | The test process is single-threaded with respect to environment access at that point. |
| `exthost_rt/src/reaper.rs` | libc `getpid`/`setpgid`-adjacent spawn attributes, `kill(-pgid, …)` for the group signals, a `pre_exec` `setsid`, `fork`/`_exit` for the sidecar's double fork, `kqueue`/`kevent`/`close` to watch the host pid | Pids, pgids and fds by value, no owned pointers. The `pre_exec` closure calls only async-signal-safe `setsid`; `fork` runs in the single-threaded re-exec'd sidecar before any threads exist, and the intermediate child only calls `_exit`. The kevent buffers are stack values that outlive their calls. |
| `exthost_rt/src/main.rs` | libc `setpgid(0, 0)` making the host its own process-group leader at startup, `signal(SIGTERM, SIG_IGN)` so the graceful group kill cannot take the host down with its group | Pid and signal arguments by value, no pointers; the calls cannot touch Rust memory. The SIGTERM disposition changes only on the exit path. |
| `exthost_rt/src/spawn_registry.rs` | libc `kill`: SIGTERM to a registered extension child | A pid and a signal number by value, no pointers. The pid comes from the registry's own bookkeeping. |
| `exthost_rt/src/supervision.rs` | libc `kqueue`/`kevent`/`close` for the macOS parent-death watch, `kill(pid, 0)` for the poll | The kevent change/event buffers are stack values that outlive their calls; the kqueue fd is closed once, after the wait thread is joined. `kill` takes a pid and signal 0 by value — error checking only, no pointers. |
| `exthost_rt/tests/orphan.rs` | libc `kill`: SIGKILL to the test's own driver and host processes, signal 0 as the process-table probe | Signal 0 only checks that a pid exists; the test signals only the processes it started. |
| `exthost_rt/tests/tree_reaping.rs` | A `pre_exec` `setsid` for the sidecar, libc `setpgid(0, 0)`/`getpid` making the driver a group leader, `kill(pid, 0)` as the liveness probe, SIGKILL to the test's own driver | The `pre_exec` closure calls only async-signal-safe `setsid` between fork and exec. Signal 0 sends nothing; the test signals only the processes it started. |
| `exthost_rt/src/guest.rs` | `NapiEnv::new_borrowed` over the live guest context, `load_addon`, `env_from_raw`, one env-pointer dereference | The env box is leaked on purpose because an addon's exports outlive the load (Node's semantics); the dereferenced pointer is the one `env_from_raw` just validated. |
| `exthost/src/exit_tests.rs` | libc `kill`: whether a test's process is alive, and ending its own `sleep` | Signal 0 only checks that a pid exists; the test signals only the processes it started. |
| `exthost_napi/src/async_work.rs` | Worker threads running `napi_async_execute_callback`s, completions posted onto the JS-thread queue, tsfn dispatch across threads | An env pointer is validated by `env_from_raw` before any use; the type-level note in the file and the `SAFETY` comment at each hop name why the env and the callback data outlive that hop. |
| `exthost_native/src/loader.rs` | `libloading::Library::new` (`dlopen`), `get` for the `rscode_extension_v1` descriptor getter, `std::ptr::read` of the descriptor, calls through the guest's `activate`/`deactivate` | The D4 trust gate admits the artifact before `dlopen`, so its code may run in the process. Only the ABI version and build id are read before `activate`; both matching is what makes the getter/activate/deactivate signatures the agreed ones. The library field drops after the descriptor so the mapping outlives the shutdown hook. |
| `exthost_native/src/vtable.rs` | No unsafe operation; the file declares the C-ABI types whose `extern "C" fn` pointer members are spelled `unsafe` | Calling through those pointers is `exthost_native/src/loader.rs`'s row; the declarations only name the agreed signatures the ABI version and build id pin down. |
| `exthost_native/tests/trust_gate.rs` | `libloading` symbol resolution of the fixture's counter getters and calls through them | Each `SAFETY` comment names that the symbols resolve in the still-mapped fixture library the test owns and that the getters are plain C functions with no pointers crossing. |
| `rscode_sdk/src/native.rs` | The `export_native_descriptor!` macro expansion: `#[unsafe(no_mangle)]` on the descriptor getter and the `unsafe extern "C" fn` activate/deactivate trampolines it installs | The trampolines ignore the raw vtable pointer (the SDK's native surface is not yet read) and only construct the author's `Extension` and call its safe trait methods, so no pointer is dereferenced; the attribute and fn bodies live inside the macro so the crate keeps `#![forbid(unsafe_code)]` and authors write no unsafe. |
| `exthost_napi/src/helpers.rs` | `CStr::from_ptr` and `slice::from_raw_parts` over pointers a C caller hands in | The N-API contract: a `const char*` is NUL-terminated, and a (pointer, length) pair names that many valid bytes for the call. |
| `exthost_napi/src/lib.rs` | No unsafe operation of its own; the crate-level `unsafe_op_in_unsafe_fn` allow | The `reason` on the attribute: N-API C entry points are unsafe as a whole, and the per-operation fact sits on each function. |
| `exthost_napi/src/loader.rs` | `libloading::Library::new` (`dlopen`) and `get` for `napi_register_module_v1` | The path names a valid platform dynamic library; an N-API addon exports `napi_register_module_v1` with the documented signature. The library is forgotten after the load so the mapping outlives the addon's exports, Node's semantics. |
| `exthost_napi/src/shim.rs` | The exported `extern "C"` `napi_*` entry points over raw `napi_env`/`napi_value` pointers | Every entry point validates its env through `env_from_raw` and its pointer arguments through the `check_arg!` guards before any dereference; the per-block fact is the `SAFETY` comment beside it. |
| `exthost_napi/src/state.rs` | `Ctx::from_raw`, `Box::into_raw`/`from_raw` on `NapiEnv`, the raw context pointer behind `EngineHold` | An `Owned` env keeps its engine handles alive; a `Borrowed` env wraps a context the guest engine is already executing on and never outlives that engine. `env_from_raw` rejects null and returns the unique live pointer. |
| `exthost_napi/src/types.rs` | No unsafe blocks; `unsafe extern "C"` function-pointer aliases for the N-API callbacks | Declarations only; each signature mirrors `node_api.h` so an addon's function pointers are called with the ABI they were compiled against. |
| `exthost_napi/tests/fixture-napi-rs/src/lib.rs` | `napi::sys::napi_run_script` with null arguments, as the out-of-subset probe | The probe only observes the returned status: the host's shim marks the symbol deferred and answers `napi_generic_failure` without touching the arguments. The addon's real functions go through napi-rs's safe wrappers. |
| `exthost_napi/tests/fixture_load.rs` | `load_addon` on the C fixture bundle, `NapiEnv::new_borrowed`, `env_from_raw`, `with_ctx` | Each `SAFETY` comment names it: the path is the bundle `cc` built a moment earlier and the env is the live shared (or borrowed) test env. |
| `exthost_napi/tests/fixture_napi_rs.rs` | `load_addon` on the napi-rs cdylib, `env_from_raw` | The path is the cdylib cargo just built and the env is the live boxed test env. |
| `exthost_napi/tests/supported_table.rs` | `Box::from_raw` on the shared test env | The env came from `Box::into_raw` in the same file and is taken back once, when the conformance walk ends. |
| `exthost_qjs/src/builtins.rs` | `std::env::set_var`/`remove_var` in a test | The test process is single-threaded with respect to environment access at that point. |
| `exthost_rt/src/reaper.rs` | libc `getpid`/`setpgid`-adjacent spawn attributes, `kill(-pgid, …)` for the group signals, a `pre_exec` `setsid`, `fork`/`_exit` for the sidecar's double fork, `kqueue`/`kevent`/`close` to watch the host pid | Pids, pgids and fds by value, no owned pointers. The `pre_exec` closure calls only async-signal-safe `setsid`; `fork` runs in the single-threaded re-exec'd sidecar before any threads exist, and the intermediate child only calls `_exit`. The kevent buffers are stack values that outlive their calls. |
| `exthost_rt/src/main.rs` | libc `setpgid(0, 0)` making the host its own process-group leader at startup, `signal(SIGTERM, SIG_IGN)` so the graceful group kill cannot take the host down with its group | Pid and signal arguments by value, no pointers; the calls cannot touch Rust memory. The SIGTERM disposition changes only on the exit path. |
| `exthost_rt/src/spawn_registry.rs` | libc `kill`: SIGTERM to a registered extension child | A pid and a signal number by value, no pointers. The pid comes from the registry's own bookkeeping. |
| `exthost_rt/src/supervision.rs` | libc `kqueue`/`kevent`/`close` for the macOS parent-death watch, `kill(pid, 0)` for the poll | The kevent change/event buffers are stack values that outlive their calls; the kqueue fd is closed once, after the wait thread is joined. `kill` takes a pid and signal 0 by value — error checking only, no pointers. |
| `exthost_rt/tests/orphan.rs` | libc `kill`: SIGKILL to the test's own driver and host processes, signal 0 as the process-table probe | Signal 0 only checks that a pid exists; the test signals only the processes it started. |
| `exthost_rt/tests/tree_reaping.rs` | A `pre_exec` `setsid` for the sidecar, libc `setpgid(0, 0)`/`getpid` making the driver a group leader, `kill(pid, 0)` as the liveness probe, SIGKILL to the test's own driver | The `pre_exec` closure calls only async-signal-safe `setsid` between fork and exec. Signal 0 sends nothing; the test signals only the processes it started. |
| `exthost_rt/src/guest.rs` | `NapiEnv::new_borrowed` over the live guest context, `load_addon`, `env_from_raw`, one env-pointer dereference | The env box is leaked on purpose because an addon's exports outlive the load (Node's semantics); the dereferenced pointer is the one `env_from_raw` just validated. |

## The checks

Each check fails on a violation. "Shown red" names the planted violation that proved it.

| Rule | Check | Runs | Shown red |
|---|---|---|---|
| No `unsafe` in the nine pure crates | `#![forbid(unsafe_code)]` at each crate root | Every build | An `unsafe` block added to `diff/src/lib.rs` stops the build. |
| An unsafe operation in an `unsafe fn` needs its own block | `unsafe_op_in_unsafe_fn = "deny"` in `native/Cargo.toml` | Every build | A raw pointer read without a block in an `unsafe fn` of `exthost` stops the build. |
| Each block has a `SAFETY` comment | `clippy::undocumented_unsafe_blocks = "deny"` in `native/Cargo.toml` | `cargo clippy --workspace --all-targets --locked -- -D warnings`, in the `safety` jobs of `.github/workflows/ci.yml` | A block without a comment in `exthost/src/utc.rs` fails clippy. |
| `unsafe` only in the listed files | `bun port/tools/ci/docs-check.ts` | Seconds, anywhere, and in the `checks` job of `.github/workflows/ci.yml` | A file with `unsafe` that is not in the inventory fails the check. |
| No known vulnerable dependency | `cargo deny --locked check advisories` with `native/deny.toml` | Seconds, needs the advisory database. In the `checks` job of `.github/workflows/ci.yml` | The first run on the lock file failed on four advisories. |

Notes on the checks:

- Clippy sees only the code of the OS it builds for, so the gate is one run per OS. `native/Cargo.toml` turns the other clippy lints off except a few that catch leftovers (`dbg!`, `todo!`, a lock held across `.await`, an `allow` without a reason), and `-D warnings` fails the run on any rustc warning. All three run from a laptop through the Studio:
  - macOS: `port/tools/infra/studio 'cd native && cargo gc clippy --workspace --all-targets --locked -- -D warnings'`
  - Windows: `port/tools/build/windows-build 'cargo xwin clippy --workspace --all-targets --target x86_64-pc-windows-msvc --locked -- -D warnings'`
  - Linux: `port/tools/build/linux-build 'cd native && rustup component add clippy && cargo gc clippy --workspace --all-targets --locked -- -D warnings'`. The image of `port/tools/linux/Dockerfile` has no clippy, so each run adds it.
- An ignored advisory in `native/deny.toml` has a reason. If the reason no longer holds, remove the entry.
- `.github/workflows/ci.yml` runs clippy in its own `safety` job on macOS arm64 and Linux x64 and arm64, none of them expected red, so a missing SAFETY comment fails the run on each. Windows is paused and out of ci.yml: there the `port/tools/build/windows-build` command of this list is the gate.

## What the checks do not prove

- A `SAFETY` comment is a claim. The lint proves that the comment exists, not that it is true. The reviewer does that.
- FFI code cannot run under Miri. Miri on the pure crates was tried and dropped: those crates have no `unsafe` code, and one test binary of `diff` did not finish in 17 minutes.
- AddressSanitizer on the test suites of `storage`, `textmate` and `treesitter` (the crates over C libraries) is not set up. It needs a nightly toolchain and a C build with the sanitizer.
- The lints do not reach dependencies. GPUI, `native/vendor` and the C libraries are trusted as they are.
- Grammars run as wasm inside wasmtime's sandbox, so a faulty grammar cannot write outside its store's memory. tree-sitter's C runtime, which drives them and builds the trees, and wasmtime's compiler and C API are trusted as they are.

## Known weak points

- `app/src/main.rs::apply_shell_env` and `use_shared_memory_webview_frames` call `set_var` while the launch listener can already accept clients. Keep environment reads out of `app/src/launch.rs::listen` and `handle_client`. A later change can break this invariant without a compile error.
- `app/src/touch_bar.rs` catches the `NSRangeException` KVO raises when a Touch Bar finder observation removes an observation the view does not hold. It relies on KVO raising that exception before it changes any observation and after it releases its registration lock, which Apple does not document. Protective libraries for iOS (XXShield, JJException) wrap the same method the same way, and the Touch Bar Macs of rscode#337 ran on after the catch.

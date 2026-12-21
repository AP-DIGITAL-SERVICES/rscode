//! The manifest-declared capability set (design §8.2, FR-018): which `vscode.wit` imports — and
//! which WASI facilities — a WASM guest is allowed to use. The sandbox boundary is wasmtime plus
//! this wiring (NFR-007): the component's `Linker` contains exactly the functions the manifest
//! granted, so an undeclared call is an unsatisfied import at instantiation and surfaces as the
//! named [`CapabilityDenied`] — never a trap of the host or another guest.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

/// The named refusal a guest observes when it calls a capability its manifest does not declare
/// (design §8.2, FR-006). Carried through the wire as `types.error::capability-denied(name)` so
/// the string is greppable across runtimes (JS, Rust, N-API) per design §7.
///
/// Displayed as `CapabilityDenied("<capability>")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityDenied(pub String);

impl fmt::Display for CapabilityDenied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CapabilityDenied(\"{}\")", self.0)
    }
}

impl std::error::Error for CapabilityDenied {}

/// A capability the manifest can declare under `rscode.capabilities`.
///
/// The wire names match the manifest strings exactly; `parse` is the only constructor from
/// manifest data, and an unknown name is a manifest error, never silently ignored (default-deny
/// means a typo cannot widen the grant).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Capability {
    /// `workspace.fs.read` — read the workspace folders. Backs `workspace-fs.read-file`/`stat`/
    /// `read-directory` and the read-only WASI preopen of each workspace root.
    WorkspaceFsRead,
    /// `workspace.fs.write` — write inside the workspace folders. Backs `workspace-fs.write-file`/
    /// `create-directory`/`delete` and upgrades the WASI preopens to read-write.
    WorkspaceFsWrite,
    /// `process.spawn` — attributed child processes (design §10.2). Backs the `process` interface.
    ProcessSpawn,
    /// `network` — outbound sockets. Wires the `wasi:sockets` interfaces into the linker.
    Network,
    /// `webview` — hosted webview panels. Backs the `webviews` interface.
    Webview,
}

impl Capability {
    /// The manifest wire name (`rscode.capabilities` entry).
    pub fn name(self) -> &'static str {
        match self {
            Capability::WorkspaceFsRead => "workspace.fs.read",
            Capability::WorkspaceFsWrite => "workspace.fs.write",
            Capability::ProcessSpawn => "process.spawn",
            Capability::Network => "network",
            Capability::Webview => "webview",
        }
    }

    /// Parse one manifest entry. Unknown names are a manifest error: default-deny means a typo
    /// must not silently narrow or widen the grant, so the load refuses with the unknown name.
    pub fn parse(manifest: &str) -> Result<Capability, UnknownCapability> {
        match manifest {
            "workspace.fs.read" => Ok(Capability::WorkspaceFsRead),
            "workspace.fs.write" => Ok(Capability::WorkspaceFsWrite),
            "process.spawn" => Ok(Capability::ProcessSpawn),
            "network" => Ok(Capability::Network),
            "webview" => Ok(Capability::Webview),
            other => Err(UnknownCapability(other.to_owned())),
        }
    }

    /// Every capability the manifest could declare, in wire-name order (for docs and tests).
    pub fn all() -> &'static [Capability] {
        &[
            Capability::Network,
            Capability::ProcessSpawn,
            Capability::Webview,
            Capability::WorkspaceFsRead,
            Capability::WorkspaceFsWrite,
        ]
    }
}

/// An entry in `rscode.capabilities` that names no known capability. Surfaced as a manifest
/// error at load, never silently dropped (default-deny).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownCapability(pub String);

impl fmt::Display for UnknownCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown rscode.capabilities entry \"{}\"", self.0)
    }
}

impl std::error::Error for UnknownCapability {}

/// The parsed capability grant of one extension's manifest (design §8.2's `rscode.capabilities`
/// array) plus the workspace folders the fs capabilities scope to.
#[derive(Debug, Clone, Default)]
pub struct CapabilitySet {
    granted: BTreeSet<Capability>,
    /// Workspace folder roots the fs preopens scope to. Populated by the host from the init
    /// data's workspace folders; empty (no fs capability can do anything) for an empty window.
    pub workspace_folders: Vec<PathBuf>,
}

impl CapabilitySet {
    /// Parse a manifest's `rscode.capabilities` string list. Unknown entries are refused.
    pub fn from_manifest(entries: &[String]) -> Result<CapabilitySet, UnknownCapability> {
        let mut granted = BTreeSet::new();
        for entry in entries {
            granted.insert(Capability::parse(entry)?);
        }
        Ok(CapabilitySet {
            granted,
            workspace_folders: Vec::new(),
        })
    }

    /// Attach the workspace folders the fs capabilities scope to.
    pub fn with_workspace_folders(mut self, folders: Vec<PathBuf>) -> CapabilitySet {
        self.workspace_folders = folders;
        self
    }

    /// Whether `cap` is granted.
    pub fn has(&self, cap: Capability) -> bool {
        self.granted.contains(&cap)
    }

    /// Assert `cap` is granted, else the named refusal the guest observes.
    pub fn require(&self, cap: Capability) -> Result<(), CapabilityDenied> {
        if self.has(cap) {
            Ok(())
        } else {
            Err(CapabilityDenied(cap.name().to_owned()))
        }
    }

    /// The granted capabilities in wire-name order (the Window-log line).
    pub fn granted_names(&self) -> Vec<&'static str> {
        self.granted.iter().map(|c| c.name()).collect()
    }
}

/// Resolve a guest-supplied workspace path against the fs preopens (design §8.2): the fs
/// capabilities are scoped to the workspace folders, so any path escaping every root is the
/// named denial rather than a filesystem operation. This is the string-level guard the
/// `workspace-fs` host functions run before touching the disk; the WASI preopen enforces the
/// same boundary for the guest's own `wasi:filesystem` calls.
pub fn resolve_scoped<'a>(
    folders: &'a [PathBuf],
    path: &Path,
) -> Result<PathBuf, CapabilityDenied> {
    // A relative path is interpreted against the single workspace root when there is exactly one;
    // with zero or several roots a relative path is ambiguous and refused (the fs capability is
    // workspace-scoped, not cwd-scoped).
    let candidate: PathBuf = if path.is_absolute() {
        path.to_path_buf()
    } else if folders.len() == 1 {
        folders[0].join(path)
    } else {
        return Err(CapabilityDenied("workspace.fs.read".to_owned()));
    };
    // Lexical containment: reject `..` escapes by normalizing the candidate before the prefix
    // check. This is string-level (no symlink resolution — that is the WASI preopen's job, which
    // refuses at open time); the host-function layer applies the same boundary for API calls that
    // never touch the guest's own fd table.
    let normalized = normalize(&candidate);
    if folders.iter().any(|root| normalized.starts_with(root)) {
        Ok(normalized)
    } else {
        Err(CapabilityDenied("workspace.fs.read".to_owned()))
    }
}

/// Lexically normalize a path: resolve `.` and `..` components without touching the filesystem.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(entries: &[&str]) -> CapabilitySet {
        let owned: Vec<String> = entries.iter().map(|s| s.to_string()).collect();
        CapabilitySet::from_manifest(&owned).unwrap()
    }

    /// FR-018: a granted capability parses and is present; an undeclared one is denied with the
    /// named error.
    #[test]
    fn grant_and_named_denial() {
        let caps = set(&["workspace.fs.read"]);
        assert!(caps.has(Capability::WorkspaceFsRead));
        assert!(caps.require(Capability::WorkspaceFsRead).is_ok());
        let err = caps.require(Capability::ProcessSpawn).unwrap_err();
        assert_eq!(err.to_string(), "CapabilityDenied(\"process.spawn\")");
    }

    /// Default-deny: an unknown manifest entry is a load-time error, not a silent drop.
    #[test]
    fn unknown_capability_is_refused() {
        let owned = vec!["fs.everything".to_string()];
        let err = CapabilitySet::from_manifest(&owned).unwrap_err();
        assert_eq!(err.0, "fs.everything");
    }

    /// Every capability round-trips through its wire name.
    #[test]
    fn capability_names_round_trip() {
        for cap in Capability::all() {
            assert_eq!(Capability::parse(cap.name()).unwrap(), *cap);
        }
    }

    /// The fs boundary: paths inside a workspace root resolve; escapes are denied by name.
    #[test]
    fn scoped_resolution_contains_and_denies_escapes() {
        let folders = vec![PathBuf::from("/workspace")];
        let ok = resolve_scoped(&folders, Path::new("/workspace/src/main.rs")).unwrap();
        assert_eq!(ok, PathBuf::from("/workspace/src/main.rs"));
        // A relative path joins the single root.
        let rel = resolve_scoped(&folders, Path::new("src/main.rs")).unwrap();
        assert_eq!(rel, PathBuf::from("/workspace/src/main.rs"));
        // `..` escaping the root is denied.
        assert!(resolve_scoped(&folders, Path::new("/workspace/../etc/passwd")).is_err());
        // A path outside every root is denied.
        assert!(resolve_scoped(&folders, Path::new("/elsewhere/x")).is_err());
        // Empty workspace: even an absolute path is denied (nothing to scope to).
        assert!(resolve_scoped(&[], Path::new("/workspace/x")).is_err());
    }
}

//! Design §9.2's routing table: every manifest shape → the runtime and artifact that runs it,
//! with each refusal a named, logged error and the hybrid fallback contract (FR-019, FR-023,
//! FR-006). The table is a pure decision over the scan data (task 8's `rscode` section arrives
//! in the manifest description) plus the host's own facts (which host binary this is, the target
//! platform, the D4 trust gate); nothing here touches the filesystem — artifact existence and the
//! build lock are checked by the consumers (`exthost_wasm`'s embedder, `exthost_native`'s
//! loader), whose errors fold into the same named set through [`RoutingError::Artifact`].

use std::collections::BTreeMap;
use std::fmt;

use exthost_native::loader::NativeLoadError;
use exthost_native::trust::{NativeTierNotTrusted, TrustGate};
use serde_json::Value;

/// Which extension-host binary owns the decision (§9.2's rows split on it): Bun/Node ignore the
/// `rscode` section entirely; the Rust host routes on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKind {
    /// The Bun (or upstream Node) host: JS `main`, always.
    Bun,
    /// The Rust host (`rscode-exthost`).
    Rust,
}

/// The §9.1 native tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeTier {
    /// A WASI component run by `exthost_wasm` under the declared capabilities.
    Wasm,
    /// A cdylib run by `exthost_native` under the D4 trust grant.
    Native,
}

/// The parsed optional top-level `rscode` manifest section (§9.1, D5). Unknown fields are
/// ignored at parse time (C7b: the manifest stays a valid VS Code manifest); a section that
/// fails the known fields' shape is a named routing error, not a scan failure.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RscodeSection {
    /// `rscode.native.tier`; `None` when the section or `native` is absent.
    pub tier: Option<NativeTier>,
    /// `rscode.native.artifact`, the extension-relative artifact path.
    pub artifact: Option<String>,
    /// `rscode.native.targets`: per-`targetPlatform` artifact paths.
    pub targets: BTreeMap<String, String>,
    /// `rscode.capabilities`: the declared capability names (`exthost_wasm::capability` parses).
    pub capabilities: Vec<String>,
}

impl RscodeSection {
    /// Reads the section out of a manifest `Value`; absent → `None`. A present section with a
    /// malformed known field is a routing error named by [`RoutingError::Manifest`] — the rest
    /// of the manifest is untouched.
    pub fn parse(manifest: &Value) -> Result<Option<RscodeSection>, RoutingError> {
        let Some(section) = manifest.get("rscode") else {
            return Ok(None);
        };
        if section.get("version").and_then(Value::as_u64) != Some(1) {
            return Err(RoutingError::Manifest(
                "rscode.version must be 1 (the only version this host routes)".into(),
            ));
        }
        let mut parsed = RscodeSection::default();
        if let Some(native) = section.get("native") {
            // The tier is required as soon as `native` is present; a `native` block without one is a
            // malformed section (a hard error). A section that has no `native` at all (e.g. only
            // `capabilities`) keeps the JS route — the check lives here so `route` can treat a
            // tier-less section as "no native".
            let tier = native.get("tier").ok_or_else(|| {
                RoutingError::Manifest("rscode.native.tier is required when rscode.native is present".into())
            })?;
            parsed.tier = Some(match tier.as_str() {
                Some("wasm") => NativeTier::Wasm,
                Some("native") => NativeTier::Native,
                _ => {
                    return Err(RoutingError::Manifest(format!(
                        "rscode.native.tier must be \"wasm\" or \"native\" (got {tier})"
                    )));
                }
            });
            parsed.artifact = native
                .get("artifact")
                .map(|artifact| {
                    artifact.as_str().map(str::to_owned).ok_or_else(|| {
                        RoutingError::Manifest("rscode.native.artifact must be a string".into())
                    })
                })
                .transpose()?;
            if let Some(targets) = native.get("targets") {
                let targets = targets.as_object().ok_or_else(|| {
                    RoutingError::Manifest("rscode.native.targets must be an object".into())
                })?;
                for (target, artifact) in targets {
                    let artifact = artifact.as_str().ok_or_else(|| {
                        RoutingError::Manifest(format!(
                            "rscode.native.targets.{target} must be a string"
                        ))
                    })?;
                    parsed.targets.insert(target.clone(), artifact.to_owned());
                }
            }
        }
        if let Some(capabilities) = section.get("capabilities") {
            let capabilities = capabilities.as_array().ok_or_else(|| {
                RoutingError::Manifest("rscode.capabilities must be an array of strings".into())
            })?;
            for capability in capabilities {
                let capability = capability.as_str().ok_or_else(|| {
                    RoutingError::Manifest("rscode.capabilities must be an array of strings".into())
                })?;
                parsed.capabilities.push(capability.to_owned());
            }
        }
        Ok(Some(parsed))
    }
}

/// The chosen runtime and artifact (§9.2's left-hand side).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Routing {
    /// The JS `main`, on Bun/Node or the Rust host's QuickJS engine.
    JsMain,
    /// `exthost_wasm` runs the component at this extension-relative path under the declared
    /// capabilities.
    WasmComponent { artifact: String, capabilities: Vec<String> },
    /// `exthost_native` loads the target-matched cdylib at this extension-relative path under
    /// the D4 grant it was routed with.
    NativeCdylib { artifact: String },
}

/// A named routing failure (FR-006): the name is the log surface the Window output channel
/// shows (design §9.2's "named error logged"), never a silent fall-through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoutingError {
    /// The `rscode` section itself is malformed (a §9.1 shape the parser rejects).
    Manifest(String),
    /// `tier = "native"` without a trust grant (D4); carries the gate's named error.
    NativeTierNotTrusted(String),
    /// The artifact the route needs is missing, or `load_native` refused it — the build lock's
    /// `NativeBuildMismatch` or an incompatible ABI; carries the loader's named error.
    Artifact(String),
}

impl RoutingError {
    /// §9.2's fallback contract: with a JS `main` the failure degrades to the QuickJS route;
    /// without one it is the activation error the extension reports.
    pub fn route_or_error(self, has_js_main: bool) -> Result<Routing, RoutingError> {
        if has_js_main {
            Ok(Routing::JsMain)
        } else {
            Err(self)
        }
    }
}

impl fmt::Display for RoutingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RoutingError::Manifest(detail) => write!(f, "InvalidRscodeManifest: {detail}"),
            RoutingError::NativeTierNotTrusted(detail) => {
                write!(f, "NativeTierNotTrusted: {detail}")
            }
            RoutingError::Artifact(detail) => write!(f, "{detail}"),
        }
    }
}

impl std::error::Error for RoutingError {}

impl From<NativeTierNotTrusted> for RoutingError {
    fn from(error: NativeTierNotTrusted) -> Self {
        RoutingError::NativeTierNotTrusted(error.0)
    }
}

impl From<NativeLoadError> for RoutingError {
    fn from(error: NativeLoadError) -> Self {
        RoutingError::Artifact(error.to_string())
    }
}

/// The current platform's `targetPlatform` string, in the manifest's `native.targets` key space
/// (`<os>-<arch>`, the store's spelling: `darwin-arm64`, `linux-x64`, `win32-arm64`, …).
pub fn target_platform() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        // The store's `targetPlatform` spells Windows `win32` (VS Code's platform names use
        // `win32-x64`/`win32-arm64`), never `windows`; the manifest's `native.targets` keys follow it.
        "windows" => "win32",
        os => os,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        arch => arch,
    };
    format!("{os}-{arch}")
}

/// §9.2's table, one row per manifest shape. `has_js_main` is whether the manifest names a JS
/// `main` (the hybrid's VS Code half); `extension_id`/`publisher` feed the D4 trust gate;
/// `artifact_exists` answers the only filesystem question the table asks, kept a parameter so
/// the matrix is a pure test.
pub fn route(
    host: HostKind,
    section: Option<&RscodeSection>,
    has_js_main: bool,
    extension_id: &str,
    publisher: &str,
    trust_gate: &TrustGate,
    artifact_exists: impl Fn(&str) -> bool,
) -> Result<Routing, RoutingError> {
    // Bun/Node: the `rscode` section is inert — the hybrid's VS Code half runs its JS main.
    if host == HostKind::Bun {
        return Ok(Routing::JsMain);
    }
    let Some(section) = section else {
        // Rust host, no `rscode.native`: the JS main runs on QuickJS (§9.2 row 2); a codeless
        // extension routes to the same "nothing to load" surface upstream gives it.
        return Ok(Routing::JsMain);
    };
    let Some(tier) = section.tier else {
        // A section without `rscode.native` (only `capabilities`, say) leaves the JS main in charge;
        // `parse` already rejects a `native` block that omits its tier as a manifest error.
        return Ok(Routing::JsMain);
    };
    // A native section requires an artifact: the current platform's entry first, then the shared
    // path. Absent both, §9.2's missing-artifact row applies — the named error, with the hybrid
    // fallback when a JS main exists.
    let artifact = section
        .targets
        .get(&target_platform())
        .cloned()
        .or_else(|| section.artifact.clone());
    let Some(artifact) = artifact else {
        return RoutingError::Artifact(format!(
            "MissingArtifact: no rscode.native.artifact and no targets entry for {}",
            target_platform()
        ))
        .route_or_error(has_js_main);
    };
    match tier {
        NativeTier::Wasm => {
            if !artifact_exists(&artifact) {
                return RoutingError::Artifact(format!("MissingArtifact: {artifact}"))
                    .route_or_error(has_js_main);
            }
            Ok(Routing::WasmComponent {
                artifact,
                capabilities: section.capabilities.clone(),
            })
        }
        NativeTier::Native => {
            // D4: the gate decides before the artifact is touched (task 35).
            let grant = trust_gate.decide(extension_id, publisher);
            if let Err(denied) = grant {
                return RoutingError::from(denied).route_or_error(has_js_main);
            }
            if !artifact_exists(&artifact) {
                return RoutingError::Artifact(format!("MissingArtifact: {artifact}"))
                    .route_or_error(has_js_main);
            }
            Ok(Routing::NativeCdylib { artifact })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn gate_granting(ids: &[&str]) -> TrustGate {
        TrustGate {
            trusted_publishers: Vec::new(),
            trusted_extension_ids: ids.iter().map(|id| id.to_string()).collect(),
        }
    }

    const ID: &str = "pub.ext";
    const PUBLISHER: &str = "pub";

    fn section(tier: Option<NativeTier>, artifact: Option<&str>, targets: &[(&str, &str)], capabilities: &[&str]) -> RscodeSection {
        RscodeSection {
            tier,
            artifact: artifact.map(str::to_owned),
            targets: targets.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            capabilities: capabilities.iter().map(|c| c.to_string()).collect(),
        }
    }

    #[test]
    fn parses_absent_present_and_unknown_fields() {
        assert_eq!(RscodeSection::parse(&json!({ "main": "./out.js" })).unwrap(), None);
        let parsed = RscodeSection::parse(&json!({
            "rscode": {
                "version": 1,
                "native": { "tier": "wasm", "artifact": "./native/ext.wasm", "targets": { "darwin-arm64": "./native/ext.dylib" } },
                "capabilities": ["webview"],
                "aFieldThisHostDoesNotKnow": { "anything": true }
            }
        }))
        .unwrap()
        .unwrap();
        assert_eq!(parsed.tier, Some(NativeTier::Wasm));
        assert_eq!(parsed.artifact.as_deref(), Some("./native/ext.wasm"));
        assert_eq!(parsed.targets["darwin-arm64"], "./native/ext.dylib");
        assert_eq!(parsed.capabilities, ["webview"]);
    }

    #[test]
    fn parse_names_malformed_known_fields() {
        let version = RscodeSection::parse(&json!({ "rscode": { "version": 2 } })).unwrap_err();
        assert!(matches!(version, RoutingError::Manifest(d) if d.contains("version")));
        let tier = RscodeSection::parse(&json!({ "rscode": { "version": 1, "native": { "tier": "jvm" } } })).unwrap_err();
        assert!(matches!(tier, RoutingError::Manifest(d) if d.contains("tier")));
        let caps = RscodeSection::parse(&json!({ "rscode": { "version": 1, "capabilities": "webview" } })).unwrap_err();
        assert!(matches!(caps, RoutingError::Manifest(d) if d.contains("capabilities")));
    }

    #[test]
    fn bun_ignores_the_section_and_runs_the_js_main() {
        let granted = gate_granting(&[ID]);
        let wasm = section(Some(NativeTier::Wasm), Some("./native/ext.wasm"), &[], &[]);
        assert_eq!(
            route(HostKind::Bun, Some(&wasm), true, ID, PUBLISHER, &granted, |_| false).unwrap(),
            Routing::JsMain
        );
        // Even a native tier with no JS main: Bun does not route native artifacts at all —
        // upstream's host errors on the missing main exactly as it does for any JS-less
        // extension; the table's Bun row is the JS route, full stop.
        let native = section(Some(NativeTier::Native), Some("./native/ext.dylib"), &[], &[]);
        assert_eq!(
            route(HostKind::Bun, Some(&native), false, ID, PUBLISHER, &granted, |_| true).unwrap(),
            Routing::JsMain
        );
    }

    #[test]
    fn rust_without_a_native_section_runs_the_js_main_on_quickjs() {
        let granted = gate_granting(&[]);
        assert_eq!(
            route(HostKind::Rust, None, true, ID, PUBLISHER, &granted, |_| false).unwrap(),
            Routing::JsMain
        );
    }

    #[test]
    fn wasm_tier_routes_the_component_with_its_capabilities() {
        let granted = gate_granting(&[]);
        let wasm = section(
            Some(NativeTier::Wasm),
            Some("./native/ext.wasm"),
            &[],
            &["workspace.fs.read", "webview"],
        );
        assert_eq!(
            route(HostKind::Rust, Some(&wasm), true, ID, PUBLISHER, &granted, |_| true).unwrap(),
            Routing::WasmComponent {
                artifact: "./native/ext.wasm".into(),
                capabilities: vec!["workspace.fs.read".into(), "webview".into()],
            }
        );
    }

    #[test]
    fn missing_wasm_artifact_falls_back_to_js_main_or_errors() {
        let granted = gate_granting(&[]);
        let wasm = section(Some(NativeTier::Wasm), Some("./native/ext.wasm"), &[], &[]);
        // Hybrid: the JS main keeps VS Code parity (FR-023).
        assert_eq!(
            route(HostKind::Rust, Some(&wasm), true, ID, PUBLISHER, &granted, |_| false).unwrap(),
            Routing::JsMain
        );
        // Native-only: the named error is the activation error.
        let error = route(HostKind::Rust, Some(&wasm), false, ID, PUBLISHER, &granted, |_| false).unwrap_err();
        assert!(matches!(&error, RoutingError::Artifact(d) if d.starts_with("MissingArtifact")));
        assert!(error.to_string().starts_with("MissingArtifact"));
    }

    #[test]
    fn native_tier_trusted_routes_the_target_matched_cdylib() {
        let granted = gate_granting(&[ID]);
        let platform = target_platform();
        let native = section(
            Some(NativeTier::Native),
            None,
            &[(platform.as_str(), "./native/ext.dylib"), ("plan9-x64", "./native/ext.dll")],
            &[],
        );
        let routed = route(HostKind::Rust, Some(&native), true, ID, PUBLISHER, &granted, |a| a == "./native/ext.dylib").unwrap();
        assert_eq!(routed, Routing::NativeCdylib { artifact: "./native/ext.dylib".into() });
    }

    #[test]
    fn the_platform_target_wins_over_the_shared_artifact() {
        let granted = gate_granting(&[ID]);
        let platform = target_platform();
        // Both a shared `artifact` and a matching `targets[targetPlatform()]` are present: the
        // platform entry is the contract's first choice, the shared path only its fallback.
        let native = section(Some(NativeTier::Native), Some("./native/shared.dylib"), &[(platform.as_str(), "./native/ext.dylib")], &[]);
        let routed = route(HostKind::Rust, Some(&native), true, ID, PUBLISHER, &granted, |_| true).unwrap();
        assert_eq!(routed, Routing::NativeCdylib { artifact: "./native/ext.dylib".into() });
    }

    #[test]
    fn a_capabilities_only_section_keeps_the_js_route() {
        let granted = gate_granting(&[ID]);
        // No `rscode.native` at all (only `capabilities`): the JS main stays in charge, no tier error.
        let capabilities_only = RscodeSection { tier: None, artifact: None, targets: Default::default(), capabilities: vec!["webview".into()] };
        assert_eq!(
            route(HostKind::Rust, Some(&capabilities_only), true, ID, PUBLISHER, &granted, |_| true).unwrap(),
            Routing::JsMain
        );
    }

    #[test]
    fn a_native_block_without_a_tier_is_a_manifest_error() {
        // A `native` block that omits `tier` is malformed and rejected at parse time (no fallback).
        let error = RscodeSection::parse(&json!({
            "rscode": { "version": 1, "native": { "artifact": "./native/ext.dylib" } }
        }))
        .unwrap_err();
        assert!(matches!(error, RoutingError::Manifest(d) if d.contains("tier")));
    }

    #[test]
    fn native_tier_untrusted_falls_back_or_errors_with_the_named_gate_error() {
        let denied_gate = gate_granting(&[]);
        let native = section(Some(NativeTier::Native), Some("./native/ext.dylib"), &[], &[]);
        // Hybrid: untrusted native degrades to the JS main (§9.2, D4).
        assert_eq!(
            route(HostKind::Rust, Some(&native), true, ID, PUBLISHER, &denied_gate, |_| true).unwrap(),
            Routing::JsMain
        );
        // Native-only: the named D4 error.
        let error = route(HostKind::Rust, Some(&native), false, ID, PUBLISHER, &denied_gate, |_| true).unwrap_err();
        assert!(matches!(error, RoutingError::NativeTierNotTrusted(_)));
        assert!(error.to_string().starts_with("NativeTierNotTrusted"));
    }

    #[test]
    fn native_tier_without_a_target_entry_is_a_named_artifact_error() {
        let granted = gate_granting(&[ID]);
        let native = section(Some(NativeTier::Native), None, &[("plan9-x64", "./native/ext.dll")], &[]);
        let error = route(HostKind::Rust, Some(&native), false, ID, PUBLISHER, &granted, |_| true).unwrap_err();
        assert!(matches!(&error, RoutingError::Artifact(d) if d.contains("no targets entry")));
        // With a JS main the same shape degrades.
        assert_eq!(
            route(HostKind::Rust, Some(&native), true, ID, PUBLISHER, &granted, |_| true).unwrap(),
            Routing::JsMain
        );
    }

    #[test]
    fn a_tierless_section_routes_to_js() {
        // `route` sees a manifest the parser already validated: a section without a tier has no
        // `rscode.native`, so the JS main runs (a `native` block missing its tier never reaches here —
        // `parse` rejects it).
        let granted = gate_granting(&[ID]);
        let tierless = section(None, Some("./native/ext.wasm"), &[], &[]);
        assert_eq!(
            route(HostKind::Rust, Some(&tierless), true, ID, PUBLISHER, &granted, |_| true).unwrap(),
            Routing::JsMain
        );
    }

    #[test]
    fn loader_errors_fold_into_the_named_artifact_family() {
        // The build lock's mismatch is a routing-row outcome (§9.2: incompatible artifact →
        // named error + fallback), surfaced with the loader's own name.
        let mismatch = NativeLoadError::BuildMismatch(exthost_native::loader::NativeBuildMismatch {
            extension_id: ID.into(),
            expected: "a".repeat(64),
            found: "b".repeat(64),
        });
        let error = RoutingError::from(mismatch);
        assert!(matches!(&error, RoutingError::Artifact(d) if d.contains("NativeBuildMismatch")));
        assert_eq!(
            error.route_or_error(true).unwrap(),
            Routing::JsMain,
            "the loader's fallback contract is the table's fallback contract"
        );
    }
}

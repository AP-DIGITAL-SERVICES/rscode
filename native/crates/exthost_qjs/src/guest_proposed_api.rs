//! The guest half of upstream's proposed-API gating (`extensions.ts:339` `checkProposedApiEnabled`),
//! applied at `require('vscode')`-facade construction (task 18). The parent's `proposed_api.rs` computes the
//! per-extension allowlist (`enabledApiProposals`) from the manifest and environment; this module mirrors the
//! runtime check — and the exact error text upstream throws — so a guest using a proposal it never declared
//! fails with the same message the real extension host produces.
//!
//! The check is pure (no engine state): the facade passes the requiring extension's id and its allowlist, both
//! stamped into the runtime by `activate_module` while the synchronous CJS `require` runs (the probe in
//! `port/notes.md` showed llrt's resolve hook never sees the requiring file — `parentURL` is `eval_script` —
//! so the activating extension owns the slot for its own activation).

/// `extensions.ts:332` `isProposedApiEnabled`: a proposal is usable exactly when the extension's resolved
/// `enabledApiProposals` names it.
pub fn is_proposed_api_enabled(enabled_api_proposals: &[String], proposal: &str) -> bool {
    enabled_api_proposals.iter().any(|p| p == proposal)
}

/// `extensions.ts:339` `checkProposedApiEnabled`: nothing when the proposal is allowed, otherwise the exact
/// upstream `Error` message — the id is the display id (`identifier.value`). Upstream interpolates
/// `enabledApiProposals?.join(', ') ?? '[]'`: a present-but-empty allowlist joins to the empty string; the
/// `'[]'` fallback appears only when the property is absent. The guest always has a resolved (possibly empty)
/// list from the parent, so it reproduces the empty-string branch.
pub fn check_proposed_api_enabled(
    extension_id: &str,
    enabled_api_proposals: Option<&[String]>,
    proposal: &str,
) -> Result<(), String> {
    if is_proposed_api_enabled(enabled_api_proposals.unwrap_or(&[]), proposal) {
        return Ok(());
    }
    // `enabledApiProposals?.join(', ') ?? '[]'`: `None` renders as `[]`, `Some([])` as the empty string.
    let declared = enabled_api_proposals
        .map(|proposals| proposals.join(", "))
        .unwrap_or_else(|| "[]".to_string());
    Err(format!(
        "Extension '{extension_id}' CANNOT use API proposal: {proposal}.\nIts package.json#enabledApiProposals-property declares: {declared} but NOT {proposal}.\n The missing proposal MUST be added and you must start in extension development mode or use the following command line switch: --enable-proposed-api {extension_id}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The allowlisted proposal passes; an undeclared one fails with upstream's exact message (the wording a
    /// real extension sees, so a guest bug report reads identically to the upstream host's).
    #[test]
    fn gates_exactly_like_upstream() {
        let allowlist = vec!["terminalRemoteResolver".to_string()];
        assert!(
            check_proposed_api_enabled("acme.one", Some(&allowlist), "terminalRemoteResolver")
                .is_ok()
        );

        let err =
            check_proposed_api_enabled("acme.one", Some(&allowlist), "authIssuers").unwrap_err();
        assert_eq!(
            err,
            "Extension 'acme.one' CANNOT use API proposal: authIssuers.\nIts package.json#enabledApiProposals-property declares: terminalRemoteResolver but NOT authIssuers.\n The missing proposal MUST be added and you must start in extension development mode or use the following command line switch: --enable-proposed-api acme.one"
        );

        // A present-but-empty allowlist joins to the empty string (`[].join(', ')`), matching upstream's
        // `enabledApiProposals?.join(', ')` branch when the property exists but declares nothing.
        let err = check_proposed_api_enabled("acme.two", Some(&[]), "authLearnMore").unwrap_err();
        assert!(err.contains("declares:  but NOT authLearnMore"), "{err}");
        assert!(
            err.starts_with("Extension 'acme.two' CANNOT use API proposal: authLearnMore.\n"),
            "{err}"
        );

        // No `enabledApiProposals` property at all renders as `[]` (upstream's `?? '[]'` fallback).
        let err = check_proposed_api_enabled("acme.three", None, "resolvers").unwrap_err();
        assert!(err.contains("declares: [] but NOT resolvers"), "{err}");
    }
}

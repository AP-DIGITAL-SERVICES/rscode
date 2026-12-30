//! platform/browserView/common/browserViewUri.ts: the `vscode-browser` scheme of a browser editor's resource.

/// `Schemas.vscodeBrowser`.
pub const SCHEME: &str = "vscode-browser";

/// `BrowserViewUri.forId`: `vscode-browser:///<id>`, the `/<id>` a path, as webview-panel paths are.
pub fn for_id(id: &str) -> String {
    format!("{SCHEME}:/{id}")
}

/// `BrowserViewUri.parse`: the id of a `vscode-browser` path, without its leading slash; none of another scheme or
/// without an id.
pub fn parse(resource: &str) -> Option<String> {
    let path = resource.strip_prefix(&format!("{SCHEME}:"))?;
    let id = path.strip_prefix('/').unwrap_or(path);
    if id.is_empty() { None } else { Some(id.to_string()) }
}

/// `BrowserViewUri.getId`.
pub fn get_id(resource: &str) -> Option<String> {
    parse(resource)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn for_id_and_parse_round_trip() {
        let id = "c7b9a2f0-0d1e-4a3b-8c5d-6e7f8a9b0c1d";
        assert_eq!(for_id(id), "vscode-browser:/c7b9a2f0-0d1e-4a3b-8c5d-6e7f8a9b0c1d");
        assert_eq!(parse(&for_id(id)), Some(id.to_string()));
        assert_eq!(get_id(&for_id(id)), Some(id.to_string()));
    }

    #[test]
    fn parse_rejects_other_schemes_and_empty_ids() {
        assert_eq!(parse("file:/c7b9a2f0"), None);
        assert_eq!(parse("webview-panel:/c7b9a2f0"), None);
        assert_eq!(parse("vscode-browser:/"), None);
        assert_eq!(parse("vscode-browser:"), None);
        assert_eq!(get_id("vscode-browser:/"), None);
    }

    #[test]
    fn parse_accepts_a_path_without_leading_slash() {
        // browserViewUri.ts `parse`: the slash is stripped when present, not required.
        assert_eq!(parse("vscode-browser:abc"), Some("abc".into()));
    }
}

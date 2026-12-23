//! The D4 trust gate for native `cdylib` guests (design §8.3, FR-016, NFR-008).
//!
//! A native guest runs its own machine code in the host process — there is no sandbox — so the
//! tier is opt-in: the loader refuses the `dlopen` unless the extension's publisher is in the
//! product's `trustedNativeExtensionPublishers` allowlist or the extension id is in the user's
//! `rscode.trustedNativeExtensions` setting (a restart-required setting, so a granted trust can
//! never be flipped under a running host). The refusal is the named error [`NativeTierNotTrusted`]
//! and every decision is recorded in the Window log by the loader.

use std::fmt;

/// The named refusal when an extension reaches for the native tier without a trust grant.
/// Displayed exactly as `NativeTierNotTrusted(<extension-id>)` so the routing table (task 39)
/// can match on the string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeTierNotTrusted(pub String);

impl fmt::Display for NativeTierNotTrusted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NativeTierNotTrusted({})", self.0)
    }
}

impl std::error::Error for NativeTierNotTrusted {}

/// Which grant admitted the extension, for the Window-log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustGrant {
    /// The publisher is in the product's `trustedNativeExtensionPublishers` allowlist.
    PublisherAllowlist,
    /// The extension id is in the user's `rscode.trustedNativeExtensions` setting.
    UserSetting,
}

impl TrustGrant {
    /// The Window-log wording for the grant source.
    pub fn source(self) -> &'static str {
        match self {
            TrustGrant::PublisherAllowlist => "publisher allowlist",
            TrustGrant::UserSetting => "user setting",
        }
    }
}

/// The trust decision inputs. Both lists are injected by the host: the publisher allowlist is
/// read once from `port/product.json`, the per-id list from the user's settings at startup.
#[derive(Debug, Clone, Default)]
pub struct TrustGate {
    /// Publishers trusted to ship native code, from `trustedNativeExtensionPublishers`.
    pub trusted_publishers: Vec<String>,
    /// Extension ids trusted individually, from `rscode.trustedNativeExtensions`.
    pub trusted_extension_ids: Vec<String>,
}

impl TrustGate {
    /// Decide whether `extension_id` (of `publisher`) may load a native artifact.
    pub fn decide(&self, extension_id: &str, publisher: &str) -> Result<TrustGrant, NativeTierNotTrusted> {
        if self.trusted_publishers.iter().any(|p| p == publisher) {
            return Ok(TrustGrant::PublisherAllowlist);
        }
        if self.trusted_extension_ids.iter().any(|id| id == extension_id) {
            return Ok(TrustGrant::UserSetting);
        }
        Err(NativeTierNotTrusted(extension_id.to_owned()))
    }
}

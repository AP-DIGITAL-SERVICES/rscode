//! The one-trait surface an extension implements, and the `register!` macro that turns it into
//! the tier's entry point (design §8.3).

/// The result of `activate`. `Ok(())` activates; `Err(message)` reports the extension's own
/// activation failure — the WIT `error` variant for a WASM guest, a non-zero status for a native
/// one — and the host logs it exactly as it logs a JS extension's activation exception.
pub type ActivationResult = Result<(), String>;

/// One extension, one implementation, both tiers. `activate` runs when the host activates the
/// extension; `deactivate` runs on host shutdown. The default `deactivate` is a no-op because
/// most extensions have nothing to tear down beyond what the host reclaims. `Default` is
/// required: both tiers construct the extension through it at activation time.
pub trait Extension: Default {
    /// Called when the host activates the extension.
    fn activate(&mut self) -> ActivationResult;

    /// Called when the host deactivates the extension (host shutdown). Default: no-op.
    fn deactivate(&mut self) {}
}

/// Register the extension's entry point for the target being built.
///
/// - **`wasm32`**: expands to the WIT component `export!`, wiring `activate`/`deactivate` to the
///   world's exports through `vscode_wit`'s generated bindings.
/// - **native**: expands to the `rscode_extension_v1` descriptor getter of design §8.3, a
///   `#[unsafe(no_mangle)] extern "C"` function returning the descriptor the host's loader
///   resolves. The crate keeps `#![forbid(unsafe_code)]`: the macro's expansion is the one place
///   an `unsafe` attribute appears, and it is inside the generated code, not the author's.
///
/// ```
/// use rscode_sdk::{register, ActivationResult, Extension};
///
/// #[derive(Default)]
/// struct Hello;
/// impl Extension for Hello {
///     fn activate(&mut self) -> ActivationResult { Ok(()) }
/// }
/// register!(Hello);
/// ```
#[macro_export]
macro_rules! register {
    ($extension:ident) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            pub struct __RscodeSdkComponent;

            type __RscodeSdkError = $crate::vscode_wit::generated::rscode::vscode::types::Error;

            impl $crate::vscode_wit::generated::Guest for __RscodeSdkComponent {
                fn activate() -> Result<(), __RscodeSdkError> {
                    let mut extension = <$extension>::default();
                    match $crate::extension::Extension::activate(&mut extension) {
                        Ok(()) => Ok(()),
                        // An application error (the extension's own activate failed) is `Other`, not
                        // `NotImplemented` — the latter means the host does not serve the API.
                        Err(message) => Err($crate::vscode_wit::generated::rscode::vscode::types::Error::Other(message)),
                    }
                }

                fn deactivate() {
                    let mut extension = <$extension>::default();
                    $crate::extension::Extension::deactivate(&mut extension);
                }
            }

            // The WIT world exports `events` and `providers` interfaces; the host treats every
            // event function as optional, so the SDK wires no-op defaults. A future SDK revision
            // will surface these as `Extension` trait methods; until then the guest is simply not
            // subscribed, which is what the GOVERNANCE.md contract allows.
            impl $crate::vscode_wit::generated::exports::rscode::vscode::events::Guest for __RscodeSdkComponent {
                fn on_command(
                    name: String,
                    _args: Vec<String>,
                ) -> Result<String, __RscodeSdkError> {
                    Err($crate::vscode_wit::generated::rscode::vscode::types::Error::NotImplemented(name))
                }
                fn on_did_open_text_document(
                    _doc: &$crate::vscode_wit::generated::rscode::vscode::documents::TextDocument,
                ) {
                }
                fn on_did_change_text_document(
                    _doc: &$crate::vscode_wit::generated::rscode::vscode::documents::TextDocument,
                    _ranges: Vec<$crate::vscode_wit::generated::rscode::vscode::types::Range>,
                ) {
                }
                fn on_did_close_text_document(
                    _doc: &$crate::vscode_wit::generated::rscode::vscode::documents::TextDocument,
                ) {
                }
                fn on_did_save_text_document(
                    _doc: &$crate::vscode_wit::generated::rscode::vscode::documents::TextDocument,
                ) {
                }
                fn on_did_change_active_text_editor(
                    _uri: Option<String>,
                ) {
                }
                fn on_did_change_configuration(_section: String) {
                }
                fn on_webview_message(
                    _panel: &$crate::vscode_wit::generated::rscode::vscode::webviews::WebviewPanel,
                    _message: String,
                ) {
                }
                fn on_webview_dispose(
                    _panel: &$crate::vscode_wit::generated::rscode::vscode::webviews::WebviewPanel,
                ) {
                }
            }

            impl $crate::vscode_wit::generated::exports::rscode::vscode::providers::Guest for __RscodeSdkComponent {
                fn provide_completion_items(
                    _doc: &$crate::vscode_wit::generated::rscode::vscode::documents::TextDocument,
                    _position: $crate::vscode_wit::generated::rscode::vscode::types::Position,
                ) -> Result<Vec<$crate::vscode_wit::generated::rscode::vscode::types::CompletionItem>, __RscodeSdkError> {
                    Err($crate::vscode_wit::generated::rscode::vscode::types::Error::NotImplemented("completion".into()))
                }
                fn provide_hover(
                    _doc: &$crate::vscode_wit::generated::rscode::vscode::documents::TextDocument,
                    _position: $crate::vscode_wit::generated::rscode::vscode::types::Position,
                ) -> Result<Option<$crate::vscode_wit::generated::rscode::vscode::types::HoverContent>, __RscodeSdkError> {
                    Err($crate::vscode_wit::generated::rscode::vscode::types::Error::NotImplemented("hover".into()))
                }
                fn provide_definition(
                    _doc: &$crate::vscode_wit::generated::rscode::vscode::documents::TextDocument,
                    _position: $crate::vscode_wit::generated::rscode::vscode::types::Position,
                ) -> Result<Vec<$crate::vscode_wit::generated::rscode::vscode::types::Location>, __RscodeSdkError> {
                    Err($crate::vscode_wit::generated::rscode::vscode::types::Error::NotImplemented("definition".into()))
                }
            }

            $crate::vscode_wit::generated::export!(__RscodeSdkComponent);
        };

        #[cfg(not(target_arch = "wasm32"))]
        const _: () = {
            $crate::native::export_native_descriptor!(<$extension>::default);
        };
    };
}

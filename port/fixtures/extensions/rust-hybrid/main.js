// The VS Code half of the SC-005 hybrid: a plain JS main contributing the same command the
// `rscode.native` WASM artifact serves under RSCode's Rust host. VS Code ignores the unknown
// top-level `rscode` manifest section (D5); RSCode's Bun host does too (routing §9.2 row 1).
const vscode = require('vscode');

exports.activate = function (context) {
    context.subscriptions.push(
        vscode.commands.registerCommand('rscode-fixtures.rust-hybrid.hello', function () {
            vscode.window.showInformationMessage('rust-hybrid hello from the JS main');
        }),
    );
};

exports.deactivate = function () {};

#[test]
fn scratch_import_star_gets_namespaces() {
    let dir = std::env::temp_dir().join(format!("qjs-scratch3-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("entry.js"),
        "function __importStar(mod) {\n\
         \x20 var result = {};\n\
         \x20 if (mod != null) for (var k in mod) if (Object.hasOwnProperty.call(mod, k)) result[k] = mod[k];\n\
         \x20 result['default'] = mod;\n\
         \x20 return result;\n\
         }\n\
         const vscode = __importStar(require('vscode'));\n\
         exports.activate = function () {\n\
         \x20 globalThis.__ws = typeof vscode.workspace;\n\
         \x20 globalThis.__l10n = typeof vscode.l10n;\n\
         \x20 globalThis.__ti = typeof vscode.ThemeIcon;\n\
         };").unwrap();
    let mut engine = exthost_qjs::Engine::new("0.0.0-test");
    engine.activate_module("acme.scratch3", &dir.join("entry.js"), &dir.join("entry.js").parent().unwrap(), &[]).unwrap();
    engine.eval(
        "if (globalThis.__ws !== 'object') throw new Error('importStar workspace: ' + globalThis.__ws);\n\
         if (globalThis.__l10n !== 'object') throw new Error('importStar l10n: ' + globalThis.__l10n);\n\
         if (globalThis.__ti !== 'function') throw new Error('importStar ThemeIcon: ' + globalThis.__ti);"
    ).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

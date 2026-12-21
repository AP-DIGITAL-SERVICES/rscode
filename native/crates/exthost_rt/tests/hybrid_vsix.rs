//! SC-005 (rust-exthost task 40): one hybrid `.vsix` serves both editors. The fixture extension
//! (`port/fixtures/extensions/rust-hybrid`) carries a JS `main`, a `contributes.commands` entry
//! and an `rscode` section pointing at an in-package WASM component. This test packs it as a
//! `.vsix`, installs it through the untouched `extension_management.rs::UserExtensions::install_vsix`
//! path, and proves:
//!
//! - the scanned manifest exposes the same contributed command both runtimes serve;
//! - the Bun/Node row of the §9.2 table (what Microsoft VS Code effectively does — ignore the
//!   unknown `rscode` section, D5) routes to the JS main;
//! - the Rust host routes to the WASM component, and that artifact really activates through the
//!   `exthost_wasm` embedder.
//!
//! The VS Code side is NFR-005's manual pass, documented in the fixture's `VS-CODE-CHECKLIST.md`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use exthost::extension_management::UserExtensions;
use exthost::zip::write_stored;
use exthost_native::trust::TrustGate;
use exthost_rt::routing::{route, HostKind, RscodeSection, Routing};
use exthost_wasm::capability::CapabilitySet;
use exthost_wasm::embedder::{GuestBudget, HostServices, SpawnSink, WasmEngine, WasmGuest};

/// The on-disk fixture the test packs; the checklist a person follows in VS Code travels with it.
fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").join("port/fixtures/extensions/rust-hybrid")
}

/// The in-package WASM component: `activate` returns the `ok` discriminant of
/// `result<_, error>`, `deactivate` returns nothing — the minimal component shape the embedder's
/// own fixtures use (`exthost_wasm/src/embedder.rs::tests::test_component`, no imports), encoded
/// inline so the repository carries no binary artifact.
fn hybrid_component() -> Vec<u8> {
    use wasm_encoder::{
        Alias, CanonicalFunctionSection, Component, ComponentExportKind, ComponentExportSection,
        ComponentTypeSection, ComponentValType, ExportKind, Module, ModuleSection,
    };

    let mut module = Module::new();
    let mut types = wasm_encoder::TypeSection::new();
    types.ty().function([], [wasm_encoder::ValType::I32]);
    types.ty().function([], []);
    module.section(&types);
    let mut functions = wasm_encoder::FunctionSection::new();
    functions.function(0);
    functions.function(1);
    module.section(&functions);
    let mut exports = wasm_encoder::ExportSection::new();
    exports.export("activate", ExportKind::Func, 0);
    exports.export("deactivate", ExportKind::Func, 1);
    module.section(&exports);
    let mut code = wasm_encoder::CodeSection::new();
    code.function(&{
        let mut f = wasm_encoder::Function::new([]);
        f.instruction(&wasm_encoder::Instruction::I32Const(0));
        f.instruction(&wasm_encoder::Instruction::End);
        f
    });
    code.function(&{
        let mut f = wasm_encoder::Function::new([]);
        f.instruction(&wasm_encoder::Instruction::End);
        f
    });
    module.section(&code);

    let mut component = Component::new();
    component.section(&ModuleSection(&module));

    let mut core_instances = wasm_encoder::InstanceSection::new();
    core_instances.instantiate(0, std::iter::empty::<(&str, wasm_encoder::ModuleArg)>());
    component.section(&core_instances);

    let mut aliases = wasm_encoder::ComponentAliasSection::new();
    aliases.alias(Alias::CoreInstanceExport {
        instance: 0,
        kind: ExportKind::Func,
        name: "activate",
    });
    aliases.alias(Alias::CoreInstanceExport {
        instance: 0,
        kind: ExportKind::Func,
        name: "deactivate",
    });
    component.section(&aliases);

    // No imports: the `result<_, error>` defined type is 0, `activate`'s type 1, `deactivate`'s 2.
    let mut component_types = ComponentTypeSection::new();
    component_types.ty().defined_type().result(None, None);
    component_types
        .ty()
        .function()
        .params(std::iter::empty::<(&str, ComponentValType)>())
        .result(Some(ComponentValType::Type(0)));
    component_types
        .ty()
        .function()
        .params(std::iter::empty::<(&str, ComponentValType)>())
        .result(None);
    component.section(&component_types);

    let mut canonicals = CanonicalFunctionSection::new();
    canonicals.lift(0, 1, Vec::<wasm_encoder::CanonicalOption>::new());
    canonicals.lift(1, 2, Vec::<wasm_encoder::CanonicalOption>::new());
    component.section(&canonicals);

    let mut component_exports = ComponentExportSection::new();
    component_exports.export("activate", ComponentExportKind::Func, 0, None);
    component_exports.export("deactivate", ComponentExportKind::Func, 1, None);
    component.section(&component_exports);

    component.finish()
}

/// Pack the fixture as `install_vsix` expects it: every entry under an `extension/` prefix.
fn pack_vsix(dir: &Path) -> PathBuf {
    let fixture = fixture_dir();
    let manifest = std::fs::read(fixture.join("package.json")).unwrap();
    let main = std::fs::read(fixture.join("main.js")).unwrap();
    let component = hybrid_component();
    let vsix = dir.join("rust-hybrid-1.0.0.vsix");
    let archive = write_stored(&[
        ("extension.vsixmanifest", b"<xml/>".as_slice()),
        ("extension/package.json", &manifest),
        ("extension/main.js", &main),
        ("extension/native/hybrid.wasm", &component),
    ]);
    std::fs::write(&vsix, archive).unwrap();
    vsix
}

struct NoopSpawn;
impl SpawnSink for NoopSpawn {
    fn spawn(&self, _extension_id: &str, _program: &str, _args: &[String], _cwd: Option<&str>) -> std::io::Result<u32> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no spawn in this test"))
    }
    fn kill(&self, _pid: u32) -> std::io::Result<()> {
        Ok(())
    }
}

struct NoopServices;
impl HostServices for NoopServices {}

#[test]
fn one_vsix_installs_routes_and_activates_on_both_sides() {
    // The manual VS Code pass is recorded with the fixture (NFR-005).
    assert!(
        fixture_dir().join("VS-CODE-CHECKLIST.md").is_file(),
        "the VS Code checklist travels with the fixture"
    );

    let root = std::env::temp_dir().join(format!("exthost-rt-hybrid-vsix-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let extensions = UserExtensions::new(root.join("extensions"), "1.151.0");
    let installed = extensions.install_vsix(&pack_vsix(&root)).unwrap();
    assert_eq!(installed.id, "rscode-fixtures.rust-hybrid");

    // Both sides expose the same command, from the one manifest: the app surfaces
    // `contributes.commands` regardless of runtime, and the JS main registers the same id.
    let commands = installed.description["contributes"]["commands"].as_array().unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0]["command"], "rscode-fixtures.rust-hybrid.hello");
    let main_js = std::fs::read_to_string(installed.location.join("main.js")).unwrap();
    assert!(
        main_js.contains("rscode-fixtures.rust-hybrid.hello"),
        "the JS main registers the manifest's contributed command"
    );

    let section = RscodeSection::parse(&installed.description)
        .unwrap()
        .expect("the fixture declares the rscode section");
    let gate = TrustGate {
        trusted_publishers: Vec::new(),
        trusted_extension_ids: Vec::new(),
    };
    let publisher = installed.description["publisher"].as_str().unwrap();
    let artifact_exists = |relative: &str| installed.location.join(relative).is_file();

    // VS Code's row (§9.2: the Bun/Node host ignores the section) — the JS main runs.
    assert_eq!(
        route(HostKind::Bun, Some(&section), true, &installed.id, publisher, &gate, &artifact_exists),
        Ok(Routing::JsMain)
    );

    // RSCode's Rust host routes to the WASM component, and the artifact inside the installed
    // extension really activates through the embedder.
    let routed = route(HostKind::Rust, Some(&section), true, &installed.id, publisher, &gate, &artifact_exists).unwrap();
    let Routing::WasmComponent { artifact, capabilities } = routed else {
        panic!("the hybrid routes to its WASM component, got: {routed:?}");
    };
    assert_eq!(artifact, "./native/hybrid.wasm");
    assert!(capabilities.is_empty(), "the fixture declares no capabilities");

    let component = std::fs::read(installed.location.join(&artifact)).unwrap();
    let engine = WasmEngine::new().unwrap();
    let (guest, _handle) = WasmGuest::activate(
        &engine,
        &component,
        &installed.id,
        CapabilitySet::from_manifest(&capabilities).unwrap(),
        GuestBudget::default(),
        Arc::new(NoopSpawn),
        Arc::new(NoopServices),
    )
    .unwrap();
    guest.join_activation().unwrap();

    let _ = std::fs::remove_dir_all(&root);
}

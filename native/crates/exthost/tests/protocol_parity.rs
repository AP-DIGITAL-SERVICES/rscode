//! Byte-parity guard for the wire-protocol duplication of design §3.1 (rust-exthost): `frame.rs`, `rpc.rs`, and
//! `proxy_ids.rs` are copied verbatim into `exthost_rt/src/protocol/` so the parent `exthost` crate stays
//! structurally unchanged (C2), and this test makes drift between the two impossible to ship silently (FR-001).
//! The copies carry zero deviations — none of the three files references another module of either crate — so the
//! assertion is raw byte equality, no normalization. To fix a failure, edit the parent's file under `src/` and
//! copy it over `exthost_rt/src/protocol/`; never edit the child's copy.

use std::path::PathBuf;

fn parent_file(name: &str) -> Vec<u8> {
    std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src").join(name)).unwrap()
}

fn child_copy(name: &str) -> Vec<u8> {
    std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../exthost_rt/src/protocol").join(name)).unwrap()
}

/// One assertion per duplicated file so a drift report names its file without a normalization caveat.
fn assert_byte_identical(name: &str) {
    let parent = parent_file(name);
    let child = child_copy(name);
    if parent == child {
        return;
    }
    let offset = parent.iter().zip(child.iter()).position(|(a, b)| a != b);
    panic!(
        "{name} drifted: exthost/src/{name} is {} bytes, exthost_rt/src/protocol/{name} is {} bytes, first differing byte at {offset:?}; \
         edit native/crates/exthost/src/{name} and copy it over the child copy — never edit the copy",
        parent.len(),
        child.len()
    );
}

#[test]
fn protocol_parity_frame_rs_is_byte_identical() {
    assert_byte_identical("frame.rs");
}

#[test]
fn protocol_parity_rpc_rs_is_byte_identical() {
    assert_byte_identical("rpc.rs");
}

#[test]
fn protocol_parity_proxy_ids_rs_is_byte_identical() {
    assert_byte_identical("proxy_ids.rs");
}

/// The version lock of FR-025 spans both crates: the parent's spawn-time gate (`exthost::RUST_HOST_BUILD_ID`)
/// and the child binary's session gate (`exthost_rt::session::HOST_VERSION`, printed for `--build-id`) must name
/// the same build. The child is a separate crate, so this reads its constant the way the parity tests read its
/// protocol copies — the two gates can never drift apart silently.
#[test]
fn rust_runtime_build_id_matches_the_childs_host_version() {
    let session = std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../exthost_rt/src/session.rs")).unwrap();
    let declaration = format!("pub const HOST_VERSION: &str = {:?};", exthost::RUST_HOST_BUILD_ID);
    assert!(
        session.contains(&declaration),
        "exthost_rt/src/session.rs::HOST_VERSION drifted from exthost::RUST_HOST_BUILD_ID ({:?}); the spawn-time and session version gates must lock the same build — set both to the same value",
        exthost::RUST_HOST_BUILD_ID
    );
}

//! Wire protocol duplicated verbatim from the parent `exthost` crate (design §3.1, C2): the parent's
//! `cargo test -p exthost protocol_parity` asserts these copies stay byte-identical, so edit the parent's
//! `src/{frame,rpc,proxy_ids}.rs` and copy the file over — never edit a copy here directly.

pub mod frame;
pub mod proxy_ids;
pub mod rpc;

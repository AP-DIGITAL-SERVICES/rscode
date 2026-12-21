//! Extension-host runtime process: wire protocol, handshake, activation orchestration, UTF-16 document mirror, and supervision glue (design §3.2).

pub mod activation;
pub mod cancel;
pub mod client;
pub mod console;
pub mod documents;
pub mod guest;
pub mod io;
pub mod protocol;
pub mod reaper;
pub mod registry;
pub mod routing;
pub mod session;
pub mod spawn_registry;
pub mod supervision;

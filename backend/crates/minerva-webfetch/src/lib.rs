//! The isolated link fetcher: [`fetch`] gets a URL from the public web
//! only, [`service`] serves it over gRPC and reads what comes back. The
//! binary in `main.rs` runs the server.

pub mod fetch;
pub mod service;

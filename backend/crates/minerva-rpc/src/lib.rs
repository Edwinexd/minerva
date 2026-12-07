//! In-process and remote client impls for the embedder and reranker
//! model servers, plus tonic-generated gRPC bindings.
//!
//! The traits + protocol-neutral result types live in
//! `minerva_core::rpc`; this crate provides the actual transports.
//!
//! - [`embedder::RemoteEmbedderClient`]: tonic gRPC client. Wired up
//!   when `MINERVA_EMBEDDER_URL` is set on the api/worker/scheduler.
//! - [`webfetch::WebFetchClient`]: client of the isolated
//!   `minerva-webfetch` service, which fetches and reads linked
//!   documents. Wired up when `MINERVA_WEBFETCH_URL` is set on the api.
//! - [`proto::embedder`]: generated client + server types from
//!   `proto/embedder.proto`. The minerva-embedder binary imports the
//!   server half; this crate's `RemoteEmbedderClient` uses the client
//!   half. See `docs/ARCHITECTURE.md` for the full plan.
//!
//! The in-process `LocalEmbedderClient` / `LocalRerankerClient` live in
//! the sibling `minerva-rpc-local` crate so depending on the remote
//! clients here never drags in the heavy model engine.

pub mod embedder;
pub mod reranker;
pub mod webfetch;

pub use embedder::RemoteEmbedderClient;
pub use reranker::RemoteRerankerClient;
pub use webfetch::WebFetchClient;

// Re-export the trait + result types for convenience so consumers can
// `use minerva_rpc::EmbedderClient` instead of reaching into core.
pub use minerva_core::rpc::{
    BenchmarkError, EmbedBenchmarkResult, EmbedderClient, RerankBenchmarkResult, RerankerClient,
};

/// tonic-generated client + server types. One module per `.proto` file
/// to match the package paths declared inside them. Consumers
/// (binaries / clients) import only the half they need.
///
/// `result_large_err` is allowed module-wide: every generated method
/// returns `Result<_, tonic::Status>`, and `Status` is 176 bytes against
/// clippy's 128-byte threshold (the lint started firing on this code in
/// clippy 1.98). The signature comes from tonic's codegen, so boxing the
/// error is not ours to do.
#[allow(clippy::result_large_err)]
pub mod proto {
    pub mod embedder {
        // Mirrors `package minerva.embedder.v1;` in embedder.proto.
        tonic::include_proto!("minerva.embedder.v1");
    }
    pub mod reranker {
        // Mirrors `package minerva.reranker.v1;` in reranker.proto.
        tonic::include_proto!("minerva.reranker.v1");
    }
    pub mod webfetch {
        // Mirrors `package minerva.webfetch.v1;` in webfetch.proto.
        tonic::include_proto!("minerva.webfetch.v1");
    }
}

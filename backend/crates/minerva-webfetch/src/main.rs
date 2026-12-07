//! Standalone gRPC server fetching documents users link to.
//!
//! The api hands it a URL (an external course syllabus) and stores what
//! comes back. Its pod holds no database URL, no secrets and no service
//! account token, and its NetworkPolicy lets it reach DNS and public
//! ports 80/443 only, so a link cannot be used to reach anything inside
//! the cluster or on the node.

use minerva_rpc::proto::webfetch::web_fetch_server::WebFetchServer;
use minerva_rpc::webfetch::MAX_MESSAGE_BYTES;
use minerva_webfetch::service::{Settings, WebFetchService};
use tonic::transport::Server;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .json()
        .init();

    minerva_metrics::init("minerva-webfetch");
    minerva_metrics::spawn_memprobe("minerva-webfetch");

    let env = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
    let port: u16 = env("MINERVA_WEBFETCH_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(50053);
    let host = env("MINERVA_WEBFETCH_HOST").unwrap_or_else(|| "0.0.0.0".to_string());
    let addr = format!("{host}:{port}").parse()?;
    let settings = Settings {
        max_bytes: env("MINERVA_WEBFETCH_MAX_BYTES")
            .and_then(|s| s.parse().ok())
            .unwrap_or(64 * 1024 * 1024),
        concurrency: env("MINERVA_WEBFETCH_CONCURRENCY")
            .and_then(|s| s.parse().ok())
            .unwrap_or(4),
        refuse_hosts: env("MINERVA_WEBFETCH_REFUSE_HOSTS")
            .map(|s| {
                s.split(',')
                    .map(|h| h.trim().to_string())
                    .filter(|h| !h.is_empty())
                    .collect()
            })
            .unwrap_or_default(),
    };
    tracing::info!(
        "minerva-webfetch listening on {addr} (max {} bytes, {} at once, refusing {:?})",
        settings.max_bytes,
        settings.concurrency,
        settings.refuse_hosts
    );

    Server::builder()
        .add_service(
            WebFetchServer::new(WebFetchService::new(settings))
                .max_encoding_message_size(MAX_MESSAGE_BYTES)
                .max_decoding_message_size(64 * 1024),
        )
        .serve_with_shutdown(addr, minerva_metrics::shutdown_signal("minerva-webfetch"))
        .await?;
    Ok(())
}

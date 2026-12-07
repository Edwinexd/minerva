//! Client of the isolated `minerva-webfetch` service.
//!
//! The api never fetches or parses a linked document itself: it hands the
//! URL to that pod, which has no credentials and reaches only the public
//! web, and gets back the bytes to store and their text.

use tonic::transport::{Channel, Endpoint};

use crate::proto::webfetch::{
    fetch_response, web_fetch_client::WebFetchClient as ProtoClient, FetchRequest, Reason,
};

pub use crate::proto::webfetch::Document;

/// Generous enough for the service's own timeouts (the fetch, then
/// parsing) to fire first.
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(90);

/// Largest gRPC message: the stored body plus its text, for an upload-
/// sized document.
pub const MAX_MESSAGE_BYTES: usize = 256 * 1024 * 1024;

/// Why a fetch gave no document.
#[derive(Debug, PartialEq)]
pub enum FetchFailure {
    /// What the service refused or could not do, with the remote HTTP
    /// status for [`Reason::HttpStatus`].
    Refused(Reason, u32),
    /// The service itself could not be reached or failed.
    Service(String),
}

#[derive(Clone)]
pub struct WebFetchClient {
    inner: ProtoClient<Channel>,
}

impl WebFetchClient {
    pub fn connect(url: &str) -> Result<Self, String> {
        let endpoint = Endpoint::from_shared(url.to_string())
            .map_err(|e| format!("invalid webfetch url {url}: {e}"))?
            .connect_timeout(std::time::Duration::from_secs(10));
        Ok(Self {
            inner: ProtoClient::new(endpoint.connect_lazy())
                .max_decoding_message_size(MAX_MESSAGE_BYTES)
                .max_encoding_message_size(64 * 1024),
        })
    }

    pub async fn fetch(&self, url: &str, max_bytes: u64) -> Result<Document, FetchFailure> {
        let mut client = self.inner.clone();
        let request = FetchRequest {
            url: url.to_string(),
            max_bytes,
        };
        let response = tokio::time::timeout(DEADLINE, client.fetch(request))
            .await
            .map_err(|_| FetchFailure::Service("webfetch RPC timed out".into()))?
            .map_err(|s| FetchFailure::Service(format!("webfetch RPC failed: {s}")))?
            .into_inner();
        match response.result {
            Some(fetch_response::Result::Document(d)) => Ok(d),
            Some(fetch_response::Result::Failure(f)) => {
                Err(FetchFailure::Refused(f.reason(), f.http_status))
            }
            None => Err(FetchFailure::Service("empty webfetch response".into())),
        }
    }
}

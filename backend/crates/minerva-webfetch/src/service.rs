//! The `WebFetch` gRPC service: fetch a linked document and read it.
//!
//! Everything about the content happens here, not in the api: typing the
//! body, decoding its charset, parsing HTML and running the PDF reader.
//! Requests run a few at a time under an overall deadline, so a slow or
//! hostile site holds one slot for a bounded time.

use std::sync::Arc;
use std::time::{Duration, Instant};

use minerva_extract::{html, pdf};
use minerva_rpc::proto::webfetch::{
    fetch_response, web_fetch_server::WebFetch, Document, Failure, FetchRequest, FetchResponse,
    Reason,
};
use tokio::sync::Semaphore;
use tonic::{Request, Response, Status};

use crate::fetch::{self, FetchError};

const USER_AGENT: &str = "minerva-syllabus/1.0 (+https://minerva.dsv.su.se)";
const ACCEPT: &str = "application/pdf, text/html;q=0.9, text/plain;q=0.8";

/// Fetch and parse together; the fetch alone has its own shorter timeout.
const DEADLINE: Duration = Duration::from_secs(60);

pub struct Settings {
    /// Ceiling on a body, whatever the caller asks for.
    pub max_bytes: u64,
    /// Requests served at once; the rest wait for a slot.
    pub concurrency: usize,
    /// Hosts never fetched: Minerva's own, whose address is public but
    /// answers on ports the firewall hides from outside.
    pub refuse_hosts: Vec<String>,
}

pub struct WebFetchService {
    settings: Arc<Settings>,
    slots: Arc<Semaphore>,
}

impl WebFetchService {
    pub fn new(settings: Settings) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(settings.concurrency.max(1))),
            settings: Arc::new(settings),
        }
    }
}

#[tonic::async_trait]
impl WebFetch for WebFetchService {
    async fn fetch(
        &self,
        request: Request<FetchRequest>,
    ) -> Result<Response<FetchResponse>, Status> {
        let request = request.into_inner();
        let _slot = self
            .slots
            .acquire()
            .await
            .map_err(|_| Status::unavailable("shutting down"))?;
        let started = Instant::now();
        let max_bytes = request.max_bytes.min(self.settings.max_bytes) as usize;
        let outcome = tokio::time::timeout(
            DEADLINE,
            read(&request.url, max_bytes, &self.settings.refuse_hosts),
        )
        .await
        .unwrap_or(Err((Reason::Unreachable, 0)));
        let label = match &outcome {
            Ok(_) => "ok",
            Err((reason, _)) => reason.as_str_name(),
        };
        metrics::counter!("webfetch_requests_total", "outcome" => label).increment(1);
        metrics::histogram!("webfetch_request_duration_seconds", "outcome" => label)
            .record(started.elapsed().as_secs_f64());
        let result = match outcome {
            Ok(document) => fetch_response::Result::Document(document),
            Err((reason, http_status)) => {
                tracing::info!("webfetch: refused ({}, {})", label, http_status);
                fetch_response::Result::Failure(Failure {
                    reason: reason as i32,
                    http_status,
                })
            }
        };
        Ok(Response::new(FetchResponse {
            result: Some(result),
        }))
    }
}

type Refusal = (Reason, u32);

/// Fetch `input` and read it into a document, or say why not.
async fn read(input: &str, max_bytes: usize, refuse_hosts: &[String]) -> Result<Document, Refusal> {
    let url = fetch::parse(input).map_err(refusal)?;
    let refuse = fetch::addresses_of(refuse_hosts).await;
    let fetched = fetch::get(url, max_bytes, USER_AGENT, ACCEPT, &refuse)
        .await
        .map_err(refusal)?;
    let kind = body_kind(fetched.content_type.as_deref(), &fetched.bytes)
        .ok_or((Reason::Unsupported, 0))?;
    let final_url = fetched.url;
    let content_type = fetched.content_type;
    let bytes = fetched.bytes;
    tokio::task::spawn_blocking(move || match kind {
        // Stored from its header on, so a PDF reader does not trip on
        // whatever preceded it.
        Kind::Pdf(offset) => {
            let body = bytes[offset..].to_vec();
            let text = pdf_text(&body)?;
            Ok(Document {
                filename: filename(&final_url, "pdf", None),
                mime_type: "application/pdf".into(),
                body,
                text,
            })
        }
        // Text is returned decoded, so the stored file served back as
        // UTF-8 reads right whatever charset the site used.
        Kind::Html | Kind::Text => {
            let decoded = html::decode(&bytes, content_type.as_deref());
            let (title, text) = if matches!(kind, Kind::Html) {
                html::page_text(&decoded).map_err(|_| (Reason::TooDeep, 0))?
            } else {
                (None, decoded.clone())
            };
            if text.trim().is_empty() {
                return Err((Reason::NoText, 0));
            }
            let html_ext = matches!(kind, Kind::Html);
            Ok(Document {
                filename: filename(&final_url, if html_ext { "html" } else { "txt" }, title),
                mime_type: if html_ext { "text/html" } else { "text/plain" }.into(),
                body: decoded.into_bytes(),
                text,
            })
        }
    })
    .await
    .map_err(|_| (Reason::Unreachable, 0))?
}

fn refusal(e: FetchError) -> Refusal {
    match e {
        FetchError::Invalid => (Reason::InvalidUrl, 0),
        FetchError::Blocked => (Reason::Blocked, 0),
        FetchError::TooLarge => (Reason::TooLarge, 0),
        FetchError::Status(code) => (Reason::HttpStatus, u32::from(code)),
        FetchError::Unreachable(detail) => {
            tracing::info!("webfetch: unreachable: {detail}");
            (Reason::Unreachable, 0)
        }
    }
}

/// A PDF's text with `[Page N]` markers, read from a private temp file.
fn pdf_text(body: &[u8]) -> Result<String, Refusal> {
    let file = tempfile::Builder::new()
        .suffix(".pdf")
        .tempfile()
        .map_err(|e| {
            tracing::warn!("webfetch: temp file: {e}");
            (Reason::Unreachable, 0)
        })?;
    std::fs::write(file.path(), body).map_err(|e| {
        tracing::warn!("webfetch: writing temp file: {e}");
        (Reason::Unreachable, 0)
    })?;
    let text = pdf::extract_pages(file.path())
        .map(|pages| pdf::mark_pages(&pages))
        .map_err(|_| (Reason::NoText, 0))?;
    if text.trim().is_empty() {
        return Err((Reason::NoText, 0));
    }
    Ok(text)
}

/// What a fetched body is.
#[derive(Debug, PartialEq, Clone, Copy)]
enum Kind {
    /// A PDF whose header starts at this offset.
    Pdf(usize),
    Html,
    Text,
}

/// Where a PDF's `%PDF-` header is: within its first kilobyte, which the
/// format allows to hold other bytes first.
fn pdf_header(bytes: &[u8]) -> Option<usize> {
    bytes[..bytes.len().min(1024)]
        .windows(5)
        .position(|w| w == b"%PDF-")
}

/// What the body is, from the bytes first: servers send PDFs as
/// `application/octet-stream` and error pages as anything.
fn body_kind(content_type: Option<&str>, bytes: &[u8]) -> Option<Kind> {
    if let Some(offset) = pdf_header(bytes) {
        return Some(Kind::Pdf(offset));
    }
    let mime = content_type
        .and_then(|c| c.split(';').next())
        .map(|c| c.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_ascii_lowercase();
    if mime == "text/html"
        || mime == "application/xhtml+xml"
        || head.trim_start().starts_with("<!doctype html")
        || head.contains("<html")
    {
        return Some(Kind::Html);
    }
    if mime == "text/plain" {
        return Some(Kind::Text);
    }
    None
}

/// A readable file name: a web page's title, else the last path segment,
/// else the host.
fn filename(url: &reqwest::Url, ext: &str, title: Option<String>) -> String {
    let segment = url
        .path_segments()
        .and_then(|mut s| s.rfind(|p| !p.is_empty()))
        .and_then(|s| urlencoding::decode(s).ok().map(|s| s.into_owned()));
    let stem = title
        .or(segment.map(|s| match s.rsplit_once('.') {
            Some((stem, _)) if !stem.is_empty() => stem.to_string(),
            _ => s,
        }))
        .unwrap_or_else(|| url.host_str().unwrap_or("syllabus").to_string());
    let stem: String = stem
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(100)
        .collect();
    let stem = if stem.is_empty() {
        "syllabus".to_string()
    } else {
        stem
    };
    format!("{stem}.{ext}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_is_typed_by_its_bytes_first() {
        assert_eq!(
            body_kind(Some("application/octet-stream"), b"%PDF-1.7"),
            Some(Kind::Pdf(0))
        );
        // The format allows bytes before the header.
        assert_eq!(
            body_kind(Some("application/pdf"), b"\xef\xbb\xbf\r\n%PDF-1.4"),
            Some(Kind::Pdf(5))
        );
        assert_eq!(
            body_kind(Some("text/html;charset=UTF-8"), b"<p>x</p>"),
            Some(Kind::Html)
        );
        assert_eq!(
            body_kind(None, b"\n<!DOCTYPE html><html>"),
            Some(Kind::Html)
        );
        assert_eq!(
            body_kind(Some("text/plain; charset=latin1"), b"M\xe5l"),
            Some(Kind::Text)
        );
        assert_eq!(body_kind(Some("image/png"), b"\x89PNG"), None);
    }

    #[test]
    fn a_document_is_named_after_its_page_or_path() {
        let url = |u: &str| reqwest::Url::parse(u).unwrap();
        assert_eq!(
            filename(
                &url("https://www.uu.se/utbildning/kursplan?query=45443"),
                "html",
                Some("Kursplan f\u{f6}r Grafisk design: spel".into())
            ),
            "Kursplan f\u{f6}r Grafisk design spel.html"
        );
        assert_eq!(
            filename(
                &url("https://www.kth.se/student/kurser/kurs/kursplan/HI1025-20201.pdf?lang=sv"),
                "pdf",
                None
            ),
            "HI1025-20201.pdf"
        );
        assert_eq!(
            filename(&url("https://example.org/"), "pdf", None),
            "example.org.pdf"
        );
    }

    #[tokio::test]
    async fn refusals_come_back_as_reasons() {
        let refuse = vec!["127.0.0.1".to_string()];
        assert_eq!(
            read("not a url", 1024, &refuse).await.unwrap_err(),
            (Reason::InvalidUrl, 0)
        );
        assert_eq!(
            read("http://10.0.0.1/", 1024, &refuse).await.unwrap_err(),
            (Reason::Blocked, 0)
        );
        assert_eq!(
            read("https://example.org:6443/", 1024, &refuse)
                .await
                .unwrap_err(),
            (Reason::Blocked, 0)
        );
    }
}

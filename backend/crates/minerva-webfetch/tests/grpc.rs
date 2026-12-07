//! The api's client against a real server on a random port: a refused
//! link comes back as a reason, not a transport error.

use minerva_rpc::proto::webfetch::{web_fetch_server::WebFetchServer, Reason};
use minerva_rpc::webfetch::{FetchFailure, WebFetchClient};
use minerva_webfetch::service::{Settings, WebFetchService};

#[tokio::test]
async fn a_refused_link_comes_back_as_its_reason() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = WebFetchService::new(Settings {
        max_bytes: 1024,
        concurrency: 1,
        refuse_hosts: vec!["minerva.test".into()],
    });
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(WebFetchServer::new(service))
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener)),
    );

    let client = WebFetchClient::connect(&format!("http://{addr}")).unwrap();
    // The server itself is on loopback: a link to it is refused.
    let err = client
        .fetch(&format!("http://{addr}/"), 1024)
        .await
        .unwrap_err();
    assert_eq!(err, FetchFailure::Refused(Reason::Blocked, 0));
    let err = client
        .fetch("http://169.254.169.254/latest/meta-data", 1024)
        .await
        .unwrap_err();
    assert_eq!(err, FetchFailure::Refused(Reason::Blocked, 0));
    let err = client.fetch("ftp://example.org/x", 1024).await.unwrap_err();
    assert_eq!(err, FetchFailure::Refused(Reason::InvalidUrl, 0));
}

//! Every request the frontend and backend make to Minerva's own API reaches a
//! route. `frontend/src/test/links.test.ts` lists them, with their methods, in
//! `frontend/src/test/api-paths.json`; this sends each one through the real
//! router.
//!
//! An unmatched path falls to the fallback installed here, which marks its
//! response, before any handler or `route_layer` middleware runs. Anything
//! else (400 from an extractor, a handler's own 404) means a route matched.
//! A 405 means the path exists but not for that method.
//!
//! `route_layer` middleware runs before a 405, so a refused request would
//! hide a wrong method. Requests therefore come from an admin (the `eppn`
//! header Shibboleth sets) with the service key, and `{}` is the id of a
//! course that exists, for `courses::require_course`. Handlers run for
//! real, against this test's own database.

use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use minerva_server::config::{Config, VisualExtractionConfig};
use minerva_server::state::AppState;
use sqlx::PgPool;
use tower::ServiceExt;

const NO_ROUTE: &str = "x-test-no-route";
const ADMIN: &str = "api-paths-admin@su.se";
const SERVICE_KEY: &str = "api-paths-test";
/// Fills every `{}`: ids are UUIDs, and a non-UUID value would only fail in
/// the handler, after routing.
const HOLE: &str = "00000000-0000-4000-8000-000000000001";

fn config() -> Config {
    Config {
        host: "127.0.0.1".into(),
        port: 0,
        database_url: String::new(),
        qdrant_url: "http://127.0.0.1:1".into(),
        cerebras_api_key: String::new(),
        openai_api_key: String::new(),
        anthropic_api_key: String::new(),
        groq_api_key: String::new(),
        gemini_api_key: String::new(),
        mistral_api_key: String::new(),
        hmac_secret: "api-paths-test".into(),
        docs_path: std::env::temp_dir().to_string_lossy().into_owned(),
        admin_usernames: vec!["api-paths-admin".into()],
        dev_mode: false,
        max_concurrent_ingests: 1,
        static_dir: None,
        lti_key_seed: "api-paths-test".into(),
        base_url: "https://minerva.test".into(),
        dev_proxy: None,
        service_api_key: Some(SERVICE_KEY.into()),
        // Lazy channels: nothing here calls them before routing.
        embedder_url: Some("http://127.0.0.1:1".into()),
        reranker_url: Some("http://127.0.0.1:1".into()),
        webfetch_url: Some("http://127.0.0.1:1".into()),
        run_worker: false,
        visual_extraction: VisualExtractionConfig {
            staging_path: std::env::temp_dir().to_string_lossy().into_owned(),
            staging_min_free_bytes: 0,
            slurm: None,
        },
    }
}

/// The admin and the course every `{}` names. Run before each request:
/// the one before may have deleted or archived the course.
async fn ensure_course(db: &PgPool) {
    let hole: uuid::Uuid = HOLE.parse().unwrap();
    // An eppn trigger refuses a second insert even under ON CONFLICT.
    let existing: Option<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM users WHERE eppn = $1")
        .bind(ADMIN)
        .fetch_optional(db)
        .await
        .unwrap();
    let owner = match existing {
        Some(id) => id,
        None => sqlx::query_scalar(
            "INSERT INTO users (id, eppn, role) VALUES (gen_random_uuid(), $1, 'admin') RETURNING id",
        )
        .bind(ADMIN)
        .fetch_one(db)
        .await
        .unwrap(),
    };
    sqlx::query("UPDATE users SET suspended = FALSE WHERE id = $1")
        .bind(owner)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO workspaces (id, name, owner_id, kind) VALUES ($1, 'Probe', $2, 'course')
         ON CONFLICT (id) DO UPDATE SET active = TRUE, owner_id = $2",
    )
    .bind(hole)
    .bind(owner)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO courses (workspace_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(hole)
        .execute(db)
        .await
        .unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "requires an isolated PostgreSQL DATABASE_URL"]
async fn every_api_request_reaches_a_route(db: PgPool) {
    let listed = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../frontend/src/test/api-paths.json"
    );
    let requests: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(listed).unwrap()).unwrap();
    assert!(
        requests.len() > 100,
        "only {} requests in {listed}",
        requests.len()
    );

    let state = AppState::with_pool(&config(), db.clone()).await.unwrap();
    let app = minerva_server::app_router(&state)
        .fallback(|| async { (StatusCode::NOT_FOUND, [(NO_ROUTE, "1")]) })
        .with_state(state);

    let mut failures = Vec::new();
    for request in &requests {
        let method = request["method"].as_str().unwrap();
        let path = request["path"].as_str().unwrap().replace("{}", HOLE);
        let files = request["files"].to_string();
        // `*`: the code does not say, so any method the route takes will do.
        let sent = if method == "*" { "GET" } else { method };
        ensure_course(&db).await;
        let req = Request::builder()
            .method(Method::from_bytes(sent.as_bytes()).unwrap())
            .uri(&path)
            .header("eppn", ADMIN)
            .header("authorization", format!("Bearer {SERVICE_KEY}"))
            .body(Body::empty())
            .unwrap();
        // A handler that streams (MCP, chat) can hold the response open; it
        // matched a route to get there, which is all this asks.
        let Ok(response) =
            tokio::time::timeout(Duration::from_secs(5), app.clone().oneshot(req)).await
        else {
            continue;
        };
        let response = response.unwrap();
        if response.headers().contains_key(NO_ROUTE) {
            failures.push(format!("{method} {path} reaches no route ({files})"));
        } else if response.status() == StatusCode::METHOD_NOT_ALLOWED && method != "*" {
            let allow = response
                .headers()
                .get("allow")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("?")
                .to_string();
            failures.push(format!(
                "{method} {path} is not allowed, only {allow} ({files})"
            ));
        }
    }
    assert!(failures.is_empty(), "\n{}\n", failures.join("\n"));
}

use std::env;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub database_url: String,
    pub qdrant_url: String,
    pub cerebras_api_key: String,
    /// OpenAI API key for embeddings. Optional if all courses use local embedding provider.
    pub openai_api_key: String,
    /// Anthropic API key. Optional; enables the `anthropic` LLM provider.
    pub anthropic_api_key: String,
    /// Groq API key. Optional; enables the `groq` LLM provider.
    pub groq_api_key: String,
    /// Google Gemini API key. Optional; enables the `gemini` LLM provider
    /// via Google's OpenAI-compatible endpoint.
    pub gemini_api_key: String,
    /// Mistral API key. Optional; enables the `mistral` LLM provider.
    pub mistral_api_key: String,
    pub hmac_secret: String,
    pub docs_path: String,
    /// Comma-separated list of admin eppn usernames (prefix before @).
    /// e.g. "edsu8469,isak1234"
    pub admin_usernames: Vec<String>,
    /// When true, allows dev auth bypass (X-Dev-User header or default user)
    pub dev_mode: bool,
    /// Maximum number of documents processed concurrently by the background worker.
    pub max_concurrent_ingests: usize,
    /// Directory containing the frontend static files (built SPA).
    pub static_dir: Option<String>,
    /// Seed for deterministic LTI RSA key generation. Falls back to HMAC secret.
    pub lti_key_seed: String,
    /// Public base URL for this Minerva instance (e.g. "https://minerva.dsv.su.se").
    /// Used to construct absolute LTI tool URLs.
    pub base_url: String,
    /// Dev-only: proxy unmatched requests to this URL (e.g. Vite dev server).
    pub dev_proxy: Option<String>,
    /// Global service API key for automated pipelines (e.g. transcript fetcher).
    /// Authenticated via `Authorization: Bearer <key>` on service endpoints.
    pub service_api_key: Option<String>,
    /// gRPC URL of the remote `minerva-embedder` service (e.g.
    /// `http://minerva-embedder.minerva.svc.cluster.local:50051`). When
    /// `Some`, the in-process `FastEmbedder` is replaced by a
    /// `RemoteEmbedderClient` that talks to that pod over HTTP/2.
    /// When `None`, the binary stays on the in-process variant
    /// (current monolith behaviour). Phase 4 deletes this Option and
    /// hard-requires the URL.
    pub embedder_url: Option<String>,
    /// gRPC URL of the remote `minerva-reranker` service. Same
    /// semantics as `embedder_url`.
    pub reranker_url: Option<String>,
    /// gRPC URL of the isolated `minerva-webfetch` service, which fetches
    /// and reads documents users link to. Unset, attaching a syllabus by
    /// link is unavailable: the api never fetches a user's URL itself.
    pub webfetch_url: Option<String>,
    /// Whether this binary should run the document-processing worker
    /// loop (`worker::start`). Default true so the pre-Phase-3 image
    /// keeps working unchanged; flipped to `false` on the api during
    /// the Phase 3 cutover once the dedicated `minerva-worker` pod is
    /// claiming docs from the same queue. The worker binary itself
    /// ignores this flag (it always runs the worker).
    pub run_worker: bool,
    /// Visual extraction pipeline (slide OCR and figures on Olympus).
    pub visual_extraction: VisualExtractionConfig,
    //
    // Note: the four fields that used to live here ;
    //   default_course_daily_cost_limit_usd
    //   default_owner_daily_cost_limit_usd
    //   canvas_auto_sync_interval_hours
    //   lti_nrps_sync_interval_hours
    // ; moved into the admin-tunable `system_defaults` table. Their
    // env vars (`MINERVA_DEFAULT_COURSE_DAILY_USD`,
    // `MINERVA_DEFAULT_OWNER_DAILY_USD`,
    // `MINERVA_CANVAS_AUTO_SYNC_INTERVAL_HOURS`,
    // `MINERVA_LTI_NRPS_SYNC_INTERVAL_HOURS`) are still honoured as
    // *seeds* for fresh installs via `crate::system_defaults::seed_all`,
    // but the runtime reads come from the DB so an admin can edit them
    // live in /admin/defaults without a redeploy.
}

impl Config {
    pub fn from_env() -> Result<Self, env::VarError> {
        let admin_usernames: Vec<String> = env::var("MINERVA_ADMINS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        Ok(Self {
            host: env::var("MINERVA_HOST").unwrap_or_else(|_| "0.0.0.0".to_string()),
            port: env::var("MINERVA_PORT")
                .unwrap_or_else(|_| "3000".to_string())
                .parse()
                .unwrap_or(3000),
            database_url: env::var("DATABASE_URL")?,
            qdrant_url: env::var("QDRANT_URL")
                .unwrap_or_else(|_| "http://localhost:6334".to_string()),
            cerebras_api_key: env::var("CEREBRAS_API_KEY")?,
            openai_api_key: env::var("OPENAI_API_KEY").unwrap_or_default(),
            anthropic_api_key: env::var("ANTHROPIC_API_KEY").unwrap_or_default(),
            groq_api_key: env::var("GROQ_API_KEY").unwrap_or_default(),
            gemini_api_key: env::var("GEMINI_API_KEY").unwrap_or_default(),
            mistral_api_key: env::var("MISTRAL_API_KEY").unwrap_or_default(),
            hmac_secret: env::var("MINERVA_HMAC_SECRET")?,
            docs_path: env::var("MINERVA_DOCS_PATH")
                .unwrap_or_else(|_| "./data/documents".to_string()),
            admin_usernames,
            dev_mode: env::var("MINERVA_DEV_MODE").unwrap_or_default() == "true",
            max_concurrent_ingests: env::var("MINERVA_MAX_CONCURRENT_INGESTS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(4),
            static_dir: env::var("MINERVA_STATIC_DIR")
                .ok()
                .filter(|p| std::path::Path::new(p).is_dir()),
            lti_key_seed: env::var("MINERVA_LTI_KEY_SEED")
                .unwrap_or_else(|_| env::var("MINERVA_HMAC_SECRET").unwrap_or_default()),
            base_url: env::var("MINERVA_BASE_URL")
                .unwrap_or_else(|_| "https://minerva.dsv.su.se".to_string())
                .trim_end_matches('/')
                .to_string(),
            dev_proxy: env::var("MINERVA_DEV_PROXY").ok().filter(|s| !s.is_empty()),
            service_api_key: env::var("MINERVA_SERVICE_API_KEY")
                .ok()
                .filter(|s| !s.is_empty()),
            embedder_url: env::var("MINERVA_EMBEDDER_URL")
                .ok()
                .filter(|s| !s.is_empty()),
            reranker_url: env::var("MINERVA_RERANKER_URL")
                .ok()
                .filter(|s| !s.is_empty()),
            webfetch_url: env::var("MINERVA_WEBFETCH_URL")
                .ok()
                .filter(|s| !s.is_empty()),
            // Default `true` so an old image / unflipped env keeps the
            // pre-Phase-3 monolith behaviour. The Phase 3 cutover
            // flips it to `false` on the api once the worker pod is
            // confirmed claiming docs from the same Postgres queue.
            run_worker: parse_bool_env("MINERVA_RUN_WORKER", true),
            visual_extraction: VisualExtractionConfig::from_env(),
        })
    }

    pub fn is_admin(&self, eppn: &str) -> bool {
        let username = eppn.split('@').next().unwrap_or(eppn);
        self.admin_usernames.iter().any(|a| a == username)
    }
}

#[derive(Debug, Clone)]
pub struct VisualExtractionConfig {
    /// Where staged lecture videos wait for a worker; each is deleted once
    /// its result lands.
    pub staging_path: String,
    /// Staging takes whatever the filesystem has free beyond this, so the
    /// window grows and shrinks with the disk instead of a fixed size. Covers
    /// the nightly backup spike and ordinary growth.
    pub staging_min_free_bytes: i64,
    /// Olympus access for submitting and monitoring Slurm workers. `None`
    /// (no `MINERVA_SLURM_SSH_TARGET`) leaves the scheduler loop off, which
    /// is the default everywhere but the prod scheduler pod.
    pub slurm: Option<SlurmConfig>,
}

#[derive(Debug, Clone)]
pub struct SlurmConfig {
    /// `user@host` of the Olympus service account.
    pub ssh_target: String,
    /// Private key for that account; the account is an ordinary user,
    /// confined by Slurm.
    pub ssh_key_path: String,
    /// Olympus's pinned host key; the connection refuses anything else.
    pub known_hosts_path: String,
    /// Workers kept submitted at once. A worker waiting in Slurm's queue
    /// holds no work (it leases only when it runs), so this can exceed the
    /// GPU count and let Slurm's priorities decide.
    pub max_workers: usize,
}

impl VisualExtractionConfig {
    pub fn from_env() -> Self {
        let slurm = env::var("MINERVA_SLURM_SSH_TARGET")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|ssh_target| SlurmConfig {
                ssh_target,
                ssh_key_path: env::var("MINERVA_SLURM_SSH_KEY")
                    .unwrap_or_else(|_| "/etc/minerva/slurm/id_ed25519".to_string()),
                known_hosts_path: env::var("MINERVA_SLURM_KNOWN_HOSTS")
                    .unwrap_or_else(|_| "/etc/minerva/slurm/known_hosts".to_string()),
                max_workers: env::var("MINERVA_SLURM_MAX_WORKERS")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(4),
            });
        Self {
            staging_path: env::var("MINERVA_VISUAL_STAGING_PATH")
                .unwrap_or_else(|_| "./data/visual-staging".to_string()),
            staging_min_free_bytes: env::var("MINERVA_VISUAL_STAGING_MIN_FREE_BYTES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10 * 1024 * 1024 * 1024),
            slurm,
        }
    }
}

/// Parse a `MINERVA_RUN_*` style boolean env var. Accepts the obvious
/// off-strings (`false`, `0`, `no`, `off`, case-insensitive) and
/// falls back to `default` for everything else (including unset).
fn parse_bool_env(name: &str, default: bool) -> bool {
    match env::var(name) {
        Ok(v) => {
            let v = v.to_ascii_lowercase();
            !(v == "false" || v == "0" || v == "no" || v == "off")
        }
        Err(_) => default,
    }
}

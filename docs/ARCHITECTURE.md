# Minerva architecture

The figures here are rendered from [`docs/diagrams/build.py`](diagrams/build.py)
(graphviz under the hood). To regenerate after editing:

```bash
sudo apt-get install graphviz   # or: brew install graphviz
python3 -m venv venv
venv/bin/pip install -r docs/diagrams/requirements.txt
venv/bin/python docs/diagrams/build.py
```

## System overview

![System overview](diagrams/system-overview.svg)

Apache unsets identity headers `early` outside of `mod_shib` / Lua paths;
LMS, iframe, and service-account routes carry their own bearer-token or
HMAC-signed-token middleware. Double-headed arrows indicate read/write
relationships; single-headed arrows are push-only.

`/mcp` is the read-only MCP server for staff AI assistants. It is exempt
from Shibboleth in Apache because Minerva is its own OAuth 2.1
authorization server (PKCE S256, tokens bound to `{base}/mcp`); only
`/api/oauth/authorize` goes through Shibboleth, and hands off to the SPA
consent page.

Work that needs the SU login runs in GitHub Actions and reports through
`/api/service/` with `MINERVA_SERVICE_API_KEY`: `transcripts.yml` and
`visual-extraction.yml` for Play, `daisy-sync.yml` for Daisy offerings,
staff rosters, iCal schedules and the course plans each offering
follows. Public sources (the SU plan archive's PDFs, Regelboken) are read
by the scheduler directly.

## Workspaces

A course is one kind of workspace (class-table inheritance, migration
`20261104000002_workspaces.sql`). `workspaces` holds what every kind
shares (name, owner, model and retrieval config, caps, `kind`); subtype
tables (`courses`, `credit_transfer_workspaces`) carry the rest, each
with a composite FK on `(workspace_id, kind)` so a workspace cannot hold
the wrong subtype row. Documents, conversations, members, usage, the KG
and figures key on `workspace_id`; LMS, Daisy, Play and join-link tables
stay on `course_id`. Membership is read from the `workspace_access` view:
explicit members plus access a subtype grants by role (credit transfer).

## LLM providers

No vendor is hard-coded. `LlmRegistry` is built once at startup and registers a
provider only when its API key is present: `cerebras`, `openai`, `groq`,
`gemini` and `mistral` share one OpenAI-compatible implementation, `anthropic`
goes through the Messages API. Each provider's base URL is overridable with
`MINERVA_LLM_BASE_URL__<PROVIDER>`, which is how a self-hosted or proxied
endpoint slots in.

Call sites build one OpenAI-shaped body. `openai_chat_request` passes it
through `provider::adapt_body` for the provider it targets, which is where
dialect differences live: OpenAI's Flex variant becomes `service_tier`, and
Mistral, which rejects any field outside its schema, loses `stream_options`
and gets `max_tokens` in place of `max_completion_tokens`. OpenAI's reasoning
models (the o-series, `gpt-5` and later, not their `-chat` variants) accept
only the default `temperature`, so it is left out for them.

One call shape does not fit every provider. Those reasoning models refuse
function tools on chat completions unless reasoning is off, so a research
round served by OpenAI goes to the Responses API instead
(`strategy::responses`): the loop keeps its history in chat-completions
shape, converts it per round, and replays each round's encrypted reasoning
(`store: false`) so the model keeps its chain of thought across tool calls.
Every other provider keeps chat completions, and each fallback route builds
its own request.

A call falls back through the enabled routes when one fails: a refused
request, a stream that fails before showing anything (flex capacity), or,
for the credit transfer reply, no answer within 180s or an empty one. Each
fallback is logged with the error that caused it; a silent fallback is
indistinguishable from the model being used, which is how luna's research
and replies once ran on gpt-oss unnoticed.

Which provider a call reaches is a property of the *model*, not of the call
site. The admin-managed `chat_models` catalog maps every model id to its
provider and its input / output USD rates, and a model may only be enabled once
both rates are known. Courses name a chat model; classification, KG linking and
the guards use the catalog's utility default.

That mapping is also what makes spend computable. Both ledgers (`usage_daily`
for student chat, `workspace_token_usage` for pipeline work) store tokens plus the
model that produced them, never a currency amount; cost is derived on read as
tokens x the model's current rate. A re-price therefore moves enforcement and
every dashboard at once without rewriting history, and a model that has left the
catalog prices at 0 rather than dropping its rows out of the sum.

Each streamed chat answer also leaves a timing sample in `chat_model_latency`,
under the model and provider that served it: time from the request to the first
visible token, and output tokens over the window from the first generated token
(streamed reasoning included) to the end of the stream. The teacher's model
picker shows each model's last-week medians from it, and the same values are
exported as `chat_ttft_seconds` and `chat_output_tokens_per_second`. The
scheduler's `chat_model_latency` sweep drops samples after 30 days. A credit
transfer reply reads its visible text out of a JSON envelope, so its token
timings are not the model's own, and FLARE restarts its stream mid-answer;
neither is sampled.

## Service topology

The backend is six Rust binaries built from one Cargo workspace, split by
what each process must link so a fat ingest OOM can't take down the API and
the API can scale without carrying model weights:

- **minerva-app** (`minerva-server`) is the only binary that links the axum
  route tree. It owns HTTP / auth / Shibboleth / LTI / external-invites, all
  `/api/*` and `/api/service/*` routes, and chat-strategy execution. It holds
  no model weights and reaches the embedder / reranker over gRPC, so it scales
  horizontally.
- **minerva-worker** runs the document-claim loop, the ingest pipeline
  (`process_document`), the classifier, the MBZ parser, and the stale-doc +
  relink sweepers. Axum-free.
- **minerva-scheduler** runs only the periodic pollers: Canvas auto-sync, LTI
  NRPS reconcile, LTI platform-health probe, pending-platform cleanup, and
  the visual extraction tick (Slurm submission over SSH, figure indexing). One
  replica (so it needs no advisory locks), axum-free, tiny. Kept off the
  worker's restart lifecycle so an ingest OOM or a worker roll never pauses
  NRPS or resets the scheduler clocks. It is the sole owner of these loops (the
  worker no longer runs them as a fallback). If the single pod is down the loops
  pause and resume on recovery, which is acceptable because every loop is a
  DB-driven "find what's due" query and the 30-day platform-orphan grace dwarfs
  any normal outage window.
- **minerva-fetcher** probes Play lectures for their slide source and
  downloads the chosen video into the visual extraction staging window.
  Database and staging volume only; its image alone carries ffmpeg and
  tesseract. See "Visual extraction pipeline" below.
- **minerva-webfetch** fetches and reads documents users link to (an
  external course syllabus) over gRPC for the api, which never fetches a
  user's URL itself. It is isolated for security rather than memory: no
  database, no secrets, no service account token, a read-only root, and the
  namespace's one NetworkPolicy, which allows egress only to DNS and TCP
  80/443 outside every private and reserved range and ingress only from
  the api and Prometheus. In code it checks every redirect hop, pins
  connections to the addresses it checked, refuses Minerva's own host, and
  caps body size, nesting depth (before parsing), concurrency and time.
  See "Link fetching (minerva-webfetch)" in `AGENTS.md`.
- **minerva-embedder** and **minerva-reranker** are stateless gRPC (tonic)
  model servers, each owning its own FastEmbed / cross-encoder LRU and
  HuggingFace cache. They are internal-only (ClusterIP, no ingress). Caller
  pods carry the `minerva-internal-client` label as the intended selector for a
  NetworkPolicy, and a shared `MINERVA_INTERNAL_RPC_TOKEN` is the planned
  RPC-auth control. Neither the NetworkPolicy object nor the token check is
  applied yet, so today any in-cluster pod can reach them unauthenticated.
  Tracked as the next hardening step.

Shared, axum-free code (AppState, config, the Canvas sync engine, the LTI NRPS
client, classification, the scheduler loops, `AppError`) lives in
`minerva-app-core`. The api crate layers axum on top and enables app-core's
`axum` feature, which switches on `AppError`'s `IntoResponse` impl; the worker
and scheduler depend on app-core without that feature, so their images link no
axum 0.8 and no model engine (verified with `cargo tree`: neither pulls
axum 0.8, fastembed, candle, or ort).

Key invariants:

- **Postgres is the work queue** (`SELECT ... FOR UPDATE SKIP LOCKED` on
  `documents.status`); there is no message broker, and the claim query is
  replica-safe so workers can scale out.
- **The shared filesystem is content-addressed.** api / worker / scheduler
  share one hostPath at `/data/documents` (every file is written once under a
  UUID path and the DB row is the synchronization point, so there is never a
  two-writer race). The embedder and reranker each get a separate hf-cache
  hostPath. Single-node k3s makes hostPath behave as ReadWriteMany; going
  multi-node would swap `/data/documents` for an RWX PVC with no code change.
- **Memory is budgeted per pod.** `MemBudget` (a MiB-permit pool) is sized per
  service: the worker (pipeline + classifier + MBZ), the embedder (ORT scratch
  outside its LRU), and the reranker (model loads) each carry one; the api and
  scheduler hold no fat allocators and run it as a no-op.
- **One embedder replica by default.** The FastEmbed LRU is per-pod, so a
  second replica doubles resident model memory; scale out only if the
  embedder's Status RPC reports queue contention.

All six images come from one `docker/Dockerfile.prod`; a `TARGET_BIN`
build-arg picks the binary and only the api image bundles the frontend.

## Document ingest pipeline

![Ingest pipeline](diagrams/ingest-pipeline.svg)

The kind classifier runs *before* chunking, so assignments and solutions can
be excluded from prompt context for student-facing chats. Embeddings are
written to a per-course Qdrant collection versioned by
`(course_id, embedding_model)`; re-embedding under a new model is lazy and
the old version stays live until rotation finishes. The KG linker reads
excerpts and embeddings from Qdrant (no PDF re-parsing) and caches per-pair
decisions.

## Visual extraction pipeline (slides and figures)

Play lectures and PDFs go through an OCR pass on DSV's Olympus Slurm
cluster (two L40S GPU nodes) that the prod node cannot do itself. It
produces slide-aligned lecture text, labelled layout blocks with boxes,
and figure crops with two embeddings each. Worker code, Olympus scripts
and measurements: `gpu/slide-ocr/`.

![Visual extraction](diagrams/visual-extraction.svg)

Minerva is the hub: GitHub Actions, `minerva-fetcher`, the scheduler and
the Slurm workers each talk only to Minerva's database or service API,
never to one another.

Responsibilities and credentials:

| Actor | Holds | Does |
|---|---|---|
| GitHub Actions `visual-extraction.yml` (every 20 min) | SU login, `MINERVA_SERVICE_API_KEY` | Play to Minerva (`scripts/fetch_lecture_videos.py`): offers every source's signed URLs (low-resolution probe variant, ~1080p download variant) with the download variant's HEAD size, JWT expiry as `download_deadline`, and timed VTT cues. Reads headers only, never media bytes. Only for slots Minerva grants. |
| `minerva-fetcher` (`backend/crates/minerva-fetcher`) | Database and the staging volume only | Probes multi-source lectures for the slide source, downloads the chosen MP4 into staging in deadline order, removes orphaned staging files. Its image alone carries ffmpeg and tesseract. |
| `minerva-scheduler` loop (`minerva_app_core::visual_extraction::tick`, every minute) | SSH key for the `minerva` function account on Olympus (secret `minerva-slurm`) | Enqueues jobs, submits and monitors Slurm workers over SSH (`sbatch`, `sacct`, `scancel` through `olympus/slide-ocr-gate`), requeues work from dead workers, pushes figure vectors to Qdrant, exports `visual_extraction_*` metrics. |
| `minerva-app` routes (`/api/service/visual-extraction/...`) | `MINERVA_HMAC_SECRET` | Fetch slots, source/deadline handoff, worker work queue, presigned source download and result upload, ingest. |
| GitHub Actions `deploy-slide-ocr.yml` (push to `master` touching `gpu/slide-ocr/`) | The same key (`SLURM_SSH_PRIVATE_KEY`), via `ci@minerva` | Streams the worker code to the deployment gate (`olympus/ssh-gate deploy`), which validates the archive and installs only the production files. |
| Slurm worker job (`gpu/slide-ocr/worker.py`, at most 12 h) | One worker-scoped signed URL valid for the job's lifetime | Pulls lectures/PDFs one at a time, detects slides, OCRs with Unlimited-OCR on vLLM, crops figures and embeds them with CLIP ViT-B/32 (FastEmbed), uploads the result. No long-lived secrets and no state. |

Flow and backpressure:

- **One queue, two source kinds.** `visual_extraction_jobs` holds one row
  per Play `.url` parent (`play_lecture`) and per ingested PDF (`pdf`),
  enqueued by the scheduler for new and existing documents alike. A `pdf`
  is leasable at once (its bytes are already on `/data0`); a
  `play_lecture` waits for Actions to authorize a URL and for Minerva to download it directly from Play.
- **Staging takes the free disk.** Minerva grants fetch slots while the
  filesystem under `/data/visual-staging` keeps at least
  `MINERVA_VISUAL_STAGING_MIN_FREE_BYTES` (default 10 GiB) free, counting
  slots whose download has not finished yet. A granted slot reserves a
  1 GiB placeholder. Actions reads each source's HEAD `Content-Length` (or
  one-byte `Content-Range`) and the offer replaces the placeholder with the
  largest candidate's size, so whichever source wins fits: shrinking it,
  or growing it if the window has room (otherwise the slot is released
  with `no_staging_space` and retried later). There is no per-video cap;
  only a video larger than the whole window (the filesystem less its
  guard) is parked as `unavailable`. Once the fetcher has chosen, the
  reservation shrinks to that source. A missing size keeps the
  placeholder, and every download is capped at its reservation, since an
  announced size is only a claim. Actions keeps 8
  lectures in flight (the load on Play) with up to 8 more granted slots
  queued, asking for more as the queue drains, until Minerva grants none
  with nothing in flight or its 40-minute authorization budget is
  exhausted, rather than imposing a URL count per run. Failed sources are excluded for the rest of that run. A
  lecture Play cannot serve yet (no video track, transcript not generated)
  is released with `not_ready` and held back by `retry_after`: 1 hour,
  doubling with each such release (`not_ready_releases`) up to 7 days,
  and reset once Play serves it. Play reports a missing transcript the
  same way whether captioning is still running or will never run (older
  recordings, captioning off or failed), so the transcript wait is
  bounded: fetch slots carry `not_ready_releases`, and once a lecture
  with a ready video has been released 5 times for missing subtitles
  (about 31 hours, `CAPTION_WAIT_RELEASES` in
  `scripts/fetch_lecture_videos.py`) Actions offers it with no cues. It
  then yields slides and figures without speech; captions Play adds
  later are not picked up, since the slides document makes the parent
  `tracked`. The video is checked before the transcript, and sources are
  sized only for a lecture that will be offered. Lectures with no video
  track keep the weekly check instead of a Play round trip every run. A staged video is deleted as soon
  as its result is accepted, so the window shrinks back as workers drain
  it; a backlog beyond that costs database rows, not disk.
- **Download deadlines are database state.** `download_url`,
  `download_deadline` (TIMESTAMPTZ from the Play JWT's `exp`), and
  `download_started_at` and `download_size_bytes` live on
  `visual_extraction_jobs`, plus `download_candidates` and
  `probe_started_at` while a multi-source lecture is undecided.
  `minerva-fetcher` atomically claims pending downloads with
  `ORDER BY download_deadline, id`, earliest expiry first. It streams from
  the pinned Play media host without redirects, enforces the expiry, a
  30-minute limit and the reserved size, validates MP4 bytes, and only then makes the job
  `ready`. Expired URLs and crashed downloads return to `needs_source` for
  fresh authorization; stale claims cannot publish over newer claims. The
  fetcher is a single `Recreate` replica, so on startup it releases every
  probe and download claim at once rather than waiting for them to go
  stale.
  Bearer URLs are removed after completion/failure and never logged.
- **Source selection is a guess from pixels.** Play offers no slide-role
  metadata. For a lecture with several sources, `minerva-fetcher` samples
  frames at 20%, 50%, and 80% of each source's low-resolution variant,
  compares the median amount and size of confidently recognized text, and
  promotes the winner's ~1080p variant to the download queue. A
  single-source lecture skips the probe. Each source's entire probe
  (including MP4 headers/tail reads) is capped at 24 MiB through a
  loopback proxy that caches aligned blocks, so MP4 indexes consume the
  budget once; sources and samples run concurrently, a block already in
  flight is shared rather than refetched, and at most four
  ffmpeg/tesseract processes run at once. Both ends of the loopback use
  64 KiB socket buffers: ffmpeg reads open ranges and hangs up once it has
  its frame, and with Play a LAN hop away, default (megabyte) buffers
  filled with unread blocks before it did and exhausted the budget. Failures store a fixed reason
  (`slide source probe failed (...)`), never a third-party message.
  The best source showing slides wins even if another source could not be
  read, and readable duplicate slide streams select the clearest text.
  Without a source showing slides, a source that failed may be the slides,
  so the lecture returns for a later authorization; only when every source
  was read and none shows slides (a camera or whiteboard recording) is it
  parked as `unavailable`. Repeated
  presentation URLs across courses share one authorization per Actions
  run until its token nears expiry. Audio flags are ignored.
- **Workers pull, one item at a time.** The scheduler keeps up to
  `MINERVA_SLURM_MAX_WORKERS` (default 4) submitted while leasable work
  exists, and the function account's Slurm priorities decide when they run: a queued worker holds no work, and its grant allows
  three days of queueing on top of the 12-hour wall time. A worker asks `next`, gets the item's presigned source GET
  and result PUT, processes it, and exits when the queue is empty or its
  wall time is close. Olympus holds one source file per worker at a time.
- **Leases, not locks.** Each lease carries an expiry and an attempt
  number signed into the item's URLs. A dead worker (seen in `sacct`)
  returns its item to the queue at once; an expired lease does the same
  as a backstop. Results for a stale attempt are rejected. After three
  failed attempts the item is `failed`.
- **State lives in Minerva only.** GitHub Actions and Slurm never need to
  know each other's state, and Minerva decides order (material from the
  last 14 days before the historical backlog).

Ingest:

- **Play lecture:** speech is aligned to slides at ingest from the timed
  cues staged with the video (each cue goes to the slide on screen at its
  midpoint). The slides-plus-speech document replaces the transcript-only
  child under the `.url` parent and is chunked and embedded through the
  normal path; the replaced child's vectors and file are purged.
- **PDF:** text extraction makes a new upload searchable at once; the OCR
  text then replaces it. An accepted result stores per-page layout
  (`document_visual_pages`) and sends the PDF back through the ingest
  worker, which now chunks the OCR text (page-sectioned markdown, tables
  kept, header/footer/page-number chrome dropped) and keeps the kind from
  the first pass. The new chunks are upserted before the extraction
  chunks are deleted, so the document never drops out of retrieval. A PDF
  whose OCR fails for good keeps its extraction text.
- **Figures** (`document_figures`): each crop is stored on `/data0` under
  the document's asset directory with its caption and context (title,
  page text, and for lectures what was said). A separate scheduler loop
  describes the actual crop with the admin-selected vision model. Its
  cache, model/prompt version, leases, backoff and failures live in
  `figure_descriptions`; it never reruns or delays Olympus extraction.
  The stage starts disabled. Select the dot for a vision model in the
  **Figure descriptions** column of the admin model catalog. Existing crops
  are backfilled with 16 concurrent calls and at most 128 crops per pass,
  with five attempts per model/version.
  Owner spending caps defer work until the next day; Flex capacity shortages
  defer it for five minutes without consuming attempts. Descriptions and
  short captions identify visible labels and relationships; decorative
  question marks, logos and ornaments are excluded from new chat retrieval.
  **People screen.** Recorded lectures are full of webcam and video-call
  tiles, participant name tiles and portraits. Before a crop is described
  or indexed, the scheduler scores its stored CLIP vector against people
  and teaching-content prompts (`figures::people_score`, CLIP text vectors
  from `minerva-embedder`), so nothing leaves the cluster to decide. Crops
  at `PEOPLE_THRESHOLD` (0.4) or above, or within cosine 0.92 of a crop the
  vision model reported as a person, get `shows_person`: they are never
  sent to the vision model, their cached description (which could name
  someone) is deleted, their Qdrant points are removed, and chat retrieval
  filters them out. Unscreened crops are neither described nor indexed.
  The vision model's schema also returns `shows_person`; a person the
  screen missed is logged as a warning, withheld the same way, and its
  document's other crops are screened again with it as an exemplar.
  Threshold and prompts were measured on 464 description-labelled crops
  (99% of people caught, one content crop wrongly withheld).
  Only successfully described, substantive crops are indexed. Two vectors per figure, both
  pushed by the scheduler's indexing sweep:
  - **context vector:** the crop's description embedded with the course's text model
    (default `Snowflake/snowflake-arctic-embed-m-v2.0`, multilingual) in the
    per-course `course_<id>[_v<n>]_figures` collection;
  - **visual vector:** the crop embedded on Olympus with
    `Qdrant/clip-ViT-B-32-vision`, in the global `figures_clip_vit_b32`
    collection filtered by `course_id`; queries are embedded in
    `minerva-embedder` with the paired `Qdrant/clip-ViT-B-32-text`
    (English-only, 77 tokens; the context vector carries other languages).

Chat: every seed retrieval (simple, FLARE, tool use) runs both figure
searches, fuses them by reciprocal rank, and drops figures of hidden or
orphaned documents and, under the course's kind rules, of solution,
assessment and unclassified material. Up to three figures are listed in
the system prompt as `[Figure N]` markers with their description, and the
model places one by writing its marker on a line of its own; the client
renders the image there (`[Figur N]` too, for Swedish replies). Unselected
candidates stay hidden. Figures are saved in
`message_figures` in marker order, and replies return them as
`figures_used` with image URLs signed for the reader
(`/api/embed/figures/{grant}`, valid a day, re-minted on every
conversation fetch), so images load in the app and the embed iframe alike.
The dev seed attaches four real teacher-guide figures (with their CLIP
vectors, `backend/crates/minerva-server/fixtures/figures/`) to a fixture
document and one reply, so the figure UI and retrieval work in dev without
Olympus.

OpenAI discovery also registers `model@flex` catalog candidates, disabled
and unpriced just like newly discovered standard models. Admins confirm
Flex support, set each variant's independent price, and enable it. The
provider sends the base upstream model id with `service_tier=flex` or
`default`; usage records retain the catalog variant so existing price
joins and owner caps work without a special discount formula. Figure
description prefers an enabled, priced Flex variant, waits on capacity
shortages, and falls back to an enabled Standard variant only when the
API explicitly rejects Flex support. Its returned tier chooses the usage
variant (missing tier conservatively uses Standard). Standard must also
be priced to account for such responses. Changing only tiers preserves
cached descriptions; changing the underlying model or description prompt
version re-describes crops and resets their indexing state. This cache
version is independent of the Olympus `PIPELINE_VERSION`.

## Credit transfer workspaces

A staff tool for credit transfer (tillgodoräknande) applications: compare
an external course with DSV's plans and with what SU's rules say about it.
It is a workspace kind, so it reuses ingest, retrieval, the chat
strategies, caps and usage; what it adds is a corpus of its own, a
schema-bound reply and a checked comparison.

![Credit transfer](diagrams/credit-transfer.svg)

**Course plan archive.** The nightly Daisy workflow lists every plan an
offering follows (`dsv_wrapper.SyllabusClient`, keyed by Ladok code) and
PUTs it to `/api/service/syllabus-plans/{code}` (`syllabus_plans`,
`syllabus_versions`, `syllabus_plan_offerings`).
`syllabus_archive::run_tick` in the scheduler downloads each PDF to
`{docs_path}/syllabi/{sha256}.pdf` and downloads it again weekly: the
archive sends no ETag, so a revision under an unchanged URL is only
visible by hash. `pdftotext -layout` then gives the text with `[Page N]`
markers, the level code and the module table (`syllabus_facts`), stored
on the version. The current version of every plan still given is
mirrored into each credit transfer workspace as an ordinary document
(`source_system = syllabus_archive`); a new version replaces its
document, a dropped plan is orphaned.

**Regelboken.** `rulebook::run_tick` reads the education section of SU's
rulebook daily (index, then one page per governing document). Download
URLs are immutable, so each PDF is fetched once, to
`{docs_path}/rulebook/{sha256}.pdf`. A page whose files carry 70% of its
word 4-grams is mirrored as its files only, otherwise as its own text
plus the files it does not restate (`rulebook_page::select`). Mirrored
documents use `source_system = su_rulebook`. An index that parses to
nothing is an error, never an empty section.

Both mirrors lock the document kind to `syllabus`, so ingest skips the
classifier, and both go through the normal worker into the workspace's
Qdrant collection. Those vectors are the plan search's embedding index
and the rule search's only index; card facts and full plan text come from
the archive tables.

**A turn.** Staff attach the external syllabus (`conversation_attachments`,
uploaded, or fetched and read by the isolated `minerva-webfetch` from a
link, never added to the shared index) and write a note. `credit_transfer::prepare` builds the corpus once per turn:

- the attachments in full;
- up to five candidate plans, only when a file is attached: codes named
  in the note first, then embedding search fused by reciprocal rank with
  BM25 over the archive text, so a missing embedder only weakens it;
- up to six rule excerpts from `rulebook_lookup`, which searches the rule
  documents alone (the plans would otherwise fill every slot), once for
  credit transfer in general and once for the note.

The corpus replaces `seed_chunks` (which returns nothing for this kind),
and `credit_transfer::system_prompt` places it in the cache-stable prompt
prefix. The workspace's own strategy runs as usual; with
`tool_use_enabled` the research phase adds `search_plans` and `get_plan`,
which grow the turn's corpus (up to ten plans) and rebuild the prompt
each round, so a plan found there is compared like a seeded one. FLARE's
restart loop is skipped: it steers retrieval from logprobs of a streamed
prose answer. The reply is one schema-bound call
(`credit_transfer_reply`): `respond_with` is `answer` or `comparison`.

The envelope is generated in schema order, and `serde_json` sorts a
map's keys, so `answer` comes first: `strategy::reply_stream` scans the
arriving JSON and sends a written answer on token by token like any
other chat. A comparison streams as its cards: the scanner closes off
the envelope so far, `partial_comparison` fills the fields the model has
not reached from the schema and checks the result exactly as the
finished one is checked, and the cards go to the client as an
`assessment` event per row written. The card still being written carries
no verdict (it is written after its tables) and leaves a row's unwritten
half blank, so nothing half-made is shown as final. A reasoning model's
thinking on this call goes to the thinking trace while it is the only
progress there is.
Anthropic emulates structured output with a forced tool whose JSON its
stream does not forward, so routes that are not OpenAI-compatible keep
the blocking request and send a written answer whole.

A comparison lays out two tables per candidate plan, built and checked
the same way: the DSV plan's intended learning outcomes against the
external course's, and what the two courses teach, read off their course
content sections. The outcomes decide the verdict and the estimate.

`common::finalize` checks a comparison before keeping it: unknown plan
codes are dropped, pages outside a document cleared, rule points citing
no given excerpt dropped; DSV credits, level, name, version and modules
come from the archive, and whether credits and level match is decided in
code. The model's estimate of how much of each DSV course is covered (a
percentage range, plus a percentage per partly covered outcome) is held to
the verdict's band, and its middle is turned into DSV credits from the
archive. The structure goes to `case_assessments` and is drawn as cards;
the message text is a plain rendering for follow-ups and exports. A
comparison describes overlap and gaps, never a decision to grant.

**Access and retention.** Any user at or above the workspace's
`access_min_role` can use it without being added; the role is checked on
every request. Chats are private to their author (no teacher review).
`case_retention::sweep` deletes chats and their files once untouched for
`case_retention_days` (default 90), since external syllabuses often carry
an applicant's personal data. The same plans are exposed read-only over
MCP (`get_plan`).

**Measuring it.** `scripts/eval_credit_transfer.py` scores the comparison
against cases with a known answer: real DSV plans, stripped of their codes,
name and department, sent as the external syllabus whole, with outcomes
removed, or with an unrelated plan's outcomes added. It drives the real HTTP
API and reads back the stored comparison and tool events, so it measures
retrieval (opening search versus the plans after research), selection,
verdict, coverage labels and page citations, in both tables (no variant
touches the plan's content section, so its rows should come back
covered). The Nov 2026 baseline and the
known model errors are in `AGENTS.md`.

## Chat / RAG pipeline

![Chat pipeline](diagrams/chat-pipeline.svg)

Both strategies share the same retrieval ; KG expansion ; prompt assembly
; LLM core. They differ only in *when* retrieval happens relative to
generation:

- **simple**: retrieve once, then generate. The default.
- **FLARE**: per-sentence feedback loop *during* generation. The LLM streams
  a sentence; if any token is low-confidence, the partial sentence is fed
  back as the next retrieval query and generation resumes against the
  augmented context. Iteration is capped per response (the dashed blue
  arrow in the diagram). FLARE doesn't precede the regular pipeline; it
  loops inside it.

The legacy `parallel` strategy (stream + retrieve concurrently) was retired
in migration `20260519000001_tool_use_and_drop_parallel.sql`; existing rows
were remapped to `simple`. Its replacement is the orthogonal **tool-use**
axis: each course has a `tool_use_enabled` toggle that, when on, splits
generation into a hidden-thinking research phase (the model calls
`keyword_search`, RAG-seed and KG-expansion tools, and for `flare` the
logprob signal is injected as a tool event) followed by a clean writeup
phase. Research thinking, per-tool expandable results, wall-clock duration,
and a research/writeup token-split (prompt + completion subsets) are
persisted on the message and rendered above the assistant bubble.

Two independent classifier paths sit around the chat hot path:

- **Extraction guard** (gated by `extraction_guard`): per-turn intent
  classifier before generation, per-chunk output classifier after, KG-driven
  multi-turn proximity tracking, and a Socratic rewriter on `gpt-oss-120b`
  when the output check trips. Every decision is appended to
  `conversation_flags` so teachers can audit activations from the
  "Needs Review" tab.
- **Aegis** (gated by `aegis`): pre-send prompt-coaching analyzer that
  runs off the hot path. Every debounced keystroke POSTs to
  `/aegis/analyze`; the verdict the student had on screen at submit is
  persisted alongside the message. Severity-tagged suggestions (CLEAR-grounded
  rubric, 8 kinds) soft-block Send; `Use ideas` POSTs to `/aegis/rewrite`
  for a `gpt-oss-120b` revision of the draft.

Inline citations: replies carry `[n]` badges (naked-digit + filename-form
variants both accepted); the right-rail sources panel reports actually-cited
sources first with a toggle for the uncited remainder.

**Global knowledge** is the one thing in the prompt that is not course
material. `strategy/global-knowledge.json` declares sources (today: the
data-handling policy and a "how Minerva works" note covering which model
answers, how retrieval works, and where this document lives). Each carries
retrieval texts that are embedded once per process with the course's own
embedding model; a source is appended to the system prompt only when the
student's question clears its similarity threshold, with an instruction to
refer the user to its route rather than cite it as a course document. So
"what model are you?" and "who can read my chats?" get grounded answers
without either becoming a document in someone's course.

Classifiers run on the catalog's utility default (seeded `gpt-oss-120b`) at
`reasoning_effort: low` (the previous cheaper `llama3.1-8b` path was deprecated
by Cerebras; everything in the classifier stack collapsed onto gpt-oss as a
result, and low effort keeps the latency profile roughly where it was). Token
spend lands in `workspace_token_usage` under per-feature categories so the daily
USD caps (per-student-per-course + per-owner aggregate) cover Aegis, the
extraction guard, and the writeup phase as cleanly as they cover the main chat
reply. The owner-side view of that spend is the teacher portal's AI usage tab
(`GET /api/teacher/usage`), which reads both ledgers through the same on-read
pricing the caps use.

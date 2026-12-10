//! Agentic research phase for `tool_use_enabled` courses.
//!
//! Runs *before* the writeup phase and is what makes the
//! `tools` checkbox different from the legacy single-pass strategies.
//! Visible to the user as a "thinking" stream: every model token,
//! every tool call, and every tool result is emitted as SSE so the
//! frontend can render a collapsible disclosure under the assistant
//! reply.
//!
//! Two retrieval signals drive context expansion during the loop:
//!
//! 1. **Tool calls** (always on when this module runs): the model
//!    explicitly calls `keyword_search`, `semantic_search`,
//!    `list_documents`, or `get_document_chunks`. Catalog assembled
//!    by `tools::assemble_catalog` from per-course feature flags;
//!    dispatch goes through `tools::dispatch`.
//! 2. **Logprobs** (only when `use_logprobs = true`, i.e. the course's
//!    strategy is `flare`): per-token logprobs are requested on every
//!    research turn. When a sentence boundary fires with one or more
//!    tokens below `logprob_threshold`, the loop synthesises a
//!    follow-up `user` message of the form *"I want to double-check
//!    X. Here are some additional course materials: …"* and appends
//!    the chunks `flare_retrieve` returned for that sentence. The
//!    model then continues with the augmented context. This is the
//!    `flare+tools` combination: the implicit uncertainty signal
//!    augments the explicit tool-calling channel without needing the
//!    restart-with-continuation-prompt machinery the legacy
//!    `flare.rs` path uses (which was needed only because that path
//!    produces user-visible answer text; the research phase produces
//!    thinking-stream text where mid-stream injection is fine).
//!
//! The loop terminates when the model emits `finish_reason="stop"`
//! with no pending tool calls and no FLARE-triggered injection
//! pending, or when any of the safety caps fire
//! (`max_research_turns`, `max_tool_calls`, per-response token cap,
//! a content-repeat detector, or a stream error).

use axum::response::sse::Event;
use futures::StreamExt;
use std::collections::HashSet;
use std::time::Duration;
use tokio::sync::mpsc;

use super::common;
use super::common::{chunk_identity_hash, RagChunk};
use super::responses;
use super::tools::{self, ToolCatalogFlags, ToolDispatchCtx};
use super::{GenerationContext, ThinkingDisclosure};
use crate::error::AppError;

/// Configuration knobs for one research-phase run. `simple+tools` and
/// `flare+tools` differ only by `use_logprobs`.
#[derive(Debug, Clone, Copy)]
pub struct ResearchConfig {
    /// When true, request per-token logprobs and run the
    /// low-confidence sentence detector (the FLARE signal). When
    /// false, the research loop is pure tool calling.
    pub use_logprobs: bool,
    /// Logprob below which a token is "low confidence" (FLARE paper
    /// uses a probability threshold; we use the equivalent log).
    /// Default mirrors the legacy `flare::LOGPROB_THRESHOLD`.
    pub logprob_threshold: f64,
    /// Hard cap on outer-loop iterations. Each iteration issues one
    /// Cerebras request. Multiple tool calls within a single
    /// iteration count as one turn (the model batched them).
    pub max_research_turns: usize,
    /// Hard cap on total tool-call executions across the whole
    /// research phase. Protects against a model that loops on
    /// `keyword_search` forever.
    pub max_tool_calls: usize,
    /// Hard cap on FLARE-driven retrieval injections. Only consulted
    /// when `use_logprobs = true`.
    pub max_flare_injections: usize,
    /// Score threshold passed to FLARE's qdrant lookup for the
    /// low-confidence sentence query.
    pub flare_similarity_threshold: f32,
    /// Wall-clock budget. Protects against a slow model or a stuck
    /// tool dispatch holding up the user-visible thinking stream.
    pub wall_clock_budget: Duration,
    /// Per-request `max_completion_tokens` on each call. OpenAI's
    /// newer models reject the legacy `max_tokens`, which would break
    /// the cross-provider fallback route. Bounded so
    /// every call returns usage statistics in the [DONE] chunk and
    /// the token accounting stays exact.
    pub max_tokens_per_turn: i32,
    /// Idle timeout between consecutive SSE frames from Cerebras
    /// during one research turn. Same role as
    /// `flare::STREAM_IDLE_TIMEOUT`.
    pub stream_idle_timeout: Duration,
    /// Output cap of a Responses round (`responses`). Reasoning counts
    /// against it, so it is far above `max_tokens_per_turn`, which sizes
    /// visible text.
    pub reasoning_max_output_tokens: i32,
    /// Idle timeout of a Responses round. A reasoning model streams
    /// nothing while it thinks, and a flex request may queue first.
    pub reasoning_idle_timeout: Duration,
}

impl ResearchConfig {
    /// Defaults tuned to keep the user-visible thinking stream
    /// snappy without burning context. Tunables that match the
    /// legacy FLARE knobs share their values so behaviour is
    /// comparable.
    pub fn defaults(use_logprobs: bool) -> Self {
        Self {
            use_logprobs,
            logprob_threshold: -2.0,
            max_research_turns: 8,
            max_tool_calls: 12,
            max_flare_injections: 4,
            flare_similarity_threshold: 0.35,
            wall_clock_budget: Duration::from_secs(45),
            max_tokens_per_turn: 1536,
            stream_idle_timeout: Duration::from_secs(60),
            reasoning_max_output_tokens: 16_384,
            reasoning_idle_timeout: Duration::from_secs(300),
        }
    }
}

/// What the research phase produced, consumed by the writeup phase.
#[derive(Debug)]
pub struct ResearchOutput {
    /// Consolidated chunk set: initial seed plus everything tools and
    /// FLARE pulled in. Deduped by `chunk_identity_hash`.
    pub chunks: Vec<RagChunk>,
    /// Concatenation of every thinking token the model emitted.
    /// Persisted on the assistant message alongside `tool_events` so
    /// the frontend's "Thinking" disclosure survives a page refresh.
    pub transcript: String,
    /// Compressed bullet-list summary of the research the model did:
    /// each tool call and its result-size. The writeup system prompt
    /// embeds this so the writeup model can reference what was done.
    pub research_summary: String,
    /// Ordered list of tool calls (name, args, result summary) that
    /// fired during the research phase. Persisted as JSONB on the
    /// message so the post-refresh disclosure can render the same
    /// structured list it showed during streaming.
    pub tool_events: Vec<ToolEventRecord>,
    /// Tokens of every completed research round, per serving route. The
    /// writeup adds its own call to this before the turn is recorded.
    pub usage: super::TurnUsage,
    pub turns: usize,
    pub tool_calls_executed: usize,
    pub flare_injections: usize,
    pub stop_reason: ResearchStopReason,
    /// Wall-clock duration of the research phase, in milliseconds.
    /// Persisted on the message so the frontend's "Thinking"
    /// disclosure can render "Thought for Ns" on past messages, not
    /// just the one currently streaming.
    pub duration_ms: i64,
    /// A credit transfer turn's corpus with every plan `get_plan` pulled
    /// in, for the writeup and the check of its reply. `None` in every
    /// other kind.
    pub corpus: Option<super::credit_transfer::Corpus>,
}

/// One tool-call record persisted on the message. Mirrors the
/// `{type:"tool_call"} + {type:"tool_result"}` SSE pair the frontend
/// receives during streaming, collapsed into a single row, plus the
/// raw tool result so a curious user can click any call and see
/// exactly what came back.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolEventRecord {
    pub name: String,
    /// JSON-parsed args (so the frontend doesn't have to re-parse a
    /// nested JSON-string). Falls back to `null` if the model emitted
    /// malformed JSON for arguments.
    pub args: serde_json::Value,
    /// Short human-readable summary of the tool result (e.g. "3
    /// results", "error: bad_args"). Matches what the `tool_result`
    /// SSE event carries; used as the closed-state label.
    pub result_summary: String,
    /// The raw JSON payload the tool returned to the model, parsed
    /// back into a `Value` so the frontend can pretty-print it on
    /// click. Already truncated by the dispatcher to fit
    /// `MAX_TOOL_RESULT_BYTES`. `null` only when JSON parsing of the
    /// dispatcher output itself failed (rare; the dispatcher emits
    /// valid JSON by construction).
    pub result: serde_json::Value,
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum ResearchStopReason {
    Completed,
    HitMaxTurns,
    HitMaxToolCalls,
    HitMaxFlareInjections,
    TokenCapReached,
    WallClockBudgetExceeded,
    StreamError(String),
}

/// SSE event helpers. Defined here so the protocol contract lives next
/// to the only producer; `chat.rs` adds nothing new on its side.
async fn emit_thinking_token(tx: &mpsc::Sender<Result<Event, AppError>>, token: &str) {
    let _ = tx
        .send(Ok(Event::default().data(
            serde_json::json!({"type": "thinking_token", "token": token}).to_string(),
        )))
        .await;
}

pub(super) async fn emit_tool_call(
    tx: &mpsc::Sender<Result<Event, AppError>>,
    name: &str,
    args: &serde_json::Value,
) {
    let _ = tx
        .send(Ok(Event::default().data(
            serde_json::json!({"type": "tool_call", "name": name, "args": args}).to_string(),
        )))
        .await;
}

pub(super) async fn emit_tool_result(
    tx: &mpsc::Sender<Result<Event, AppError>>,
    name: &str,
    summary: &str,
    result: &serde_json::Value,
) {
    let _ = tx
        .send(Ok(Event::default().data(
            serde_json::json!({
                "type": "tool_result",
                "name": name,
                "result_summary": summary,
                "result": result,
            })
            .to_string(),
        )))
        .await;
}

async fn emit_thinking_done(tx: &mpsc::Sender<Result<Event, AppError>>, duration_ms: i64) {
    let _ = tx
        .send(Ok(Event::default().data(
            serde_json::json!({"type": "thinking_done", "duration_ms": duration_ms}).to_string(),
        )))
        .await;
}

/// One-shot signal that the extraction guard fired on this turn, so
/// the research trace is not the student's to read. Emitted on every
/// guarded turn regardless of viewer; what follows it differs. For a
/// student (`ThinkingDisclosure::Withheld`) it arrives *instead of*
/// the usual `thinking_token` / `tool_call` / `tool_result` events and
/// the frontend renders a placeholder disclosure. For a teacher
/// (`Revealed`) those events still follow and the marker only tells
/// the frontend to label the disclosure as hidden from the student.
/// The closing `thinking_done` fires either way so the frontend's
/// research-vs-writeup state machine stays consistent across guarded
/// and non-guarded turns.
pub(super) async fn emit_thinking_hidden(tx: &mpsc::Sender<Result<Event, AppError>>) {
    let _ = tx
        .send(Ok(Event::default().data(
            serde_json::json!({"type": "thinking_hidden"}).to_string(),
        )))
        .await;
}

/// Entry point. Drives the research loop until it hits `stop` (or a
/// cap), then returns the accumulated chunks + transcript for the
/// writeup phase.
///
/// `orphaned_doc_ids` is the per-turn set of soft-orphaned documents
/// (Moodle activity edited / deleted upstream). It's threaded into every
/// retrieval primitive that the research loop can drive: model-issued
/// `semantic_search` / `keyword_search` tool calls AND mid-stream FLARE
/// injections, so stale chunks never resurface no matter which path
/// the model takes. The caller (currently `tool_use::run`) pre-fetches
/// it once via `documents::orphaned_doc_ids` and reuses it for the
/// strategy's own seed retrieval too.
///
/// `disclosure` is the extraction-guard gate. On a guarded turn the
/// research loop runs server-side as normal either way (tools
/// dispatch, chunks accumulate, transcript builds up for the teacher
/// audit trail and the post-generation output check), and a one-shot
/// `{"type":"thinking_hidden"}` event is emitted at the start so the
/// frontend knows the guard fired. What changes is the trace: when
/// the viewer is the student (`Withheld`) the `thinking_token` /
/// `tool_call` / `tool_result` events are dropped on the floor and
/// the frontend renders a placeholder; when the viewer teaches the
/// course (`Revealed`) they stream as usual and the frontend labels
/// the disclosure as hidden-from-the-student. The closing
/// `thinking_done` event fires in all three cases so the frontend's
/// research/writeup state machine stays consistent.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    ctx: &GenerationContext,
    config: ResearchConfig,
    catalog_flags: ToolCatalogFlags,
    initial_chunks: Vec<RagChunk>,
    per_response_token_cap: i64,
    orphaned_doc_ids: &std::collections::HashSet<String>,
    disclosure: ThinkingDisclosure,
    tx: &mpsc::Sender<Result<Event, AppError>>,
) -> ResearchOutput {
    let started_at = std::time::Instant::now();
    let http_client = reqwest::Client::new();
    let collection_name =
        minerva_pipeline::pipeline::collection_name(ctx.workspace_id, ctx.embedding_version);

    // Tell the frontend up front that the disclosure should render
    // as a placeholder for this turn. Done before any other SSE
    // emit so the placeholder shows the instant research starts,
    // not after the first would-be `thinking_token` would have
    // landed.
    if disclosure.guarded() {
        emit_thinking_hidden(tx).await;
    }

    let dispatch_ctx = ToolDispatchCtx {
        http_client: &http_client,
        openai_api_key: &ctx.openai_api_key,
        fastembed: &ctx.fastembed,
        reranker: &ctx.reranker,
        reranker_model: &ctx.reranker_model,
        reranking_enabled: ctx.reranking_enabled,
        qdrant: &ctx.qdrant,
        db: &ctx.db,
        collection_name: &collection_name,
        embedding_provider: &ctx.embedding_provider,
        embedding_model: &ctx.embedding_model,
        workspace_id: ctx.workspace_id,
        min_score: ctx.min_score,
        orphaned_doc_ids,
    };

    // A credit transfer turn also gets the plan tools, which grow its
    // own copy of the corpus; the prompt is rebuilt from it every round.
    let mut corpus = ctx.corpus.clone();
    let mut catalog = tools::assemble_catalog(catalog_flags);
    if corpus.is_some() {
        catalog.extend(super::credit_transfer::tool_specs());
    }

    // Chunk accumulator: starts with the caller-provided seed and
    // grows monotonically as tool calls and FLARE retrievals
    // contribute new chunks. Dedup is `chunk_identity_hash`-based to
    // avoid O(n) `Vec::contains` work on every push.
    let mut chunks = initial_chunks;
    let mut chunk_hashes: HashSet<u64> = chunks.iter().map(chunk_identity_hash).collect();

    // Conversation state. The system prompt is rebuilt every turn so
    // newly added chunks land in the next request. Assistant + tool
    // messages accumulate across turns; the initial user query is
    // the last entry in `history` from the chat route.
    let mut history_messages = common::build_chat_messages("", ctx.history.as_slice());
    // Drop the empty system placeholder; we rebuild per turn.
    if matches!(
        history_messages
            .first()
            .and_then(|m| m.get("role").and_then(|r| r.as_str())),
        Some("system")
    ) {
        history_messages.remove(0);
    }
    // Append the just-arrived user content (chat route puts it in
    // `user_content` rather than `history`).
    history_messages.push(serde_json::json!({
        "role": "user",
        "content": ctx.user_content.clone(),
    }));

    let mut transcript = String::new();
    let mut tool_log: Vec<ToolLogEntry> = Vec::new();
    // Records the public-facing tool-call list persisted on the
    // message. Parallel to `tool_log` (which is the compressed,
    // model-facing summary): same calls, different shape.
    let mut tool_events: Vec<ToolEventRecord> = Vec::new();
    let mut usage = super::TurnUsage::with_research_phase();
    let mut turns: usize = 0;
    let mut tool_calls_executed: usize = 0;
    let mut flare_injections: usize = 0;
    let mut recent_tool_call_args: HashSet<u64> = HashSet::new();

    let stop_reason = loop {
        if turns >= config.max_research_turns {
            tracing::info!(
                "research: hit max_research_turns ({}), handing off to writeup",
                config.max_research_turns
            );
            break ResearchStopReason::HitMaxTurns;
        }
        if tool_calls_executed >= config.max_tool_calls {
            tracing::info!(
                "research: hit max_tool_calls ({}), handing off to writeup",
                config.max_tool_calls
            );
            break ResearchStopReason::HitMaxToolCalls;
        }
        let tokens_so_far =
            (usage.prompt_tokens() as i64).saturating_add(usage.completion_tokens() as i64);
        if tokens_so_far >= per_response_token_cap {
            tracing::warn!(
                "research: per-response token cap hit ({} >= {}), handing off to writeup",
                tokens_so_far,
                per_response_token_cap
            );
            break ResearchStopReason::TokenCapReached;
        }
        if started_at.elapsed() > config.wall_clock_budget {
            tracing::warn!(
                "research: wall-clock budget {}s exceeded after turn {}, handing off",
                config.wall_clock_budget.as_secs(),
                turns
            );
            break ResearchStopReason::WallClockBudgetExceeded;
        }
        turns += 1;

        let system = build_research_system_prompt(ctx, &chunks, corpus.as_ref());

        let outcome = match stream_research_turn(
            &http_client,
            ctx,
            &config,
            &system,
            &history_messages,
            &catalog,
            tx,
            &mut transcript,
            disclosure,
        )
        .await
        {
            Ok(o) => o,
            Err(e) => {
                tracing::error!("research: stream error: {}", e);
                break ResearchStopReason::StreamError(e);
            }
        };

        usage.add_research(
            &outcome.model,
            &outcome.provider,
            outcome.prompt_tokens,
            outcome.completion_tokens,
        );

        // Persist the assistant turn in the conversation so the model
        // sees its own prior content on the next turn. Tool calls are
        // attached to the assistant message per OpenAI's protocol.
        let mut assistant_msg = serde_json::json!({"role": "assistant"});
        if !outcome.content.is_empty() {
            assistant_msg["content"] = serde_json::Value::String(outcome.content.clone());
        } else {
            // Cerebras (and OpenAI) accept content=null when the
            // turn is purely tool-calls; some libraries are stricter.
            // Use empty-string for the safer wire form.
            assistant_msg["content"] = serde_json::Value::String(String::new());
        }
        if !outcome.tool_calls.is_empty() {
            let calls: Vec<serde_json::Value> = outcome
                .tool_calls
                .iter()
                .map(|c| {
                    serde_json::json!({
                        "id": c.id,
                        "type": "function",
                        "function": {"name": c.name, "arguments": c.arguments},
                    })
                })
                .collect();
            assistant_msg["tool_calls"] = serde_json::Value::Array(calls);
        }
        // A Responses round's own items (its encrypted reasoning among
        // them) ride along so the next round replays them verbatim.
        if let Some(items) = &outcome.output_items {
            assistant_msg[responses::OUTPUT_ITEMS_KEY] = serde_json::Value::Array(items.clone());
        }
        history_messages.push(assistant_msg);

        // Execute pending tool calls.
        if !outcome.tool_calls.is_empty() {
            for call in &outcome.tool_calls {
                if tool_calls_executed >= config.max_tool_calls {
                    break;
                }

                // Duplicate-call short-circuit: if this exact
                // (name, args) pair was executed earlier in the
                // research phase, return a "you already called
                // this" stub rather than re-running the tool. Costs
                // less than a real call and nudges the model to
                // either accept the existing result or refine.
                let dup_hash = hash_tool_call(&call.name, &call.arguments);
                let model_message = if !recent_tool_call_args.insert(dup_hash) {
                    serde_json::json!({
                        "error": "duplicate_call",
                        "message": format!(
                            "You already called {} with these arguments this turn. Use the prior result, or refine.",
                            call.name
                        ),
                    })
                    .to_string()
                } else {
                    let args_value: serde_json::Value =
                        serde_json::from_str(&call.arguments).unwrap_or(serde_json::Value::Null);
                    // emit_* gated on the guard's suppression flag so
                    // we never leak the model's tool calls / results
                    // to a student on a guarded turn. Dispatch and
                    // tool_events accumulation still happen so the
                    // teacher dashboard's audit trail is preserved
                    // and the writeup phase still sees the chunks.
                    if !disclosure.withheld() {
                        emit_tool_call(tx, &call.name, &args_value).await;
                    }
                    let dispatched = match corpus.as_mut() {
                        Some(c) if super::credit_transfer::is_tool(&call.name) => {
                            super::credit_transfer::run_tool(ctx, c, &call.name, &call.arguments)
                                .await
                                .map(|model_message| tools::ToolOutcome {
                                    chunks: Vec::new(),
                                    model_message,
                                })
                        }
                        _ => {
                            tools::dispatch(
                                &call.name,
                                &call.arguments,
                                &dispatch_ctx,
                                catalog_flags,
                            )
                            .await
                        }
                    };
                    match dispatched {
                        Ok(outcome) => {
                            tool_log.push(ToolLogEntry {
                                name: call.name.clone(),
                                args: call.arguments.clone(),
                                result_size: outcome.model_message.len(),
                                chunks_returned: outcome.chunks.len(),
                            });
                            for c in outcome.chunks {
                                if chunk_hashes.insert(chunk_identity_hash(&c)) {
                                    chunks.push(c);
                                }
                            }
                            let summary = summarise_for_event(&outcome.model_message);
                            let result_value: serde_json::Value =
                                serde_json::from_str(&outcome.model_message)
                                    .unwrap_or(serde_json::Value::Null);
                            if !disclosure.withheld() {
                                emit_tool_result(tx, &call.name, &summary, &result_value).await;
                            }
                            tool_events.push(ToolEventRecord {
                                name: call.name.clone(),
                                args: args_value.clone(),
                                result_summary: summary,
                                result: result_value,
                            });
                            outcome.model_message
                        }
                        Err(err) => {
                            tracing::warn!("research: tool {} failed: {:?}", call.name, err);
                            let msg = err.to_tool_message();
                            let summary = summarise_for_event(&msg);
                            let result_value: serde_json::Value =
                                serde_json::from_str(&msg).unwrap_or(serde_json::Value::Null);
                            if !disclosure.withheld() {
                                emit_tool_result(tx, &call.name, &summary, &result_value).await;
                            }
                            tool_events.push(ToolEventRecord {
                                name: call.name.clone(),
                                args: serde_json::from_str(&call.arguments)
                                    .unwrap_or(serde_json::Value::Null),
                                result_summary: summary,
                                result: result_value,
                            });
                            msg
                        }
                    }
                };

                history_messages.push(serde_json::json!({
                    "role": "tool",
                    "tool_call_id": call.id,
                    "content": model_message,
                }));
                tool_calls_executed += 1;
            }
            // Tool calls drove this turn; loop back so the model can
            // react to the results. Do NOT also fire a FLARE
            // injection on the same turn ; let the next turn see the
            // tool results first.
            continue;
        }

        // No tool calls. Either the model finished (`stop`) or hit
        // its per-turn token cap (`length`). Inspect the FLARE
        // signal first: if a low-confidence sentence was captured
        // and we still have budget for an injection, do a server-
        // side retrieve and append a synthetic user message with
        // the chunks. Then continue the loop.
        if let Some(sentence) = outcome.low_confidence_sentence {
            if flare_injections < config.max_flare_injections {
                let new_chunks = common::rag_lookup(
                    &http_client,
                    &ctx.openai_api_key,
                    &ctx.fastembed,
                    &ctx.reranker,
                    ctx.reranking_enabled,
                    &ctx.reranker_model,
                    &ctx.qdrant,
                    &collection_name,
                    &sentence,
                    ctx.max_chunks,
                    config.flare_similarity_threshold.max(ctx.min_score),
                    &ctx.embedding_provider,
                    &ctx.embedding_model,
                    orphaned_doc_ids,
                )
                .await;
                let mut added = 0usize;
                for c in &new_chunks {
                    if chunk_hashes.insert(chunk_identity_hash(c)) {
                        chunks.push(c.clone());
                        added += 1;
                    }
                }
                if added > 0 {
                    flare_injections += 1;
                    let bullets: String = new_chunks
                        .iter()
                        .take(ctx.max_chunks as usize)
                        .map(|c| {
                            format!(
                                "- [{}] {}",
                                c.filename,
                                c.text.chars().take(400).collect::<String>()
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    let injection = format!(
                        "Some additional course materials related to your last point follow. Use them to refine your thinking before continuing.\n\n{}",
                        bullets
                    );
                    history_messages.push(serde_json::json!({
                        "role": "user",
                        "content": injection,
                    }));

                    // Surface the FLARE-driven retrieval as a tool
                    // event so it shows up in the frontend's
                    // disclosure right alongside model-initiated
                    // calls. From the user's perspective FLARE IS a
                    // retrieval ; only difference is the server
                    // triggered it on a low-confidence sentence
                    // rather than the model explicitly asking for
                    // it. The reserved `flare_auto_retrieve` name is
                    // outside the published tool catalog so the
                    // model won't confuse it with one of its own
                    // tools.
                    let trimmed_sentence: String = sentence.chars().take(160).collect();
                    let flare_args = serde_json::json!({
                        "sentence": trimmed_sentence,
                        "trigger": "low_confidence_token",
                    });
                    let result_chunks: Vec<serde_json::Value> = new_chunks
                        .iter()
                        .take(ctx.max_chunks as usize)
                        .map(|c| {
                            serde_json::json!({
                                "filename": c.filename,
                                "text": c.text,
                            })
                        })
                        .collect();
                    let result_value = serde_json::Value::Array(result_chunks);
                    let summary = format!("{} chunks added", added);
                    if !disclosure.withheld() {
                        emit_tool_call(tx, "flare_auto_retrieve", &flare_args).await;
                        emit_tool_result(tx, "flare_auto_retrieve", &summary, &result_value).await;
                    }
                    tool_events.push(ToolEventRecord {
                        name: "flare_auto_retrieve".to_string(),
                        args: flare_args,
                        result_summary: summary,
                        result: result_value,
                    });
                    continue;
                }
                // Retrieval found nothing new; fall through to break.
            } else {
                tracing::info!(
                    "research: hit max_flare_injections ({}), not injecting again",
                    config.max_flare_injections
                );
                break ResearchStopReason::HitMaxFlareInjections;
            }
        }

        // Nothing left to do. Hand off to writeup.
        break ResearchStopReason::Completed;
    };

    let duration_ms = started_at.elapsed().as_millis() as i64;
    emit_thinking_done(tx, duration_ms).await;

    let research_summary = render_summary(&tool_log, flare_injections);

    ResearchOutput {
        chunks,
        transcript,
        research_summary,
        tool_events,
        usage,
        turns,
        tool_calls_executed,
        flare_injections,
        stop_reason,
        duration_ms,
        corpus,
    }
}

// Internals

#[derive(Debug)]
struct ToolLogEntry {
    name: String,
    args: String,
    result_size: usize,
    chunks_returned: usize,
}

#[derive(Debug)]
struct TurnOutcome {
    content: String,
    tool_calls: Vec<PendingToolCall>,
    /// First captured low-confidence sentence (only populated when
    /// `use_logprobs = true`). Read by the outer loop to decide
    /// whether to inject a FLARE retrieval.
    low_confidence_sentence: Option<String>,
    prompt_tokens: i32,
    completion_tokens: i32,
    /// Model + provider id that served this round: the course's model,
    /// or a fallback route when the primary request failed.
    model: String,
    provider: String,
    /// The round's Responses output items (encrypted reasoning, calls,
    /// text) to replay next round; `None` for a chat-completions round.
    output_items: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Clone)]
struct PendingToolCall {
    id: String,
    name: String,
    /// JSON-string form, exactly as the model emitted. We pass this
    /// to `tools::dispatch` verbatim and also stash it on the
    /// assistant message we persist to history.
    arguments: String,
}

fn build_research_system_prompt(
    ctx: &GenerationContext,
    chunks: &[RagChunk],
    corpus: Option<&super::credit_transfer::Corpus>,
) -> String {
    let frame = common::PromptFrame {
        carryover: ctx.carryover.as_deref(),
        corpus,
    };
    let base = common::build_system_prompt(&ctx.course_name, &ctx.custom_prompt, chunks, frame);
    if corpus.is_some() {
        return format!(
            "{base}\n\n## Research phase (you are the FIRST of two agents)\n\
            You are the RESEARCH agent in a two-step pipeline. A separate WRITEUP \n\
            agent composes the reply the staff member sees, using what you gather \n\
            here. They will never read this phase.\n\
            \n\
            The DSV course plans in your instructions are only what an opening \n\
            search found; they are not every plan that may correspond. When the \n\
            files are to be compared with DSV courses, call `search_plans` for each \n\
            external course and each distinct topic it covers (try Swedish and \n\
            English wording), and `get_plan` every plan that may overlap so the \n\
            reply can compare it. Use `keyword_search`, `semantic_search`, \n\
            `list_documents` and `get_document_chunks` for rules and anything else \n\
            your instructions do not settle. Then emit a SHORT bulleted handoff: \n\
            at most 5 bullets, one fact each, no prose.\n\
            \n\
            Never write the staff-facing reply here.",
        );
    }
    format!(
        "{base}\n\n## Research phase (you are the FIRST of two agents)\n\
        You are the RESEARCH agent in a two-step pipeline. A separate WRITEUP \
        agent will compose the actual reply to the student afterwards, using \
        the materials you gather here. The student will NEVER see what you \
        write in this phase. Your job is to prepare context for the writeup \
        agent, not to talk to the student.\n\
        \n\
        How to do that:\n\
        1. Decide what the question needs that the `## Course materials` \
           section above doesn't already cover.\n\
        2. Call tools (`keyword_search`, `semantic_search`, `list_documents`, \
           `get_document_chunks`) to fetch missing facts. Be deliberate: \
           don't call a tool just to look busy.\n\
        3. When you have enough, emit a SHORT bulleted handoff for the writeup \
           agent. Aim for at most 5 bullets, one fact each. No prose, no \
           greetings, no apology, no \"I'll do my best\". Just the facts the \
           writeup agent needs.\n\
        \n\
        If the question is trivial or social (greeting, thanks, clarification) \
        and needs no extra context, emit ONE short line saying so and stop. \
        Do not call tools you don't need.\n\
        \n\
        Never write the student-facing reply here. The writeup agent will \
        handle tone, structure, pedagogy, and formatting. You only handle \
        facts.",
    )
}

/// A chat-completions round's messages. Responses output items are
/// dropped: a chat-completions provider rejects unknown fields.
fn compose_messages(system_prompt: &str, history: &[serde_json::Value]) -> Vec<serde_json::Value> {
    let mut out = Vec::with_capacity(history.len() + 1);
    out.push(serde_json::json!({"role": "system", "content": system_prompt}));
    out.extend(responses::strip_output_items(history));
    out
}

/// Hash `(name, normalized_args)` for duplicate-tool-call detection.
fn hash_tool_call(name: &str, args: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut h);
    args.hash(&mut h);
    h.finish()
}

fn summarise_for_event(model_message: &str) -> String {
    // Try to parse the message as JSON and extract a useful one-liner.
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(model_message) {
        if let Some(err) = value.get("error").and_then(|e| e.as_str()) {
            return format!("error: {}", err);
        }
        if let Some(arr) = value.as_array() {
            return format!("{} results", arr.len());
        }
        if let Some(obj) = value.as_object() {
            if let Some(arr) = obj.get("results").and_then(|r| r.as_array()) {
                let dropped = obj
                    .get("truncated_omitted")
                    .and_then(|t| t.as_u64())
                    .unwrap_or(0);
                if dropped > 0 {
                    return format!("{} results ({} more omitted)", arr.len(), dropped);
                }
                return format!("{} results", arr.len());
            }
        }
    }
    let trimmed: String = model_message.chars().take(120).collect();
    if model_message.len() > trimmed.len() {
        format!("{}…", trimmed)
    } else {
        trimmed
    }
}

fn render_summary(tool_log: &[ToolLogEntry], flare_injections: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    for entry in tool_log {
        let args_short: String = entry.args.chars().take(80).collect();
        lines.push(format!(
            "- {}({}) -> {} chunks (result size {} bytes)",
            entry.name, args_short, entry.chunks_returned, entry.result_size
        ));
    }
    if flare_injections > 0 {
        lines.push(format!(
            "- (server-side) FLARE-driven retrieval x{} on low-confidence sentences",
            flare_injections
        ));
    }
    if lines.is_empty() {
        "No tool calls or retrievals fired during research.".to_string()
    } else {
        lines.join("\n")
    }
}

/// One research round. Tries the workspace's model, then each fallback
/// route, building each route's own request: OpenAI's Responses API for
/// OpenAI (tools with reasoning, see `responses`), chat completions for
/// every other provider.
#[allow(clippy::too_many_arguments)]
async fn stream_research_turn(
    http_client: &reqwest::Client,
    ctx: &GenerationContext,
    config: &ResearchConfig,
    system: &str,
    history: &[serde_json::Value],
    catalog: &[serde_json::Value],
    tx: &mpsc::Sender<Result<Event, AppError>>,
    transcript: &mut String,
    disclosure: ThinkingDisclosure,
) -> Result<TurnOutcome, String> {
    let mut routes: Vec<(&str, &str, &str, &str)> = vec![(
        ctx.provider.id(),
        ctx.chat_base_url.as_str(),
        ctx.chat_api_key.as_str(),
        ctx.model.as_str(),
    )];
    for route in &ctx.fallback_routes {
        if let Some((url, key)) = route.provider.openai_endpoint() {
            routes.push((route.provider.id(), url, key, route.model.as_str()));
        }
    }

    let mut errors: Vec<String> = Vec::new();
    for (provider_id, url, key, model) in routes {
        if let Some(previous) = errors.last() {
            tracing::warn!(
                primary_provider = ctx.provider.id(),
                primary_model = %ctx.model,
                fallback_provider = provider_id,
                fallback_model = %model,
                error = %previous,
                "research request failed; trying fallback route"
            );
        }
        let served_by = (model.to_string(), provider_id.to_string());
        let streamed = transcript.len();
        let round = if responses::uses_responses_api(provider_id) {
            let body = responses::build_body(
                model,
                system,
                history,
                catalog,
                config.reasoning_max_output_tokens,
            );
            let responses_url = responses::responses_url(url);
            let mut sent =
                common::openai_chat_request(http_client, provider_id, &responses_url, key, &body)
                    .await;
            // A reasoning summary is a progress display, not the point
            // of the round: an endpoint that refuses it gets the same
            // request without one, rather than the whole round failing
            // over to a route with no reasoning at all.
            if let Err(e) = &sent {
                if responses::refused_the_summary(e) {
                    tracing::info!(
                        provider = provider_id,
                        model = %model,
                        "reasoning summaries refused; asking for none from here on"
                    );
                    responses::remember_summary_refused();
                    sent = common::openai_chat_request(
                        http_client,
                        provider_id,
                        &responses_url,
                        key,
                        &responses::without_summary(&body),
                    )
                    .await;
                }
            }
            match sent {
                Ok(response) => {
                    read_responses_round(response, config, tx, transcript, disclosure, served_by)
                        .await
                }
                Err(e) => Err(e),
            }
        } else {
            let mut body = serde_json::json!({
                "model": model,
                "messages": compose_messages(system, history),
                "temperature": ctx.temperature,
                "stream": true,
                "max_completion_tokens": config.max_tokens_per_turn,
                "tools": catalog,
                "tool_choice": "auto",
                "stream_options": { "include_usage": true },
            });
            if config.use_logprobs {
                body["logprobs"] = serde_json::Value::Bool(true);
                body["top_logprobs"] = serde_json::Value::Number(1.into());
            }
            match common::openai_chat_request(http_client, provider_id, url, key, &body).await {
                Ok(response) => {
                    read_chat_round(response, config, tx, transcript, disclosure, served_by).await
                }
                Err(e) => Err(e),
            }
        };
        match round {
            // A refused request, or a round that failed before showing
            // anything (flex capacity, an upstream error event), is a
            // failed route; a round that failed mid-answer ends research.
            Err(e) if transcript.len() == streamed => {
                errors.push(format!("{provider_id}/{model}: {e}"))
            }
            result => return result,
        }
    }
    Err(format!("all research routes failed: {}", errors.join("; ")))
}

/// Server-sent events as lines, across chunk and UTF-8 boundaries.
#[derive(Default)]
struct SseLines {
    carry: Vec<u8>,
    buffer: String,
}

impl SseLines {
    fn push(&mut self, chunk: &[u8]) {
        self.carry.extend_from_slice(chunk);
        let valid = match std::str::from_utf8(&self.carry) {
            Ok(_) => self.carry.len(),
            Err(e) => e.valid_up_to(),
        };
        if valid > 0 {
            self.buffer.push_str(
                std::str::from_utf8(&self.carry[..valid]).expect("prefix was UTF-8 validated"),
            );
            self.carry.drain(..valid);
        }
    }

    fn next_line(&mut self) -> Option<String> {
        let end = self.buffer.find('\n')?;
        let line = self.buffer[..end].trim().to_string();
        self.buffer.drain(..=end);
        Some(line)
    }
}

/// Read a Responses round: visible text streams as the thinking trace,
/// the calls, the items to replay and the usage arrive with the final event.
async fn read_responses_round(
    response: reqwest::Response,
    config: &ResearchConfig,
    tx: &mpsc::Sender<Result<Event, AppError>>,
    transcript: &mut String,
    disclosure: ThinkingDisclosure,
    served_by: (String, String),
) -> Result<TurnOutcome, String> {
    let mut stream = response.bytes_stream();
    let mut lines = SseLines::default();
    let mut content = String::new();
    loop {
        let next = tokio::time::timeout(config.reasoning_idle_timeout, stream.next())
            .await
            .map_err(|_| {
                format!(
                    "Responses stream idle timeout ({}s)",
                    config.reasoning_idle_timeout.as_secs()
                )
            })?;
        match next {
            Some(Ok(chunk)) => lines.push(&chunk),
            Some(Err(e)) => return Err(format!("Stream error: {e}")),
            None => return Err("Responses stream ended before the round completed".into()),
        }
        while let Some(line) = lines.next_line() {
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let Ok(event) = serde_json::from_str::<serde_json::Value>(data.trim()) else {
                continue;
            };
            match responses::parse_event(&event) {
                responses::StreamEvent::Text(delta) => {
                    content.push_str(&delta);
                    transcript.push_str(&delta);
                    if !disclosure.withheld() {
                        emit_thinking_token(tx, &delta).await;
                    }
                }
                // Shown as it arrives, never kept: a round that only
                // calls tools writes no text at all, so this is the
                // whole of what the disclosure has to show while the
                // model works.
                responses::StreamEvent::Reasoning(delta) => {
                    if !disclosure.withheld() {
                        emit_thinking_token(tx, &delta).await;
                    }
                }
                responses::StreamEvent::Done(round) => {
                    return Ok(TurnOutcome {
                        content,
                        tool_calls: round
                            .calls
                            .into_iter()
                            .map(|c| PendingToolCall {
                                id: c.call_id,
                                name: c.name,
                                arguments: c.arguments,
                            })
                            .collect(),
                        low_confidence_sentence: None,
                        prompt_tokens: round.input_tokens,
                        completion_tokens: round.output_tokens,
                        model: served_by.0,
                        provider: served_by.1,
                        output_items: Some(round.items),
                    });
                }
                responses::StreamEvent::Failed(message) => return Err(message),
                responses::StreamEvent::Other => {}
            }
        }
    }
}

/// Read a chat-completions round: content and tool-call deltas, the FLARE
/// logprob signal, and the usage in the final chunk.
async fn read_chat_round(
    response: reqwest::Response,
    config: &ResearchConfig,
    tx: &mpsc::Sender<Result<Event, AppError>>,
    transcript: &mut String,
    disclosure: ThinkingDisclosure,
    served_by: (String, String),
) -> Result<TurnOutcome, String> {
    let mut stream = response.bytes_stream();
    let mut lines = SseLines::default();

    let mut content = String::new();
    let mut sentence_buffer = String::new();
    let mut sentence_has_low_confidence = false;
    let mut first_low_confidence_sentence: Option<String> = None;
    let mut prompt_tokens = 0i32;
    let mut completion_tokens = 0i32;

    // Tool-call accumulator. Cerebras (like OpenAI) streams tool_calls
    // as a sequence of deltas, each keyed by `index`. We assemble them
    // here so the caller gets a clean `Vec<PendingToolCall>`.
    let mut tool_call_acc: Vec<PartialToolCall> = Vec::new();

    loop {
        let next = match tokio::time::timeout(config.stream_idle_timeout, stream.next()).await {
            Ok(n) => n,
            Err(_) => {
                return Err(format!(
                    "Chat stream idle timeout ({}s)",
                    config.stream_idle_timeout.as_secs()
                ));
            }
        };
        let chunk = match next {
            Some(Ok(c)) => c,
            Some(Err(e)) => return Err(format!("Stream error: {}", e)),
            None => break,
        };
        lines.push(&chunk);

        while let Some(line) = lines.next_line() {
            if line == "data: [DONE]" {
                let tool_calls: Vec<PendingToolCall> = tool_call_acc
                    .into_iter()
                    .filter_map(|p| p.finish())
                    .collect();
                return Ok(TurnOutcome {
                    content,
                    tool_calls,
                    low_confidence_sentence: first_low_confidence_sentence,
                    prompt_tokens,
                    completion_tokens,
                    model: served_by.0,
                    provider: served_by.1,
                    output_items: None,
                });
            }
            let Some(data) = line.strip_prefix("data: ") else {
                continue;
            };
            let Ok(parsed) = serde_json::from_str::<serde_json::Value>(data) else {
                continue;
            };
            if let Some(err) = parsed.get("error") {
                let msg = err["message"]
                    .as_str()
                    .unwrap_or("unknown error")
                    .to_string();
                return Err(msg);
            }
            if let Some(usage) = parsed.get("usage") {
                if !usage.is_null() {
                    prompt_tokens = usage["prompt_tokens"].as_i64().unwrap_or(0) as i32;
                    completion_tokens = usage["completion_tokens"].as_i64().unwrap_or(0) as i32;
                }
            }
            let Some(choice) = parsed["choices"].get(0) else {
                continue;
            };

            // Reasoning delta: a round that only calls tools writes no
            // content at all, so without this the disclosure is a list
            // of tool rows and the model's own thinking is invisible.
            // Shown, never kept: `transcript` is the research agent's
            // handoff to the writeup and what is persisted, and raw
            // reasoning belongs in neither.
            if !disclosure.withheld() {
                if let Some(reasoning) = ["reasoning", "reasoning_content"]
                    .iter()
                    .find_map(|k| choice["delta"][k].as_str())
                    .filter(|t| !t.is_empty())
                {
                    emit_thinking_token(tx, reasoning).await;
                }
            }

            // Content delta: forward to client, accumulate, FLARE check.
            if let Some(delta_content) = choice["delta"]["content"].as_str() {
                if !delta_content.is_empty() {
                    content.push_str(delta_content);
                    // `transcript` keeps accumulating server-side even
                    // when we suppress the live emit ; the teacher
                    // dashboard reads it through the persisted column,
                    // and the post-generation output check (writeup +
                    // intercept_reply) needs it intact server-side
                    // even if the student never sees the prose.
                    transcript.push_str(delta_content);
                    sentence_buffer.push_str(delta_content);
                    if !disclosure.withheld() {
                        emit_thinking_token(tx, delta_content).await;
                    }

                    if config.use_logprobs {
                        if let Some(logprobs_content) = choice["logprobs"]["content"].as_array() {
                            for lp in logprobs_content {
                                if let Some(logprob) = lp["logprob"].as_f64() {
                                    if logprob < config.logprob_threshold {
                                        sentence_has_low_confidence = true;
                                    }
                                }
                            }
                        }
                        if is_sentence_boundary(&sentence_buffer) {
                            if sentence_has_low_confidence
                                && first_low_confidence_sentence.is_none()
                            {
                                first_low_confidence_sentence = Some(sentence_buffer.clone());
                            }
                            sentence_buffer.clear();
                            sentence_has_low_confidence = false;
                        }
                    }
                }
            }

            // Tool-call delta: accumulate per index.
            if let Some(tool_call_deltas) = choice["delta"]["tool_calls"].as_array() {
                for tcd in tool_call_deltas {
                    let idx = tcd["index"].as_u64().unwrap_or(0) as usize;
                    while tool_call_acc.len() <= idx {
                        tool_call_acc.push(PartialToolCall::default());
                    }
                    let p = &mut tool_call_acc[idx];
                    if let Some(id) = tcd["id"].as_str() {
                        p.id.push_str(id);
                    }
                    if let Some(name) = tcd["function"]["name"].as_str() {
                        p.name.push_str(name);
                    }
                    if let Some(args) = tcd["function"]["arguments"].as_str() {
                        p.arguments.push_str(args);
                    }
                }
            }
        }
    }

    // Stream closed without [DONE] (rare); return what we have so the
    // outer loop can treat it as a natural turn end.
    let tool_calls: Vec<PendingToolCall> = tool_call_acc
        .into_iter()
        .filter_map(|p| p.finish())
        .collect();
    Ok(TurnOutcome {
        content,
        tool_calls,
        low_confidence_sentence: first_low_confidence_sentence,
        prompt_tokens,
        completion_tokens,
        model: served_by.0,
        provider: served_by.1,
        output_items: None,
    })
}

#[derive(Debug, Default)]
struct PartialToolCall {
    id: String,
    name: String,
    arguments: String,
}

impl PartialToolCall {
    fn finish(self) -> Option<PendingToolCall> {
        if self.id.is_empty() || self.name.is_empty() {
            return None;
        }
        Some(PendingToolCall {
            id: self.id,
            name: self.name,
            arguments: if self.arguments.is_empty() {
                "{}".to_string()
            } else {
                self.arguments
            },
        })
    }
}

/// Same sentence-boundary heuristic as the legacy FLARE path: trigger
/// at paragraph breaks or end-of-sentence punctuation, but suppress
/// inside code fences, tables, and lists where the model is mid-
/// construct. Duplicated here (rather than promoted from `flare.rs`)
/// to keep the tools-off legacy path's helpers private and self-
/// contained; this copy may diverge in the future if the research
/// phase needs different tuning.
fn is_sentence_boundary(text: &str) -> bool {
    if text.len() < 100 {
        return false;
    }
    if let Some(last_line) = text.lines().last() {
        let trimmed_line = last_line.trim();
        if trimmed_line.starts_with('|') || trimmed_line.starts_with("|-") {
            return false;
        }
    }
    let fence_count = text.matches("```").count();
    if !fence_count.is_multiple_of(2) {
        return false;
    }
    if let Some(last_line) = text.lines().last() {
        let trimmed_line = last_line.trim();
        if trimmed_line.starts_with("- ") || trimmed_line.starts_with("* ") {
            return false;
        }
    }
    if text.ends_with("\n\n") {
        return true;
    }
    if text.len() > 300 {
        let trimmed = text.trim_end();
        let last_char = trimmed.chars().last().unwrap_or(' ');
        if last_char == '.' || last_char == '?' || last_char == '!' {
            if let Some(last_line) = trimmed.lines().last() {
                let ll = last_line.trim();
                if !ll.starts_with('|') && !ll.starts_with("- ") && !ll.starts_with("* ") {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_match_legacy_flare_knobs() {
        let cfg = ResearchConfig::defaults(true);
        assert!(cfg.use_logprobs);
        assert!((cfg.logprob_threshold - (-2.0)).abs() < f64::EPSILON);
        assert_eq!(cfg.max_research_turns, 8);
        assert_eq!(cfg.max_tokens_per_turn, 1536);
    }

    #[test]
    fn sentence_boundary_fires_on_paragraph_break() {
        let body = "a".repeat(120) + "\n\n";
        assert!(is_sentence_boundary(&body));
    }

    #[test]
    fn sentence_boundary_suppressed_inside_code_fence() {
        let mut body = String::from("```rust\n");
        body.push_str(&"a".repeat(400));
        body.push('.');
        assert!(!is_sentence_boundary(&body));
    }

    #[test]
    fn partial_tool_call_yields_none_if_no_name() {
        let p = PartialToolCall {
            id: "abc".to_string(),
            name: String::new(),
            arguments: "{}".to_string(),
        };
        assert!(p.finish().is_none());
    }

    #[test]
    fn partial_tool_call_fills_default_args_when_empty() {
        let p = PartialToolCall {
            id: "x".to_string(),
            name: "list_documents".to_string(),
            arguments: String::new(),
        };
        let finished = p.finish().unwrap();
        assert_eq!(finished.arguments, "{}");
    }

    #[test]
    fn summarise_for_event_counts_array_results() {
        let msg = r#"[{"filename":"a.pdf"},{"filename":"b.pdf"}]"#;
        assert_eq!(summarise_for_event(msg), "2 results");
    }

    #[test]
    fn summarise_for_event_surfaces_truncation_count() {
        let msg = r#"{"results":[{"a":1}],"truncated_omitted":5}"#;
        assert_eq!(summarise_for_event(msg), "1 results (5 more omitted)");
    }

    #[test]
    fn render_summary_reports_no_calls() {
        assert!(render_summary(&[], 0).contains("No tool calls"));
    }

    #[test]
    fn hash_tool_call_dedups_same_args() {
        let h1 = hash_tool_call("keyword_search", r#"{"query":"deadline"}"#);
        let h2 = hash_tool_call("keyword_search", r#"{"query":"deadline"}"#);
        let h3 = hash_tool_call("keyword_search", r#"{"query":"other"}"#);
        let h4 = hash_tool_call("semantic_search", r#"{"query":"deadline"}"#);
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);
        assert_ne!(h1, h4);
    }

    #[test]
    fn render_summary_lists_each_tool_invocation() {
        let log = vec![
            ToolLogEntry {
                name: "keyword_search".to_string(),
                args: r#"{"query":"deadline"}"#.to_string(),
                result_size: 240,
                chunks_returned: 3,
            },
            ToolLogEntry {
                name: "list_documents".to_string(),
                args: "{}".to_string(),
                result_size: 510,
                chunks_returned: 0,
            },
        ];
        let summary = render_summary(&log, 2);
        assert!(summary.contains("keyword_search"));
        assert!(summary.contains("list_documents"));
        assert!(summary.contains("FLARE-driven retrieval x2"));
    }
}

#[cfg(test)]
mod stream_integration_tests {
    //! Wiremock-driven coverage for `stream_research_turn`: drives a
    //! scripted Cerebras SSE response through the parser and asserts
    //! it correctly separates `content` deltas, `tool_calls` deltas,
    //! and the FLARE logprob signal.
    //!
    //! Tests don't exercise `run` end-to-end (which would need a
    //! qdrant + sqlx stack) ; the orchestration layer is covered by
    //! unit tests on the helper functions, and the parser is the
    //! piece most likely to regress when Cerebras tweaks its SSE
    //! shape.

    use super::*;
    use minerva_db::queries::conversations::MessageRow;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn fake_ctx_with_url(base_url: String) -> GenerationContext {
        GenerationContext {
            course_name: "Test Course".to_string(),
            custom_prompt: None,
            model: "gpt-oss-120b".to_string(),
            temperature: 0.3,
            max_chunks: 10,
            min_score: 0.0,
            workspace_id: uuid::Uuid::nil(),
            conversation_id: uuid::Uuid::nil(),
            user_id: uuid::Uuid::nil(),
            // Research streaming reads `chat_base_url` directly; the
            // provider is only used by the simple/writeup path, so a dummy
            // suffices here.
            provider: std::sync::Arc::new(crate::llm::OpenAiCompatibleProvider::new(
                "cerebras",
                "http://127.0.0.1:65535/v1",
                "test-key",
                reqwest::Client::new(),
            )),
            fallback_routes: Vec::new(),
            chat_api_key: "test-key".to_string(),
            chat_base_url: base_url,
            utility: minerva_app_core::llm::UtilityModel {
                provider: None,
                model: "gpt-oss-120b".to_string(),
            },
            openai_api_key: String::new(),
            embedding_provider: "local".to_string(),
            embedding_model: "test".to_string(),
            embedding_version: 1,
            history: Vec::<MessageRow>::new(),
            carryover: None,
            workspace_kind: minerva_core::models::WorkspaceKind::Course,
            rulebook_documents: Vec::new(),
            corpus: None,
            user_content: "Hello".to_string(),
            is_first_message: true,
            daily_token_budget: 0,
            billing_rates: None,
            db: sqlx::postgres::PgPoolOptions::new()
                .max_connections(1)
                .connect_lazy("postgres://nobody:nobody@127.0.0.1:65535/none")
                .expect("lazy pool"),
            qdrant: std::sync::Arc::new(
                qdrant_client::Qdrant::from_url("http://127.0.0.1:65535")
                    .build()
                    .unwrap(),
            ),
            fastembed: std::sync::Arc::new(crate::strategy::test_support::NoopEmbedderClient),
            reranker: std::sync::Arc::new(crate::strategy::test_support::NoopRerankerClient),
            reranker_model: minerva_catalog::DEFAULT_RERANK_MODEL.to_string(),
            reranking_enabled: true,
            kg_enabled: false,
            tool_use_enabled: true,
            viewer_is_teacher: false,
        }
    }

    #[tokio::test]
    async fn stream_parses_interleaved_content_tool_call_and_logprob() {
        // Build a scripted SSE body that mixes:
        //   1. an assistant role-only opener (no payload)
        //   2. a content delta with a low logprob (should arm FLARE)
        //   3. a tool_calls delta (id, name, arguments split across)
        //   4. a usage chunk closing with finish_reason=tool_calls
        let mut body = String::new();
        body.push_str("data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"}}]}\n\n");
        // Long content to clear the 100-char sentence-boundary floor.
        let long = "a".repeat(120);
        let content_delta = serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": {"content": format!("{long}.\n\n")},
                "logprobs": {"content": [{"token": "a", "logprob": -3.5}]},
                "finish_reason": null,
            }]
        });
        body.push_str(&format!("data: {}\n\n", content_delta));
        // Tool call split across two deltas (id+name first, args after) to
        // exercise the per-index accumulator.
        let tc_open = serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": {"tool_calls": [{
                    "index": 0,
                    "id": "call_abc",
                    "type": "function",
                    "function": {"name": "keyword_search", "arguments": ""},
                }]},
            }]
        });
        body.push_str(&format!("data: {}\n\n", tc_open));
        let tc_args = serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": {"tool_calls": [{
                    "index": 0,
                    "function": {"arguments": "{\"query\":\"deadline\"}"},
                }]},
            }]
        });
        body.push_str(&format!("data: {}\n\n", tc_args));
        let usage = serde_json::json!({
            "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 50, "total_tokens": 150},
        });
        body.push_str(&format!("data: {}\n\n", usage));
        body.push_str("data: [DONE]\n\n");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(body),
            )
            .mount(&server)
            .await;

        let ctx = fake_ctx_with_url(format!("{}/chat/completions", server.uri()));
        let config = ResearchConfig::defaults(true);
        let http = reqwest::Client::new();
        let (tx, mut rx) = mpsc::channel::<Result<Event, AppError>>(1024);
        let mut transcript = String::new();
        let catalog: Vec<serde_json::Value> = Vec::new();
        let messages = vec![serde_json::json!({"role": "user", "content": "?"})];

        let outcome = stream_research_turn(
            &http,
            &ctx,
            &config,
            "",
            &messages,
            &catalog,
            &tx,
            &mut transcript,
            ThinkingDisclosure::Open,
        )
        .await
        .expect("stream should succeed");

        // Drop tx so rx.recv returns None and we can drain.
        drop(tx);
        let mut events = 0;
        while rx.recv().await.is_some() {
            events += 1;
        }

        assert!(outcome.content.starts_with(&"a".repeat(120)));
        assert_eq!(outcome.tool_calls.len(), 1);
        assert_eq!(outcome.tool_calls[0].id, "call_abc");
        assert_eq!(outcome.tool_calls[0].name, "keyword_search");
        assert_eq!(outcome.tool_calls[0].arguments, "{\"query\":\"deadline\"}");
        assert!(outcome.low_confidence_sentence.is_some());
        assert_eq!(outcome.prompt_tokens, 100);
        assert_eq!(outcome.completion_tokens, 50);
        // We should have emitted at least one thinking_token event
        // (the long content delta).
        assert!(events >= 1, "expected at least one SSE thinking_token");
    }

    /// The guard's per-turn verdict decides what the server does;
    /// the viewer's role decides what leaves the process. A student
    /// on a guarded turn gets no `thinking_token` at all, a teacher
    /// on the same turn gets every one of them, and in both cases the
    /// transcript accumulates server-side for the audit trail and the
    /// post-generation output check.
    async fn tokens_emitted_under(disclosure: ThinkingDisclosure) -> (usize, String) {
        let server = MockServer::start().await;
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"drafting a solution\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],",
            "\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n"
        );
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(body),
            )
            .mount(&server)
            .await;

        let ctx = fake_ctx_with_url(format!("{}/chat/completions", server.uri()));
        let (tx, mut rx) = mpsc::channel::<Result<Event, AppError>>(64);
        let mut transcript = String::new();
        stream_research_turn(
            &reqwest::Client::new(),
            &ctx,
            &ResearchConfig::defaults(false),
            "",
            &[serde_json::json!({"role": "user", "content": "?"})],
            &[],
            &tx,
            &mut transcript,
            disclosure,
        )
        .await
        .expect("stream should succeed");

        drop(tx);
        let mut emitted = 0;
        while rx.recv().await.is_some() {
            emitted += 1;
        }
        (emitted, transcript)
    }

    #[tokio::test]
    async fn guarded_turn_withholds_tokens_from_a_student() {
        let (emitted, transcript) = tokens_emitted_under(ThinkingDisclosure::Withheld).await;
        assert_eq!(emitted, 0, "student must receive no thinking_token events");
        assert!(
            transcript.contains("drafting a solution"),
            "transcript still accumulates for the audit trail: {transcript:?}"
        );
    }

    #[tokio::test]
    async fn guarded_turn_still_streams_to_a_teacher() {
        let (emitted, transcript) = tokens_emitted_under(ThinkingDisclosure::Revealed).await;
        assert!(
            emitted >= 1,
            "teacher keeps the live trace the read-time gate would hand them anyway"
        );
        assert!(transcript.contains("drafting a solution"));
    }

    #[tokio::test]
    async fn unguarded_turn_streams_normally() {
        let (emitted, _) = tokens_emitted_under(ThinkingDisclosure::Open).await;
        assert!(emitted >= 1);
    }

    #[tokio::test]
    async fn research_429_falls_back_to_an_enabled_route() {
        let primary = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(429).set_body_json(serde_json::json!({
                "message": "We're experiencing high traffic right now!",
                "code": "queue_exceeded"
            })))
            .mount(&primary)
            .await;

        let fallback = MockServer::start().await;
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"fallback worked\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],",
            "\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n"
        );
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(body),
            )
            .mount(&fallback)
            .await;

        let mut ctx = fake_ctx_with_url(format!("{}/chat/completions", primary.uri()));
        ctx.fallback_routes.push(crate::strategy::ChatRoute {
            model: "fallback-model".to_string(),
            provider: std::sync::Arc::new(crate::llm::OpenAiCompatibleProvider::new(
                "groq",
                &fallback.uri(),
                "fallback-key",
                reqwest::Client::new(),
            )),
        });
        let (tx, _rx) = mpsc::channel::<Result<Event, AppError>>(16);
        let outcome = stream_research_turn(
            &reqwest::Client::new(),
            &ctx,
            &ResearchConfig::defaults(false),
            "",
            &[serde_json::json!({"role": "user", "content": "?"})],
            &[],
            &tx,
            &mut String::new(),
            ThinkingDisclosure::Open,
        )
        .await
        .expect("fallback should succeed");

        assert_eq!(outcome.content, "fallback worked");
        assert_eq!(outcome.prompt_tokens, 7);
        assert_eq!(outcome.completion_tokens, 2);
        // Billed to the route that served the round, not the course model.
        assert_eq!(outcome.model, "fallback-model");
        assert_eq!(outcome.provider, "groq");

        // The chat body caps with `max_completion_tokens`: OpenAI's newer
        // models 400 on the legacy `max_tokens`.
        let requests = fallback.received_requests().await.unwrap();
        let sent: serde_json::Value = requests[0].body_json().unwrap();
        assert_eq!(sent["model"], "fallback-model");
        assert!(sent.get("max_tokens").is_none());
        assert!(sent["max_completion_tokens"].is_number());
    }

    fn openai_ctx(server: &MockServer) -> GenerationContext {
        let mut ctx = fake_ctx_with_url(format!("{}/v1/chat/completions", server.uri()));
        ctx.model = "gpt-6-luna@flex".to_string();
        ctx.provider = std::sync::Arc::new(crate::llm::OpenAiCompatibleProvider::new(
            "openai",
            &format!("{}/v1", server.uri()),
            "test-key",
            reqwest::Client::new(),
        ));
        ctx
    }

    #[tokio::test]
    async fn an_openai_round_reasons_with_tools_on_the_responses_api() {
        let server = MockServer::start().await;
        let completed = serde_json::json!({
            "type": "response.completed",
            "response": {
                "output": [
                    {"type": "reasoning", "id": "rs_1", "encrypted_content": "enc", "summary": []},
                    {"type": "function_call", "id": "fc_1", "call_id": "call_1",
                     "name": "search_plans", "arguments": "{\"query\":\"Java\"}"}
                ],
                "usage": {"input_tokens": 900, "output_tokens": 410}
            }
        });
        let body = format!(
            "event: response.output_text.delta\ndata: {}\n\nevent: response.completed\ndata: {}\n\n",
            serde_json::json!({"type": "response.output_text.delta", "delta": "Söker planer"}),
            completed
        );
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(body),
            )
            .mount(&server)
            .await;

        let ctx = openai_ctx(&server);
        let catalog = vec![serde_json::json!({
            "type": "function",
            "function": {"name": "search_plans", "description": "d",
                         "parameters": {"type": "object", "properties": {}}}
        })];
        let history = vec![serde_json::json!({"role": "user", "content": "Jämför"})];
        let (tx, mut rx) = mpsc::channel::<Result<Event, AppError>>(16);
        let mut transcript = String::new();
        let outcome = stream_research_turn(
            &reqwest::Client::new(),
            &ctx,
            &ResearchConfig::defaults(false),
            "system prompt",
            &history,
            &catalog,
            &tx,
            &mut transcript,
            ThinkingDisclosure::Open,
        )
        .await
        .expect("a Responses round should succeed");
        drop(tx);
        let mut emitted = 0;
        while rx.recv().await.is_some() {
            emitted += 1;
        }

        assert_eq!(outcome.content, "Söker planer");
        assert_eq!(transcript, "Söker planer");
        assert_eq!(emitted, 1);
        assert_eq!(outcome.tool_calls.len(), 1);
        assert_eq!(outcome.tool_calls[0].id, "call_1");
        assert_eq!(outcome.tool_calls[0].name, "search_plans");
        assert_eq!(outcome.tool_calls[0].arguments, "{\"query\":\"Java\"}");
        assert_eq!(
            (outcome.prompt_tokens, outcome.completion_tokens),
            (900, 410)
        );
        assert_eq!(outcome.model, "gpt-6-luna@flex");
        assert_eq!(outcome.provider, "openai");
        assert_eq!(outcome.output_items.as_ref().map(Vec::len), Some(2));

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let sent: serde_json::Value = requests[0].body_json().unwrap();
        assert_eq!(sent["model"], "gpt-6-luna");
        assert_eq!(sent["service_tier"], "flex");
        assert_eq!(sent["instructions"], "system prompt");
        assert_eq!(sent["reasoning"]["effort"], responses::REASONING_EFFORT);
        assert_eq!(sent["store"], false);
        assert_eq!(sent["input"][0]["content"], "Jämför");
        assert_eq!(sent["tools"][0]["name"], "search_plans");
        assert!(sent.get("temperature").is_none());
        assert!(sent.get("messages").is_none());
    }

    #[tokio::test]
    async fn a_failed_openai_round_falls_back_to_chat_without_its_reasoning() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .respond_with(ResponseTemplate::new(400).set_body_string("bad request"))
            .mount(&server)
            .await;
        let fallback = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    )),
            )
            .mount(&fallback)
            .await;

        let mut ctx = openai_ctx(&server);
        ctx.fallback_routes.push(crate::strategy::ChatRoute {
            model: "gpt-oss-120b".to_string(),
            provider: std::sync::Arc::new(crate::llm::OpenAiCompatibleProvider::new(
                "cerebras",
                &fallback.uri(),
                "fallback-key",
                reqwest::Client::new(),
            )),
        });
        let history = vec![
            serde_json::json!({"role": "user", "content": "Jämför"}),
            serde_json::json!({
                "role": "assistant",
                "content": "",
                "tool_calls": [{"id": "call_1", "type": "function",
                                "function": {"name": "search_plans", "arguments": "{}"}}],
                responses::OUTPUT_ITEMS_KEY: [{"type": "reasoning", "id": "rs_1", "encrypted_content": "enc"}],
            }),
            serde_json::json!({"role": "tool", "tool_call_id": "call_1", "content": "[]"}),
        ];
        let (tx, _rx) = mpsc::channel::<Result<Event, AppError>>(16);
        let outcome = stream_research_turn(
            &reqwest::Client::new(),
            &ctx,
            &ResearchConfig::defaults(false),
            "system prompt",
            &history,
            &[],
            &tx,
            &mut String::new(),
            ThinkingDisclosure::Open,
        )
        .await
        .expect("the chat fallback should serve the round");

        assert_eq!(outcome.content, "ok");
        assert_eq!(outcome.provider, "cerebras");
        assert!(outcome.output_items.is_none());
        let sent: serde_json::Value = fallback.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        assert_eq!(sent["messages"][0]["role"], "system");
        assert_eq!(sent["messages"].as_array().unwrap().len(), 4);
        assert!(sent["messages"][2]
            .get(responses::OUTPUT_ITEMS_KEY)
            .is_none());
        assert_eq!(sent["messages"][2]["tool_calls"][0]["id"], "call_1");
    }

    #[tokio::test]
    async fn a_round_failing_before_any_output_falls_back() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(format!(
                        "data: {}\n\n",
                        serde_json::json!({"type": "error", "message": "Flex processing is temporarily unavailable."})
                    )),
            )
            .mount(&server)
            .await;
        let fallback = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n",
                    ),
            )
            .mount(&fallback)
            .await;
        let mut ctx = openai_ctx(&server);
        ctx.fallback_routes.push(crate::strategy::ChatRoute {
            model: "gpt-oss-120b".to_string(),
            provider: std::sync::Arc::new(crate::llm::OpenAiCompatibleProvider::new(
                "cerebras",
                &fallback.uri(),
                "fallback-key",
                reqwest::Client::new(),
            )),
        });
        let (tx, _rx) = mpsc::channel::<Result<Event, AppError>>(16);
        let outcome = stream_research_turn(
            &reqwest::Client::new(),
            &ctx,
            &ResearchConfig::defaults(false),
            "",
            &[serde_json::json!({"role": "user", "content": "?"})],
            &[],
            &tx,
            &mut String::new(),
            ThinkingDisclosure::Open,
        )
        .await
        .expect("the fallback should serve the round");
        assert_eq!(outcome.provider, "cerebras");
        assert_eq!(outcome.content, "ok");
    }

    #[tokio::test]
    async fn stream_with_logprobs_off_does_not_arm_flare_signal() {
        // Same scripted response but ResearchConfig.use_logprobs=false.
        // The low-confidence sentence should NOT be captured regardless
        // of what the mock emits.
        let mut body = String::new();
        let long = "a".repeat(120);
        let delta = serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": {"content": format!("{long}.\n\n")},
                "logprobs": {"content": [{"token": "a", "logprob": -10.0}]},
                "finish_reason": null,
            }]
        });
        body.push_str(&format!("data: {}\n\n", delta));
        let usage = serde_json::json!({
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
        });
        body.push_str(&format!("data: {}\n\n", usage));
        body.push_str("data: [DONE]\n\n");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(body),
            )
            .mount(&server)
            .await;

        let ctx = fake_ctx_with_url(format!("{}/chat/completions", server.uri()));
        let config = ResearchConfig::defaults(false); // logprobs OFF
        let http = reqwest::Client::new();
        let (tx, _rx) = mpsc::channel(1024);
        let mut transcript = String::new();
        let catalog: Vec<serde_json::Value> = Vec::new();
        let messages = vec![serde_json::json!({"role": "user", "content": "?"})];

        let outcome = stream_research_turn(
            &http,
            &ctx,
            &config,
            "",
            &messages,
            &catalog,
            &tx,
            &mut transcript,
            ThinkingDisclosure::Open,
        )
        .await
        .expect("stream should succeed");

        assert!(outcome.low_confidence_sentence.is_none());
        assert!(outcome.tool_calls.is_empty());
    }
}

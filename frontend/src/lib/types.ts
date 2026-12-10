import type { LocalizedMessage } from "./use-api-error"

export interface User {
  id: string
  eppn: string
  display_name: string | null
  role: "student" | "teacher" | "integrator" | "admin"
  suspended?: boolean
  privacy_acknowledged_at: string | null
}

/** Subtype of a workspace; mirrors `minerva_core::models::WorkspaceKind`. */
export type WorkspaceKind = "course" | "credit_transfer"

export interface Course {
  id: string
  /** Course-only fields (term, code, Daisy) are empty for other kinds. */
  kind: WorkspaceKind
  /**
   * Credit transfer only, and only on the single-workspace read: days of
   * inactivity after which a case and its attachments are deleted.
   */
  case_retention_days?: number | null
  name: string
  description: string | null
  owner_id: string
  context_ratio: number
  temperature: number
  model: string
  system_prompt: string | null
  max_chunks: number
  min_score: number
  strategy: string
  /**
   * Orthogonal to `strategy`: when TRUE, the model gains access to a
   * tool catalog during a research/thinking phase before the final
   * writeup. Both `simple` and `flare` honour this flag. The API will
   * reject a save that picks tool use on a model that doesn't
   * support it (see backend `model_capabilities`).
   */
  tool_use_enabled: boolean
  embedding_provider: string
  embedding_model: string
  /**
   * Bumped each time `embedding_provider` or `embedding_model`
   * rotates. Surfaced for diagnostics; the config form doesn't
   * read it directly, but the documents tab uses it to correlate
   * post-rotation re-ingestion progress with the live generation.
   */
  embedding_version: number
  /**
   * Per-course cross-encoder re-ranker model id. RAG retrieval always
   * re-ranks the embedding candidate pool; this selects which model.
   * Picked from the admin-managed `reranker_models` catalog; changing it
   * has no re-embed cost (the cross-encoder reads chunk text, not
   * vectors), so unlike `embedding_model` it applies on the next turn
   * without a rotation dialog.
   */
  reranker_model: string
  /** Per-student-per-course daily AI spending cap in USD. 0 = unlimited. */
  daily_cost_limit_usd: number
  /**
   * Cumulative billed tokens (prompt + completion, summed over every
   * message) at which one conversation starts nudging the student to
   * continue in a fresh one. 0 = never nudge.
   *
   * A hygiene limit on conversation length, not a budget, which is why
   * it is in tokens while the spend caps are in USD: the chat route
   * re-sends the whole history every turn and the research loop re-sends
   * it once per iteration, so a long thread costs progressively more per
   * turn and lands as a single truncated data point in the teacher's
   * topic clustering.
   */
  conversation_soft_token_limit: number
  /**
   * Cumulative billed tokens at which a conversation stops accepting new
   * messages. 0 = no ceiling. Always >= the soft limit when both are set.
   */
  conversation_hard_token_limit: number
  active: boolean
  created_at: string
  updated_at: string
  /** Viewing user's course_member role, if any. Drives UI gating for TAs. */
  my_role: "student" | "ta" | "teacher" | null
  /**
   * Per-course feature flags. Resolved server-side through the same
   * path the backend uses, so the UI's "is X enabled" check matches
   * what the runtime actually does. Drives hide/show on KG-related
   * tabs, badges, and dialogs.
   */
  feature_flags: CourseFeatureFlags
  /**
   * `VT2026` / `HT2025` etc. Set by the Daisy auto-import phase;
   * drives the per-semester grouping on the My Courses page. Null
   * for ad-hoc / manually-created courses.
   */
  semester_label: string | null
  /**
   * Daisy offerings linked to this course. A course can map to several
   * (e.g. the same content delivered as both a 7.5 and a 15 ECTS
   * offering, or a pre-Daisy course merged into its Daisy equivalent).
   * Drives the "Auto-managed by Daisy sync" badge + per-offering info /
   * syllabus links on the course settings page. Empty for
   * manually-created courses.
   */
  daisy_offerings: DaisyOffering[]
  /**
   * TRUE when this course was created by the Daisy auto-import
   * phase. Used by the frontend to show a status badge and (later)
   * gate UI affordances that shouldn't fight the sync.
   */
  auto_managed: boolean
  /**
   * Short course code (e.g. `PROG2`). Stable identifier across
   * `name` renames; populated by the Daisy auto-import. Rendered as
   * a chip on the My Courses tile when present.
   */
  course_code: string | null
  /**
   * Number of `student`-role members. The per-student daily spend cap
   * (`daily_cost_limit_usd`) applies to each of them, so the admin
   * usage table and the teacher config page multiply the two to show
   * the course-wide theoretical daily max ("N students x cap") rather
   * than letting the bare per-student figure read like a course-wide
   * budget. Teachers / TAs are excluded (they aren't the budgeted
   * population).
   */
  student_count: number
}

export interface MergeSuggestionCourse {
  id: string
  name: string
  course_code: string | null
  semester_label: string | null
  owner_id: string
  auto_managed: boolean
}

export interface MergeSuggestionGroup {
  /** Normalized core course code shared by the group (e.g. "PROLED"). */
  code: string
  /** Semester all members share; groups never span semesters. */
  semester_label: string | null
  courses: MergeSuggestionCourse[]
}

export interface DaisyOffering {
  momenttillf_id: string
  course_code: string | null
  name: string | null
  semester_label: string | null
  info_url: string | null
  syllabus_url: string | null
  unit: string | null
  /** First / last day of the offering's period in Daisy, `YYYY-MM-DD`. */
  start_date: string | null
  end_date: string | null
  last_synced_at: string | null
}

export interface CourseFeatureFlags {
  /**
   * Course knowledge graph V1: per-doc kind classification + linker
   * + graph viewer + assignment-refusal addendum + adversarial
   * chunk filter. Off by default until an admin opts the course in.
   */
  course_kg: boolean
  /**
   * Aegis prompt-coaching feedback panel. When TRUE the chat page
   * renders a third right-side column with per-prompt scoring and
   * history. Resolves through the same path as `course_kg`
   * (course-scoped row > global > default false).
   */
  aegis: boolean
  /**
   * Concept knowledge graph (eureka-2): per-document concept and
   * relation extraction, persisted as an admin-viewable graph.
   * Distinct from `course_kg`, which is the document-level graph.
   * Off by default; admins flip per course to expose the concept
   * graph viewer and the extract/run-dedup actions.
   */
  concept_graph: boolean
}

export interface AdminUser {
  id: string
  eppn: string
  display_name: string | null
  role: string
  suspended: boolean
  role_manually_set: boolean
  /** Per-owner daily AI spending cap in USD across owned courses. 0 = unlimited. */
  owner_daily_cost_limit_usd: number
  created_at: string
  updated_at: string
}

export type RoleRuleAttribute =
  | "eppn"
  | "displayName"
  | "affiliation"
  | "entitlement"
  | "mail"
  | "cn"
  | "sn"
  | "givenName"

export const ROLE_RULE_ATTRIBUTES: RoleRuleAttribute[] = [
  "eppn",
  "displayName",
  "affiliation",
  "entitlement",
  "mail",
  "cn",
  "sn",
  "givenName",
]

export type RoleRuleOperator =
  | "contains"
  | "not_contains"
  | "regex"
  | "not_regex"

export const ROLE_RULE_OPERATORS: RoleRuleOperator[] = [
  "contains",
  "not_contains",
  "regex",
  "not_regex",
]

export interface RoleRuleCondition {
  id: string
  rule_id: string
  attribute: string
  operator: string
  value: string
}

/**
 * Roles a role auto-promotion rule may grant. `admin` is excluded on
 * purpose: admins are always env-sourced via MINERVA_ADMINS so a stale rule
 * can't strand a permission. `integrator` (Teacher + site-wide integration
 * powers) is allowed; the backend mirrors this in `validate_target_role`.
 */
export type RoleRuleTargetRole = "student" | "teacher" | "integrator"

export const ROLE_RULE_TARGET_ROLES: RoleRuleTargetRole[] = [
  "student",
  "teacher",
  "integrator",
]

export interface RoleRule {
  id: string
  name: string
  target_role: RoleRuleTargetRole
  enabled: boolean
  created_at: string
  updated_at: string
  conditions: RoleRuleCondition[]
}

/**
 * One suggested value for a rule-condition attribute. Returned by
 * `/admin/role-rules/attribute-values` after filtering to values observed on
 * at least `min_users` distinct users. The admin can still type any value;
 * suggestions are an autocomplete convenience, not an allowlist.
 */
export interface RoleRuleAttributeValueSuggestion {
  value: string
  user_count: number
}

export interface RoleRuleAttributeValues {
  /** Per-attribute suggestion buckets; attributes without enough observations are omitted. */
  by_attribute: Partial<Record<RoleRuleAttribute, RoleRuleAttributeValueSuggestion[]>>
  /** Distinct-user threshold the backend filtered with; surface in the UI hint. */
  min_users: number
}

export interface UsageRecord {
  user_id: string
  workspace_id: string
  date: string
  prompt_tokens: number
  completion_tokens: number
  embedding_tokens: number
  /**
   * Research-phase prompt-token share of `prompt_tokens`. Lets the
   * teacher/admin usage views nest research / writeup as honest
   * subsets of the prompt and completion totals (writeup prompt =
   * `prompt_tokens - research_prompt_tokens`). Zero on days without
   * `tool_use_enabled` chat traffic. Backend column lives in
   * `usage_daily` (see `migrations/20260519000004_research_tokens.sql`).
   */
  research_prompt_tokens: number
  /** Research-phase completion-token share of `completion_tokens`. */
  research_completion_tokens: number
  request_count: number
}

/**
 * Owner-scoped spend for the teacher portal (`GET /teacher/usage`).
 * Covers the two axes the per-owner daily cap enforces against: student
 * chat and pipeline / classification work, both priced on read from
 * tokens x the model's current rate.
 */
export interface OwnerUsage {
  /** Whose spend this is; populated for the self view too. */
  owner_id: string
  owner_eppn: string
  owner_display_name: string | null
  /** Aggregate daily cap in USD across every owned course. 0 = unlimited. */
  daily_cost_limit_usd: number
  /** Today's spend, i.e. the value the cap is tested against. */
  spend_today_usd: number
  window_days: number
  window_spend_usd: number
  window_chat_spend_usd: number
  window_pipeline_spend_usd: number
  window_requests: number
  courses: OwnerCourseUsage[]
  providers: OwnerProviderUsage[]
  daily: OwnerDailyUsage[]
}

export interface OwnerCourseUsage {
  id: string
  name: string
  course_code: string | null
  semester_label: string | null
  /** False for an archived course that still carries spend in the window. */
  active: boolean
  model: string | null
  provider: string | null
  /** Per-student-per-day cap for this course. 0 = unlimited. */
  student_daily_cost_limit_usd: number
  student_count: number
  window_active_students: number
  spend_today_usd: number
  window_spend_usd: number
  window_chat_spend_usd: number
  window_pipeline_spend_usd: number
  window_requests: number
  window_prompt_tokens: number
  window_completion_tokens: number
}

export interface OwnerProviderUsage {
  provider: string
  window_spend_usd: number
  window_prompt_tokens: number
  window_completion_tokens: number
}

export interface OwnerDailyUsage {
  date: string
  chat_spend_usd: number
  pipeline_spend_usd: number
  requests: number
}

export interface CourseMember {
  user_id: string
  eppn: string | null
  display_name: string | null
  role: string
  added_at: string
}

export interface RoleSuggestion {
  id: string
  user_id: string
  eppn: string | null
  display_name: string | null
  current_role: string | null
  suggested_role: string
  source: string
  source_detail: { lti_roles?: string[] } | null
  created_at: string
}

export interface Conversation {
  id: string
  workspace_id: string
  title: string | null
  pinned: boolean
  created_at: string
  updated_at: string
  /**
   * True when this conversation's owner (the student) has a
   * teacher note that arrived after their last view. Drives
   * the unread dot in the chat sidebar's conversation row.
   * Optional because not every endpoint that returns a
   * Conversation populates it (e.g. the pin endpoint, which is
   * teacher-side and doesn't render this field).
   */
  has_unread_note?: boolean
}

export interface ConversationWithUser extends Conversation {
  user_id: string
  user_eppn: string | null
  user_display_name: string | null
  message_count: number | null
  /** Only present on the /all endpoint (teacher view). */
  feedback_up?: number
  feedback_down?: number
  /**
   * Thumbs-down feedback rows that have neither been explicitly
   * acknowledged nor have a teacher note attached to the same
   * message. Either clearing rule (ack or note) drops the row
   * out of this counter; the dashboard's "Flagged" tab uses
   * this count to badge the conversation.
   */
  unaddressed_down?: number
  /**
   * True when there's student activity (a new user turn) the
   * current teacher hasn't seen since their last review. Drives the
   * dashboard's "Unreviewed" tab + per-row dot. Per the product
   * call, opening the conversation in the dashboard counts as a
   * review (read == reviewed) and clears this; explicit re-review
   * is just re-opening.
   */
  teacher_unreviewed?: boolean
  /**
   * Whether a colleague has reviewed the latest student activity.
   * This does not change `teacher_unreviewed`; the teacher dashboard
   * uses it only when its "include reads by others" option is off.
   */
  reviewed_by_others?: boolean
  /**
   * Timestamp of the most-recent teaching-team review, or null
   * when nobody on the team has opened this conversation since
   * the migration backfill ran. Surfaced as "Reviewed by X · 2d
   * ago" in the dashboard row.
   */
  last_reviewed_at?: string | null
  last_reviewed_by?: string | null
  last_reviewer_display_name?: string | null
}

export interface CourseFeedbackStats {
  total_up: number
  total_down: number
  categories: { category: string | null; count: number }[]
}

export interface TeacherNote {
  id: string
  conversation_id: string
  message_id: string | null
  author_id: string
  author_display_name: string | null
  content: string
  created_at: string
  updated_at: string
}

export interface ConversationDetail {
  messages: Message[]
  notes: TeacherNote[]
  feedback: MessageFeedback[]
  /**
   * Extraction-guard flag log. Empty for non-teacher viewers (the
   * backend gates this for privacy; a student viewing their own
   * conversation doesn't need to see "you tripped the guard at
   * turn 3" metadata; the rewrite already surfaced the visible
   * policy note to them). Ordered oldest-first, aligned to user
   * messages via `turn_index`.
   */
  flags: ConversationFlag[]
  /**
   * Aegis prompt-coaching analyses, one per user message that the
   * analyzer scored. Empty when aegis is off for the course or
   * every turn so far soft-failed. Ordered oldest-first to align
   * with `messages`.
   */
  prompt_analyses: PromptAnalysis[]
  /**
   * Where this conversation sits against the course's per-conversation
   * token ceilings. Server-computed rather than summed from `messages`
   * so what the UI shows and what the send endpoint enforces cannot
   * disagree.
   */
  token_state: ConversationTokenState
  /** Set when this conversation was split off one that hit the ceiling. */
  continued_from_id: string | null
  /** Recap carried over from `continued_from_id`, if one was generated. */
  carryover_summary: string | null
  /**
   * True while a user turn confirmed by both detection layers as a new
   * topic is still unacted on: no branch or split has been minted from
   * this conversation since. Only an affirmative model verdict sets
   * this, so a classifier outage never produces a nudge.
   */
  topic_switch: boolean
}

export interface ConversationTokenState {
  /** Cumulative billed tokens across every message in the conversation. */
  total: number
  /** Mirrors `Course.conversation_soft_token_limit`. 0 = no nudge. */
  soft_limit: number
  /** Mirrors `Course.conversation_hard_token_limit`. 0 = no ceiling. */
  hard_limit: number
}

/** The new conversation minted by `POST .../conversations/{id}/continue`. */
export interface ConversationContinuation {
  id: string
  workspace_id: string
  continued_from_id: string
  /** Null when summarization was unavailable; the split still happened. */
  carryover_summary: string | null
}

/**
 * One aegis verdict for a user prompt. The analyzer produces 0..=3
 * actionable suggestions (NOT scores) about how to improve the
 * draft; an empty array is a legitimate "looks good, nothing to
 * suggest" signal. Mirrors the backend wire shape from
 * `chat::AegisAnalysisPayload`.
 *
 * Used in two places:
 *   * Live; returned by `POST /aegis/analyze` while the student
 *     types and on Send (drives the right-rail panel + the
 *     just-in-time intercept dialog).
 *   * Persisted; attached to `ConversationDetail.prompt_analyses`
 *     for the History list.
 *
 * `id` and `created_at` are present on persisted rows from the
 * conversation-detail route and absent on live verdicts; both
 * fields are typed optional so one shape covers both.
 */
export interface PromptAnalysis {
  /** Set on persisted rows; undefined on live verdicts. */
  id?: string
  /** Set on persisted rows; undefined on live verdicts. */
  message_id?: string
  /**
   * 0..=2 suggestions, most-impactful first. Empty = the analyzer
   * found nothing worth suggesting; the panel renders an
   * affirmation rather than nothing.
   *
   * The cap dropped from 3 to 2 in the post-pilot rework: testers
   * reported three ideas for one prompt felt overwhelming and
   * read as grading rather than coaching.
   */
  suggestions: AegisSuggestion[]
  /** "beginner" | "expert"; which calibration produced this verdict. */
  mode: "beginner" | "expert"
  /**
   * Cerebras model that produced the verdict. The first fire of a
   * fresh draft runs on the cheap model; from the second fire
   * onward (once the analyzer has at least one verdict for this
   * draft) the server escalates to a higher-quality model that
   * follows the already-addressed-check section reliably. Echoed
   * back with the message body on Send so the persisted History
   * row reflects the actual runtime model. Optional for backward
   * compatibility with persisted rows from before the field landed.
   */
  model_used?: string
  /** Set on persisted rows; undefined on live verdicts. */
  created_at?: string
}

export interface AegisSuggestion {
  /**
   * Short tag the panel uses for grouping / iconography. Mapped
   * to the literature rubric (Clarity / Rationale / Audience /
   * Format / Tasks / Instruction / Examples / Constraints). The
   * type stays `string` so a server-side enum extension doesn't
   * force a frontend release; unknown kinds fall back to the raw
   * string via i18next's `defaultValue`.
   */
  kind: string
  /**
   * Importance: "high" | "medium" | "low". Drives the panel
   * card's per-suggestion colour (rose / amber / sky) so the
   * student sees which suggestions move the needle vs which are
   * polish. Old persisted rows without this field render as
   * "medium" via the migration backfill.
   */
  severity: string
  /** Single-sentence actionable improvement, second-person. */
  text: string
  /**
   * One to two sentences expanding on WHY the fix matters and what
   * the student should consider when applying it. Hidden behind
   * click-to-expand on the panel; the collapsed default just shows
   * `text`. Optional because persisted rows from before the field
   * landed deserialise without it.
   */
  explanation?: string
  /**
   * 3-4 candidate dropdown answers the analyzer produced. The
   * Review tray renders these as a `<Select>` (plus a trailing
   * "Other..." entry that opens a free-text input); the student's
   * pick rides into `answer` on the rewrite request. Optional and
   * defaults to empty for persisted rows from before the field
   * landed; the tray shows only the free-text input in that case
   * so historical suggestions stay reviewable.
   */
  options?: string[]
  /**
   * The student's chosen answer for this suggestion, set only on
   * the rewrite request body (the analyzer never returns it). The
   * banner tracks a per-suggestion answer in component state and
   * stamps it onto each suggestion when it calls `/aegis/rewrite`.
   */
  answer?: string
}

export interface ConversationFlag {
  id: string
  flag: string
  /**
   * 1-based index into the conversation's user-message stream.
   * Lets the per-turn UI on the conversation detail page align
   * the flag badge to the assistant message that followed the
   * flagged user input. Nullable because the flag schema is
   * generic; future flag kinds may not be turn-scoped.
   */
  turn_index: number | null
  rationale: string | null
  metadata: Record<string, unknown> | null
  created_at: string
  /**
   * NULL until a teacher clicks "Acknowledge" on the dashboard.
   * Acked flags still render in the conversation detail (audit
   * trail) but stop driving the per-row badge and stop pulling
   * the conversation into the "Needs Review" tab. Fixes the
   * prior "extraction flags are stuck forever" behaviour.
   */
  acknowledged_at?: string | null
  acknowledged_by?: string | null
  acknowledger_display_name?: string | null
}

export const FEEDBACK_CATEGORIES = [
  { value: "incorrect", label: "Incorrect or misleading" },
  { value: "off-topic", label: "Off-topic / not about the course" },
  { value: "incomplete", label: "Incomplete answer" },
  { value: "unclear", label: "Hard to understand" },
  { value: "harmful", label: "Harmful or inappropriate" },
  { value: "other", label: "Other" },
] as const

/**
 * Per-(category, model) aggregate of token spend over a window
 * (the backend currently returns a 30-day rolling window). The
 * dashboard sums these across categories for a "total spend" line
 * and shows the per-category breakdown as a small table.
 */
export interface KgTokenUsageRow {
  category: string
  model: string
  call_count: number
  prompt_tokens: number
  completion_tokens: number
}

export interface KgTokenUsage {
  /** ISO-8601 timestamp of the window start. */
  since: string
  rows: KgTokenUsageRow[]
}

export interface MessageFeedback {
  id: string
  message_id: string
  user_id: string
  rating: "up" | "down"
  category: string | null
  comment: string | null
  created_at: string
  updated_at: string
  user_eppn: string | null
  user_display_name: string | null
  /**
   * NULL until a teacher explicitly clicks "Mark as reviewed"
   * on this feedback row. Orthogonal to the legacy "leaving a
   * note on the same message addresses the downvote" path; the
   * dashboard's unaddressed_down counter ORs the two clearing
   * rules so either resolves it.
   */
  acknowledged_at?: string | null
  acknowledged_by?: string | null
  acknowledger_display_name?: string | null
}

/**
 * A figure from a slide or PDF shown with an assistant reply. `image_url`
 * is signed for the reader and expires after a day; it is re-minted on
 * every conversation fetch.
 */
export interface ReplyFigure {
  id: string
  /** Where it comes from, e.g. "Lecture 3, slide 12" or "notes.pdf, page 4". */
  origin: string
  caption: string | null
  image_url: string
}

export interface Message {
  id: string
  role: "user" | "assistant"
  content: string
  chunks_used: string[] | null
  /** Absent on servers without visual extraction; null when withheld. */
  figures_used?: ReplyFigure[] | null
  model_used: string | null
  tokens_prompt: number | null
  tokens_completion: number | null
  generation_ms: number | null
  retrieval_count: number | null
  /**
   * Persisted research-phase output for assistant messages produced
   * by a `tool_use_enabled` course. NULL on legacy single-pass
   * messages; the chat UI hides the "Thinking" disclosure when both
   * are missing.
   */
  thinking_transcript: string | null
  tool_events: PersistedToolEvent[] | null
  /**
   * Research-phase wall-clock duration in milliseconds. Lets the
   * "Thinking" disclosure render "Thought for Ns" on past messages,
   * symmetrical with the live-stream timer.
   */
  thinking_ms: number | null
  /**
   * Research-phase prompt-token share of `tokens_prompt`. When
   * non-null the per-message footer can break the prompt total
   * into `research + writeup`. `null` on legacy single-pass
   * assistant messages and on user messages.
   */
  research_prompt_tokens: number | null
  /**
   * Research-phase completion-token share of `tokens_completion`.
   * Same null semantics as `research_prompt_tokens`.
   */
  research_completion_tokens: number | null
  /**
   * True when the extraction guard's constraint was active for this
   * turn. Server reads it from the `messages.thinking_hidden` column
   * and ORs in pre-migration historical signals (a turn with an
   * `extraction_rewrote` flag) for the conversation owner. Frontend
   * renders the disclosure as a placeholder when true: the
   * `thinking_transcript` and `tool_events` fields are blanked out
   * on the server side for the owner, so the disclosure component
   * keys off this flag rather than transcript-presence to decide
   * whether to render "[Reasoning hidden under integrity guard]".
   */
  thinking_hidden: boolean
  /** Structured assessment carried by a credit transfer reply. */
  assessment?: CaseAssessment
  created_at: string
}

export interface TopicGroup {
  topic: string
  summary: string
  conversation_count: number
  unique_users: number
  total_messages: number
  conversation_ids: string[]
}

export interface ApiKey {
  id: string
  name: string
  key_prefix: string
  created_at: string
  last_used_at: string | null
}

/**
 * One tool call persisted on an assistant message. Mirrors the
 * `tool_call` + `tool_result` SSE event pair the chat stream emits
 * during a tool-use research phase, collapsed into a single
 * structured row. Stored as JSONB on the backend side.
 */
export interface PersistedToolEvent {
  name: string
  args?: unknown
  result_summary?: string
  /**
   * Raw JSON payload the tool returned to the model (already
   * truncated server-side). Frontend renders it click-to-expand on
   * each tool-call row.
   */
  result?: unknown
}

export interface PlayCourseCatalogEntry {
  code: string
  name: string
  updated_at: string
}

export interface PlayDesignation {
  id: string
  designation: string
  created_at: string
  last_synced_at: string | null
  last_error: string | null
}

export interface ApiKeyCreated {
  id: string
  name: string
  key: string
  key_prefix: string
  created_at: string
}

export interface MoodleToolConfig {
  tool_url: string
  lti_version: string
  public_key_type: string
  public_keyset_url: string
  initiate_login_url: string
  redirection_uris: string
  custom_parameters: string
  default_launch_container: string
  icon_url: string
  share_name: boolean
  share_email: boolean
  accept_grades: boolean
}

export interface LtiSetup {
  moodle_tool_config: MoodleToolConfig
  /**
   * Step-by-step manual setup. Used as the fallback when the LMS doesn't
   * support LTI Dynamic Registration, or when the admin clicks "manual
   * setup" on the site-wide page.
   */
  steps: string[]
  /**
   * Present on the site-wide admin response: pasting this URL into the
   * LMS's "configure tool by URL" flow auto-installs the tool with the
   * correct privacy, scopes, claims, and custom parameters. Absent on
   * the per-course response (per-course flows can't use dynreg).
   */
  dynamic_registration_url?: string
}

export interface LtiRegistration {
  id: string
  course_id: string
  name: string
  issuer: string
  client_id: string
  deployment_id: string | null
  auth_login_url: string
  auth_token_url: string
  platform_jwks_url: string
  created_at: string
  moodle_config: MoodleToolConfig
}

export interface LtiPlatform {
  id: string
  name: string
  issuer: string
  client_id: string
  deployment_id: string | null
  auth_login_url: string
  auth_token_url: string
  platform_jwks_url: string
  created_at: string
  moodle_config: MoodleToolConfig
  /// Empty array = platform can launch for any claimed eppn. See backend
  /// `enforce_platform_eppn_domain` for matching rules.
  allowed_eppn_domains: string[]
  /// null = pending approval (installed via Dynamic Registration; will not
  /// authenticate launches until an integrator clicks Approve). Non-null =
  /// active, launches and NRPS work normally.
  activated_at: string | null
  /// Non-null = the LMS has been continuously rejecting our
  /// client_credentials since this timestamp ("invalid_client" or 401/404
  /// from the token endpoint). Worker auto-deletes after 30 days; until
  /// then the admin UI flags the row for manual review.
  invalid_client_since: string | null
  /// Most recent platform-health probe bucket: "ok" | "invalid_client" |
  /// "http_<code>" | "network" | "parse_error". null = never probed yet.
  last_health_check_status: string | null
  last_health_check_at: string | null
}

export interface LtiNrpsStatus {
  id: string
  course_id: string
  /// "registration" (per-course) or "platform" (site-level).
  source: "registration" | "platform"
  context_id: string
  /// false = the periodic sync skips this context; members then only join
  /// by launching the tool.
  sync_enabled: boolean
  last_sync_at: string | null
  last_sync_status: "ok" | "error" | null
  last_sync_error: string | null
  /**
   * Independent of last_sync_status. A sync can be "ok" and still carry an
   * actionable note (e.g. the LMS isn't sharing identity claims for any
   * member, so they were all added with synthetic ids).
   */
  last_sync_warning: string | null
  last_sync_added: number | null
  last_sync_removed: number | null
  /// Members added / removed over every recorded run.
  total_added: number
  total_removed: number
  /// How many runs are recorded in all; more than `history` holds means
  /// older pages exist.
  history_total: number
  /// Runs that changed membership or whose outcome differs from the run
  /// before, newest first. Repeats of the same outcome are not recorded.
  history: LtiNrpsRun[]
}

export interface LtiNrpsRun {
  id: string
  ran_at: string
  status: "ok" | "error"
  error: string | null
  warning: string | null
  added: number | null
  removed: number | null
}

export interface LtiPlatformBinding {
  id: string
  platform_id: string
  context_id: string
  context_label: string | null
  context_title: string | null
  course_id: string
  course_name: string | null
  created_at: string
}

/// A per-course `lti_registrations` row that's getting launches from
/// more than one LMS context_id. The Minerva-side scope is per-course,
/// but the LMS-side install is functioning as site-level: every launch
/// from every LMS course funnels into the SAME Minerva course. Almost
/// always a setup mistake; fix is to convert the registration into a
/// site-level platform + bindings, or to split it into separate
/// registrations per LMS context.
export interface LtiOverscopedRegistration {
  registration_id: string
  registration_name: string
  issuer: string
  client_id: string
  minerva_course_id: string
  minerva_course_name: string
  /// All distinct LMS context_id values observed so far (>= 2).
  observed_context_ids: string[]
  /// Earliest NRPS context creation time for any observed context; a
  /// rough "since when has this been wrong" signal.
  first_observed_at: string
}

export interface LtiDiagnostics {
  overscoped_registrations: LtiOverscopedRegistration[]
}

/// Site-level platform binding as seen from the course/teacher angle: same
/// (platform, context) -> course link, but joined with the platform metadata
/// the teacher actually cares about (name, issuer, client_id) since they
/// can't query the platform admin endpoints themselves.
export interface LtiCourseSiteBinding {
  id: string
  platform_id: string
  platform_name: string
  platform_issuer: string
  platform_client_id: string
  context_id: string
  context_label: string | null
  context_title: string | null
  created_at: string
}

export interface SiteIntegrationKey {
  id: string
  name: string
  key_prefix: string
  created_at: string
  last_used_at: string | null
  /// Empty array means the key can act for any eppn.
  allowed_eppn_domains: string[]
}

export interface SiteIntegrationKeyCreated {
  id: string
  name: string
  key: string
  key_prefix: string
  created_at: string
  allowed_eppn_domains: string[]
}

export interface LtiBindInfo {
  platform_name: string
  context_id: string
  context_label: string | null
  context_title: string | null
  is_teacher_role: boolean
  /// Whether the LMS advertised a roster endpoint, i.e. member sync is on
  /// offer for this link.
  roster_sync_available: boolean
  courses: { id: string; name: string }[]
}

export interface CanvasConnection {
  id: string
  course_id: string
  name: string
  canvas_base_url: string
  canvas_course_id: string
  auto_sync: boolean
  created_at: string
  updated_at: string
  last_synced_at: string | null
}

export type CanvasItemKind = "file" | "page" | "url"

export interface CanvasItemInfo {
  id: string
  filename: string
  kind: CanvasItemKind
  content_type: string | null
  size: number
  /** "files_api" and/or "modules": which discovery source surfaced the item. */
  sources: string[]
  already_synced: boolean
  needs_resync: boolean
}

export interface CanvasItemsResponse {
  items: CanvasItemInfo[]
  warnings: LocalizedMessage[]
}

export interface CanvasSyncResult {
  synced: number
  resynced: number
  skipped: number
  errors: LocalizedMessage[]
  warnings: LocalizedMessage[]
}

export interface ExternalAuthInvite {
  id: string
  jti: string
  eppn: string
  display_name: string | null
  created_at: string
  expires_at: string
  revoked_at: string | null
}

export interface ExternalAuthInviteCreated extends ExternalAuthInvite {
  /// Single-use callback URL. Only returned at creation; the raw token cannot
  /// be retrieved later; if the admin loses it, revoke and re-mint.
  url: string
}

export interface SystemMetrics {
  disk: {
    path: string
    total_bytes: number
    free_bytes: number
    used_bytes: number
  } | null
  database: {
    size_bytes: number | null
    table_counts: { name: string; rows: number }[]
  }
  documents: {
    count: number
    total_bytes: number
    // Queued for or mid-way through our own embedding pipeline; the only
    // bucket that reflects backend load.
    pending: number
    // Blocked on an external source (play.dsv.su.se transcripts not yet
    // published). Kept separate from `pending` so the dashboard does not
    // read an external dependency as an embedder backlog.
    awaiting_external: number
    // URL documents whose target we do not know how to ingest.
    unsupported: number
    failed: number
  }
  qdrant: {
    reachable: boolean
    collections: {
      name: string
      points_count: number | null
      indexed_vectors_count: number | null
      segments_count: number | null
    }[]
  }
}

export type DocumentKind =
  | "lecture"
  | "lecture_transcript"
  | "reading"
  | "tutorial_exercise"
  | "assignment_brief"
  | "sample_solution"
  | "lab_brief"
  | "exam"
  | "syllabus"
  | "unknown"

export const DOCUMENT_KINDS: DocumentKind[] = [
  "lecture",
  "lecture_transcript",
  "reading",
  "tutorial_exercise",
  "assignment_brief",
  "sample_solution",
  "lab_brief",
  "exam",
  "syllabus",
  "unknown",
]

export interface Document {
  id: string
  workspace_id: string
  filename: string
  mime_type: string
  size_bytes: number
  status: "pending" | "processing" | "ready" | "failed"
  chunk_count: number
  error_msg: string | null
  displayable: boolean
  uploaded_by: string
  created_at: string
  processed_at: string | null
  // Course knowledge graph V1; nullable until classifier runs.
  kind: DocumentKind | null
  kind_confidence: number | null
  kind_rationale: string | null
  kind_locked_by_teacher: boolean
  classified_at: string | null
  // Source-identity columns. `source_system` is "moodle" /
  // "canvas" for plugin uploads, "manual" for teacher-tagged UI
  // uploads, null for untagged. Teachers can edit `source_ref` on
  // null- and "manual"-system docs via PATCH; plugin-owned refs are
  // protected server-side (PATCH returns 4xx). `orphaned_at` is set
  // when the doc has been superseded or its upstream source deleted.
  source_system: string | null
  source_ref: string | null
  orphaned_at: string | null
}

/// Local-dev switches from `GET /dev/config`. `dev_mode` is false in
/// prod, which is what gates the admin dev-tools tab and the header's
/// user switcher; `users` is only populated in dev mode.
export interface DevConfig {
  dev_mode: boolean
  users?: { eppn: string; label: string }[]
}

/** A file attached to one conversation (a credit transfer case). */
export interface ConversationAttachment {
  id: string
  conversation_id: string
  filename: string
  mime_type: string
  size_bytes: number
  /** Length of the extracted text; near zero means a scan with no text. */
  text_chars: number
  /** The link the file was fetched from, when it was not uploaded. */
  source_url: string | null
  created_at: string
}

/** A DSV plan module (Ladok examination code) with its credits. */
export interface PlanModule {
  code: string
  name: string
  credits: number
}

export type Coverage = "covered" | "partly" | "gap"
export type Verdict = "full" | "partial" | "none"
/** Decided by the server from archive facts, never by the model. */
export type FactMatch = "match" | "differs" | "unknown"

/**
 * A structured credit transfer comparison (`strategy::credit_transfer` on
 * the server). DSV facts come from the plan archive; the rest is the model's
 * comparison, checked against the plans it was given. It describes overlap
 * and never recommends a decision.
 */
export interface CaseAssessment {
  version: number
  language: "sv" | "en"
  summary: string
  external_courses: ExternalCourse[]
  candidates: AssessmentCandidate[]
  ruled_out: { code: string; name: string; reason: string }[]
  /** What SU's rules say about the application; absent before version 2. */
  rules?: RulePoint[]
  searched: number
}

/** One point of SU's rules, read in `document` (on SU's staff web). */
export interface RulePoint {
  point: string
  document: string
  url: string | null
  page: number | null
}

export interface ExternalCourse {
  file: string
  attachment_id: string | null
  /** The uploaded file; append `#page=N` to open a page. */
  url: string | null
  /** The link the syllabus was fetched from (version 3 on). */
  source_url?: string | null
  code: string
  name: string
  institution: string
  credits: number | null
  level: string | null
  level_note: string
  outcome_count: number | null
  examination: string
}

export interface AssessmentCandidate {
  code: string
  name: string
  plan_version: string
  plan_language: string
  /** The plan PDF in SU's archive; append `#page=N` to open a page. */
  plan_url: string
  dsv_credits: number | null
  dsv_level: string | null
  modules: PlanModule[]
  external_file: string
  external_url: string | null
  external_credits: number | null
  external_level: string | null
  credits_match: FactMatch
  level_match: FactMatch
  /** Degree of overlap, never a decision on the application. */
  verdict: Verdict
  /** What overlaps and what is missing. */
  verdict_reason: string
  overlap_note: string
  /**
   * How much of the DSV course the external one covers, in percent: the
   * model's estimate, held to the verdict by the server (version 3 on).
   */
  overlap_percent?: { low: number; high: number } | null
  /** The middle of that range in credits of the DSV course; overlap, not credit to grant. */
  overlap_credits?: number | null
  outcomes: AssessmentOutcome[]
  /**
   * What the two courses teach, read off their course content sections
   * (version 4 on; earlier assessments have none).
   */
  content?: AssessmentTopic[]
  notes: { label: string; value: string }[]
}

export interface AssessmentOutcome {
  dsv_outcome: string
  dsv_page: number | null
  external_outcome: string | null
  external_page: number | null
  coverage: Coverage
  /** For a partly covered outcome, roughly how much of it is covered (version 3 on). */
  percent?: number | null
}

/** One row of the content table: a topic of the DSV plan against the
    closest topic of the external course. */
export interface AssessmentTopic {
  dsv_topic: string
  dsv_page: number | null
  external_topic: string | null
  external_page: number | null
  coverage: Coverage
  /** For a partly covered topic, roughly how much of it is covered. */
  percent?: number | null
}

/** `GET /workspaces/{id}/credit-transfer`. */
export interface CreditTransferSummary {
  plan_count: number
  plans_changed_this_week: number
  plans_checked_at: string | null
  my_case_count: number
  case_retention_days: number
}

/** One of the viewer's own credit transfer cases. */
export interface CreditTransferCase {
  id: string
  title: string | null
  created_at: string
  updated_at: string
  deleted_on: string
  attachments: string[]
  best_match: { code: string; verdict: Verdict } | null
  candidate_count: number | null
}

export type PlanStatus = "indexed" | "indexing" | "pending" | "failed" | "discontinued"

/** A DSV course plan as the plans tab lists it. */
export interface DsvPlan {
  code: string
  name_sv: string
  name_en: string | null
  ects: number | null
  level: string | null
  latest: { valid_from: string; files: { language: string; pdf_url: string }[] } | null
  older_versions: string[]
  status: PlanStatus
  changed_this_week: boolean
}

export type RuleStatus = "indexed" | "indexing" | "pending" | "failed"

/** A governing document from SU's rulebook (Regelboken) as the rules tab lists it. */
export interface SuRule {
  /** The page on SU's staff web, or the PDF for a file listed directly. */
  url: string
  title: string
  /** The rulebook heading it is listed under, e.g. `Regler`. */
  category: string
  /** "Senast uppdaterad" on the page, `YYYY-MM-DD`. */
  updated_on: string | null
  files: { url: string; title: string }[]
  status: RuleStatus
}

/** `GET /workspaces/{id}/credit-transfer/rules`. */
export interface SuRules {
  checked_at: string | null
  documents: SuRule[]
}

/** An AI assistant the user connected over MCP (an OAuth grant). */
export interface McpConnection {
  id: string
  client_name: string
  client_id: string
  connected_at: string
  last_used_at: string | null
}

export interface McpConnections {
  /** Connector URL to paste into the assistant. */
  mcp_url: string
  /** Staff only; students and external accounts cannot connect. */
  allowed: boolean
  connections: McpConnection[]
}

/**
 * Axe accessibility tests for the authenticated, data-driven pages that the
 * public-URL pa11y job can never reach (everything behind Shibboleth: the
 * chat surface, the teacher course tabs, and the admin panels).
 *
 * These render the real page components with:
 *   - a router stub (Link -> <a>, useNavigate/useLocation no-ops) so the
 *     components mount without a RouterProvider, and
 *   - a QueryClient pre-seeded with realistic fixtures so each page renders
 *     its loaded state (not a skeleton) for axe to inspect.
 *
 * `@/lib/api` is mocked to a never-resolving stub: seeded queries render from
 * cache immediately, and any background refetch / mutation stays pending
 * instead of hitting the network.
 */
import type { ReactElement } from "react"
import { createElement } from "react"
import { afterEach, describe, expect, it, vi } from "vitest"
import { QueryClient, QueryClientProvider } from "@tanstack/react-query"
import { I18nextProvider } from "react-i18next"
import { render } from "@testing-library/react"
import i18n from "i18next"

import "@/i18n"
import { axe } from "./a11y"
import { expectLinksResolve } from "./links"

// Every page rendered here also has to link only to pages that exist. Runs
// before the shared cleanup unmounts the tree.
afterEach(() => {
  expectLinksResolve()
})

// ── Module mocks ────────────────────────────────────────────────────────

vi.mock("@tanstack/react-router", async (importOriginal) => {
  const actual =
    await importOriginal<typeof import("@tanstack/react-router")>()
  // Router-only props that must not leak onto the DOM <a>.
  const ROUTER_PROPS = new Set([
    "params", "search", "hash", "state", "mask", "from", "replace",
    "resetScroll", "preload", "preloadDelay", "activeProps", "inactiveProps",
    "activeOptions", "startTransition", "viewTransition",
  ])
  const Link = ({
    to,
    params,
    children,
    ...rest
  }: { to?: unknown; params?: unknown; children?: React.ReactNode } & Record<string, unknown>) => {
    const domProps = Object.fromEntries(
      Object.entries(rest).filter(([k]) => !ROUTER_PROPS.has(k)),
    )
    // Fill `$param` segments like the real Link, so the hrefs can be
    // checked against the route tree.
    const values = (params ?? {}) as Record<string, string>
    const href =
      typeof to === "string"
        ? to.replace(/\$([A-Za-z_]+)/g, (_, name: string) => encodeURIComponent(values[name] ?? `$${name}`))
        : "#"
    return createElement("a", { href, ...domProps }, children)
  }
  return {
    ...actual,
    Link,
    useNavigate: () => () => {},
    useLocation: () => ({ pathname: "/", search: "", hash: "" }),
    useRouter: () => ({ navigate: () => {} }),
  }
})

vi.mock("@/lib/api", () => {
  const pending = () => new Promise(() => {})
  return {
    api: {
      get: vi.fn(pending),
      post: vi.fn(pending),
      put: vi.fn(pending),
      delete: vi.fn(pending),
    },
  }
})

// ── Imports that depend on the mocks above ──────────────────────────────

import * as queries from "@/lib/queries"
import type {
  AdminUser,
  CaseAssessment,
  Course,
  CourseMember,
  Document,
  Message,
  OwnerUsage,
  User,
} from "@/lib/types"
import { UserManagementPanel } from "@/components/admin/users-page"
import { ConfigPage } from "@/components/teacher/config-page"
import { DocumentsPage } from "@/components/teacher/documents-page"
import { MembersPage } from "@/components/teacher/members-page"
import { ConversationsPage } from "@/components/teacher/conversations-page"
import { ChatRouteComponent, NewChatRouteComponent } from "@/components/chat/chat-page"
import { TeacherHelpPage } from "@/components/teacher-help-page"
import { CourseManagementPanel } from "@/components/admin/courses-page"
import { DaisyImportsPanel } from "@/components/admin/daisy-imports-page"
import { AdminDefaultsPanel } from "@/components/admin/defaults-page"
import { RoleRulesPanel } from "@/components/admin/rules-page"
import { OwnerUsagePage } from "@/components/teacher/owner-usage-page"
import { AdminUserUsagePage } from "@/components/admin/user-usage-page"
import { Home } from "@/components/home/home-page"
import { AttachmentsBar } from "@/components/chat/attachments-bar"
import { AssistantsPage } from "@/components/teacher/assistants-page"
import { ConnectPage } from "@/components/connect-page"
import { AssessmentView } from "@/components/credit-transfer/assessment-view"
import { CreditTransferWorkspacePage } from "@/components/credit-transfer/workspace-page"

// ── Fixtures ────────────────────────────────────────────────────────────

const COURSE_ID = "course-1"
const useParams = () => ({ courseId: COURSE_ID })
const CONVERSATION_ID = "conversation-1"
const useConversationParams = () => ({
  courseId: COURSE_ID,
  conversationId: CONVERSATION_ID,
})

const user: User = {
  id: "user-1",
  eppn: "teacher@su.se",
  display_name: "Teacher One",
  role: "teacher",
  privacy_acknowledged_at: "2026-01-01T00:00:00Z",
}

const course: Course = {
  kind: "course",
  id: COURSE_ID,
  name: "Programming 1",
  description: "Intro course",
  owner_id: "user-1",
  context_ratio: 0.5,
  temperature: 0.7,
  model: "llama-3.3-70b",
  system_prompt: null,
  max_chunks: 8,
  min_score: 0.3,
  strategy: "simple",
  tool_use_enabled: false,
  embedding_provider: "local",
  embedding_model: "bge-small",
  embedding_version: 1,
  reranker_model: "jinaai/jina-reranker-v2-base-multilingual",
  daily_cost_limit_usd: 0.5,
  conversation_soft_token_limit: 300000,
  conversation_hard_token_limit: 1000000,
  active: true,
  created_at: "2026-01-01T00:00:00Z",
  updated_at: "2026-01-01T00:00:00Z",
  my_role: "teacher",
  feature_flags: {
    course_kg: false,
    aegis: false,
    concept_graph: false,
  },
  semester_label: null,
  daisy_offerings: [],
  auto_managed: false,
  course_code: null,
  student_count: 30,
}

const adminUsers: AdminUser[] = [
  {
    id: "user-1",
    eppn: "teacher@su.se",
    display_name: "Teacher One",
    role: "teacher",
    suspended: false,
    role_manually_set: false,
    owner_daily_cost_limit_usd: 0,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
  },
  {
    id: "user-2",
    eppn: "student@su.se",
    display_name: null,
    role: "student",
    suspended: true,
    role_manually_set: true,
    owner_daily_cost_limit_usd: 2.5,
    created_at: "2026-01-02T00:00:00Z",
    updated_at: "2026-01-02T00:00:00Z",
  },
]

const members: CourseMember[] = [
  {
    user_id: "user-2",
    eppn: "student@su.se",
    display_name: "Student Two",
    role: "student",
    added_at: "2026-01-02T00:00:00Z",
  },
]

const documents: Document[] = [
  {
    id: "doc-1",
    workspace_id: COURSE_ID,
    filename: "lecture-1.pdf",
    mime_type: "application/pdf",
    size_bytes: 12345,
    status: "ready",
    chunk_count: 10,
    error_msg: null,
    displayable: true,
    uploaded_by: "user-1",
    created_at: "2026-01-03T00:00:00Z",
    processed_at: "2026-01-03T00:01:00Z",
    kind: null,
    kind_confidence: null,
    kind_rationale: null,
    kind_locked_by_teacher: false,
    classified_at: null,
    source_system: null,
    source_ref: null,
    orphaned_at: null,
  },
]

const archivedCourse: Course = {
  ...course,
  id: "course-2",
  name: "Programming 2",
  active: false,
  course_code: "PROG2",
  semester_label: "VT2026",
}

const daisyPending = {
  auto_apply: false,
  auto_apply_updated_at: "2026-01-04T00:00:00Z",
  auto_apply_updated_by: "teacher@su.se",
  pending: [
    {
      id: "daisy-1",
      momenttillf_id: "12345",
      course_code: "PROG1",
      name: "Programming 1 VT2026",
      semester_label: "VT2026",
      daisy_info_url: null,
      daisy_syllabus_url: null,
      daisy_unit: "DSV",
      daisy_start_date: "2026-01-19",
      daisy_end_date: "2026-03-22",
      participant_count: 1,
      participants: [
        {
          display_name: "Student Two",
          eppns: ["student@su.se"],
          daisy_roles: ["student"],
          kind: "student",
        },
      ],
      existing_course_id: null,
      diff: {
        is_new_course: true,
        metadata_changes: [],
        member_changes: [],
      },
      first_seen_at: "2026-01-04T00:00:00Z",
      last_seen_at: "2026-01-05T00:00:00Z",
    },
  ],
}

// One knob per widget kind, so the axe pass covers every control the
// Defaults tab can render rather than just the first one.
const systemDefaults = {
  defaults: [
    {
      key: "course.temperature",
      category: "course_ai" as const,
      label_key: "defaults.course.temperature.label",
      description_key: "defaults.course.temperature.description",
      kind: { type: "float" as const, min: 0, max: 1 },
      env_var: null,
      fallback: 0.3,
      value: 0.7,
      has_row: true,
      updated_at: "2026-01-06T00:00:00Z",
    },
    {
      key: "course.maxChunks",
      category: "course_ai" as const,
      label_key: "defaults.course.maxChunks.label",
      description_key: "defaults.course.maxChunks.description",
      kind: { type: "int" as const, min: 1, max: 50 },
      env_var: null,
      fallback: 10,
      value: 10,
      has_row: false,
      updated_at: null,
    },
    {
      key: "platform.ownerDailyCostLimitUsd",
      category: "platform" as const,
      label_key: "defaults.platform.ownerDailyCostLimitUsd.label",
      description_key: "defaults.platform.ownerDailyCostLimitUsd.description",
      kind: { type: "float" as const, min: 0, max: 1000 },
      env_var: "MINERVA_DEFAULT_OWNER_DAILY_COST_LIMIT_USD",
      fallback: 5,
      value: 5,
      has_row: false,
      updated_at: null,
    },
  ],
}

const roleRules = [
  {
    id: "rule-1",
    name: "DSV staff to teacher",
    target_role: "teacher" as const,
    enabled: true,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
    conditions: [
      {
        id: "cond-1",
        rule_id: "rule-1",
        attribute: "affiliation",
        operator: "contains",
        value: "employee@su.se",
      },
    ],
  },
]

/**
 * Owner spend over the cap, with an archived course and a second
 * provider, so the axe pass covers the limit-reached banner, the
 * archived badge and the paid-provider callout at once.
 */
const ownerUsage: OwnerUsage = {
  owner_id: "user-1",
  owner_eppn: "teacher@su.se",
  owner_display_name: "Teacher One",
  daily_cost_limit_usd: 0.8,
  spend_today_usd: 0.824,
  window_days: 30,
  window_spend_usd: 8.2347,
  window_chat_spend_usd: 7.7097,
  window_pipeline_spend_usd: 0.525,
  window_requests: 678,
  courses: [
    {
      id: COURSE_ID,
      name: "Database Systems",
      course_code: "DBSYS",
      semester_label: "VT2026",
      active: true,
      model: "gpt-oss-120b",
      provider: "cerebras",
      student_daily_cost_limit_usd: 0.25,
      student_count: 30,
      window_active_students: 12,
      spend_today_usd: 0.7865,
      window_spend_usd: 4.481,
      window_chat_spend_usd: 4.2185,
      window_pipeline_spend_usd: 0.2625,
      window_requests: 356,
      window_prompt_tokens: 7594000,
      window_completion_tokens: 2430800,
    },
    {
      id: "course-3",
      name: "Discrete Math",
      course_code: null,
      semester_label: "HT2025",
      active: false,
      model: null,
      provider: null,
      student_daily_cost_limit_usd: 0,
      student_count: 0,
      window_active_students: 1,
      spend_today_usd: 0,
      window_spend_usd: 0.0217,
      window_chat_spend_usd: 0.0217,
      window_pipeline_spend_usd: 0,
      window_requests: 28,
      window_prompt_tokens: 560000,
      window_completion_tokens: 175000,
    },
  ],
  providers: [
    {
      provider: "cerebras",
      window_spend_usd: 8.213,
      window_prompt_tokens: 13948000,
      window_completion_tokens: 4441600,
    },
    {
      provider: "local",
      window_spend_usd: 0.0217,
      window_prompt_tokens: 560000,
      window_completion_tokens: 175000,
    },
  ],
  daily: [
    {
      date: "2026-09-05",
      chat_spend_usd: 0,
      pipeline_spend_usd: 0.075,
      requests: 0,
    },
    {
      date: "2026-09-06",
      chat_spend_usd: 0.749,
      pipeline_spend_usd: 0.075,
      requests: 62,
    },
  ],
}

const chatMessage = (
  id: string,
  role: "user" | "assistant",
  content: string,
): Message => ({
  id,
  role,
  content,
  chunks_used: null,
  model_used: role === "assistant" ? "gpt-oss-120b" : null,
  tokens_prompt: null,
  tokens_completion: null,
  generation_ms: null,
  retrieval_count: null,
  thinking_transcript: null,
  tool_events: null,
  thinking_ms: null,
  research_prompt_tokens: null,
  research_completion_tokens: null,
  thinking_hidden: false,
  created_at: "2026-01-01T00:00:00Z",
})

/** A conversation with real turns, so the transcript is a scrolling region. */
const populatedConversationFixtures: Seed[] = [
  [queries.courseQuery(COURSE_ID).queryKey, course],
  [queries.conversationsQuery(COURSE_ID).queryKey, []],
  [queries.pinnedConversationsQuery(COURSE_ID).queryKey, []],
  [queries.userQuery.queryKey, user],
  [
    queries.conversationDetailQuery(COURSE_ID, CONVERSATION_ID).queryKey,
    {
      messages: [
        chatMessage("message-1", "user", "What is recursion?"),
        chatMessage(
          "message-2",
          "assistant",
          "A function that calls itself on a smaller input until it hits a base case.",
        ),
      ],
      notes: [],
      feedback: [],
      flags: [],
      prompt_analyses: [],
    },
  ],
]

const creditTransferWorkspace: Course = {
  ...course,
  id: "ws-ct",
  kind: "credit_transfer",
  name: "Credit transfer",
  description: null,
  semester_label: null,
  course_code: null,
  my_role: "teacher",
  case_retention_days: 90,
}

/** One partial match, one weak candidate collapsed, one plan ruled out. */
const caseAssessment: CaseAssessment = {
  version: 1,
  language: "en",
  summary: "DD1337 partly corresponds to IB130N.",
  external_courses: [
    {
      file: "DD1337.pdf",
      attachment_id: "att-1",
      url: "/api/workspaces/ws-ct/conversations/case-1/attachments/att-1/file",
      code: "DD1337",
      name: "Programmeringsteknik",
      institution: "KTH",
      credits: 7.5,
      level: "G1N",
      level_note: "First cycle",
      outcome_count: 6,
      examination: "labs and exam",
    },
  ],
  candidates: [
    {
      code: "IB130N",
      name: "Introduktion till data- och systemvetenskap",
      plan_version: "HT2020",
      plan_language: "sv",
      plan_url: "https://albatross.it.su.se/api/education/educationplan/pdf/IB130N/HT2020",
      dsv_credits: 7.5,
      dsv_level: "G1N",
      modules: [{ code: "IDSI", name: "Inlämningsuppgift", credits: 3.5 }],
      external_file: "DD1337.pdf",
      external_url: "/api/workspaces/ws-ct/conversations/case-1/attachments/att-1/file",
      external_credits: 7.5,
      external_level: "G1N",
      credits_match: "match",
      level_match: "match",
      verdict: "partial",
      verdict_reason: "Networking is absent from DD1337.",
      overlap_note: "2 of 3 outcomes covered",
      outcomes: [
        { dsv_outcome: "Write simple programs", dsv_page: 1, external_outcome: "Write structured programs", external_page: 2, coverage: "covered" },
        { dsv_outcome: "Explain algorithms", dsv_page: 1, external_outcome: "Analyse algorithms", external_page: 2, coverage: "partly" },
        { dsv_outcome: "Describe computer networks", dsv_page: 2, external_outcome: null, external_page: null, coverage: "gap" },
      ],
      content: [
        { dsv_topic: "Programming in Python", dsv_page: 1, external_topic: "Programming in Java", external_page: 1, coverage: "covered" },
        { dsv_topic: "The shell and the file system", dsv_page: 2, external_topic: "Command line basics", external_page: 2, coverage: "partly", percent: 40 },
        { dsv_topic: "Computer networks", dsv_page: 2, external_topic: null, external_page: null, coverage: "gap" },
      ],
      notes: [{ label: "Language", value: "Python vs Java" }],
    },
    {
      code: "IB440C",
      name: "Programmering 2",
      plan_version: "HT2020",
      plan_language: "sv",
      plan_url: "https://albatross.it.su.se/api/education/educationplan/pdf/IB440C/HT2020",
      dsv_credits: 7.5,
      dsv_level: "G2F",
      modules: [],
      external_file: "DD1337.pdf",
      external_url: null,
      external_credits: 7.5,
      external_level: "G1N",
      credits_match: "match",
      level_match: "differs",
      verdict: "none",
      verdict_reason: "Builds on a first course.",
      overlap_note: "Shared topic area only",
      outcomes: [
        { dsv_outcome: "Build graphical interfaces", dsv_page: 1, external_outcome: null, external_page: null, coverage: "gap" },
      ],
      notes: [],
    },
  ],
  ruled_out: [{ code: "IB138N", name: "Grundläggande programmering", reason: "Same ground as IB130N." }],
  rules: [
    {
      point: "Prior education counts unless there is a substantial difference in what it taught.",
      document: "Regler och handläggningsordning för tillgodoräknande",
      url: "https://medarbetare.su.se/download/rules.pdf",
      page: 2,
    },
    {
      point: "The comparison is made on learning outcomes.",
      document: "Lokal examensordning",
      url: null,
      page: null,
    },
  ],
  searched: 3,
}

// ── Harness ─────────────────────────────────────────────────────────────

type Seed = [readonly unknown[], unknown]

function renderPage(ui: ReactElement, seeds: Seed[]) {
  const queryClient = new QueryClient({
    defaultOptions: {
      queries: { retry: false, refetchOnWindowFocus: false },
      mutations: { retry: false },
    },
  })
  for (const [key, data] of seeds) queryClient.setQueryData(key, data)
  return render(
    createElement(
      I18nextProvider,
      { i18n },
      createElement(QueryClientProvider, { client: queryClient }, ui),
    ),
  )
}

// ── Tests ───────────────────────────────────────────────────────────────

describe("Authenticated pages a11y", () => {
  it("admin user management has no axe violations", async () => {
    const { container, getByText } = renderPage(<UserManagementPanel />, [
      [queries.adminUsersQuery.queryKey, adminUsers],
    ])
    // Confirm the loaded table rendered (not a skeleton) so the axe check
    // is meaningful.
    expect(getByText("student@su.se")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("teacher config page has no axe violations", async () => {
    const { container, getByDisplayValue } = renderPage(
      <ConfigPage useParams={useParams} />,
      [
        [queries.courseQuery(COURSE_ID).queryKey, course],
        [queries.courseKgTokenUsageQuery(COURSE_ID).queryKey, { since: "2026-01-01T00:00:00Z", rows: [] }],
        [queries.modelsQuery.queryKey, { models: [{ id: "llama-3.3-70b", name: "Llama 3.3 70B" }] }],
        [
          queries.chatModelsQuery.queryKey,
          {
            models: [
              {
                model: "llama-3.3-70b",
                display_name: "Llama 3.3 70B",
                provider: "cerebras",
                input_usd_per_mtok: 0.35,
                output_usd_per_mtok: 0.75,
                speed: {
                  samples: 42,
                  window_days: 7,
                  ttft_p50_ms: 1270,
                  ttft_p90_ms: 1830,
                  tokens_per_second_p50: 2164,
                },
              },
            ],
          },
        ],
        [queries.embeddingModelsQuery.queryKey, { models: [{ model: "bge-small", dimensions: 384, benchmark: null }] }],
      ],
    )
    expect(getByDisplayValue("Programming 1")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("teacher documents page has no axe violations", async () => {
    const { container, getByText } = renderPage(
      <DocumentsPage useParams={useParams} />,
      [
        [queries.courseQuery(COURSE_ID).queryKey, course],
        [queries.courseDocumentsQuery(COURSE_ID).queryKey, documents],
      ],
    )
    expect(getByText("lecture-1.pdf")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("teacher members page has no axe violations", async () => {
    const { container, getByText } = renderPage(
      <MembersPage useParams={useParams} />,
      [
        [queries.courseQuery(COURSE_ID).queryKey, course],
        [queries.courseMembersQuery(COURSE_ID).queryKey, members],
        [queries.courseRoleSuggestionsQuery(COURSE_ID).queryKey, []],
      ],
    )
    expect(getByText("Student Two")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("student new-chat page has no axe violations", async () => {
    const { container, getByText } = renderPage(
      <NewChatRouteComponent useParams={useParams} />,
      [
        [queries.courseQuery(COURSE_ID).queryKey, course],
        [queries.conversationsQuery(COURSE_ID).queryKey, []],
        [queries.pinnedConversationsQuery(COURSE_ID).queryKey, []],
        [queries.suggestedQuestionsQuery(COURSE_ID).queryKey, { questions: ["What is recursion?"] }],
        [queries.userQuery.queryKey, user],
      ],
    )
    expect(getByText("What is recursion?")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  // The transcript only becomes a scrolling region once it has messages, so
  // the empty new-chat case above never exercised it.
  it("student chat page with a transcript has no axe violations", async () => {
    const { container, getByText } = renderPage(
      <ChatRouteComponent useParams={useConversationParams} />,
      populatedConversationFixtures,
    )
    expect(getByText("What is recursion?")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  // Regression guard for the transcript scroll region (WCAG 2.1.1). axe's
  // `scrollable-region-focusable` rule only fires on an element that actually
  // overflows, which needs real layout; jsdom reports every height as 0, so
  // the axe assertion above passes whether or not the fix is present. These
  // attribute assertions are what would actually fail if someone dropped
  // them, and they are the same three attributes the rule's remedy requires.
  it("transcript scroll region is keyboard reachable", async () => {
    const { container, getByText } = renderPage(
      <ChatRouteComponent useParams={useConversationParams} />,
      populatedConversationFixtures,
    )
    expect(getByText("What is recursion?")).toBeInTheDocument()

    const transcript = container.querySelector<HTMLElement>("section.overflow-y-auto")
    expect(transcript).not.toBeNull()
    // Focusable, so a keyboard-only user can scroll the transcript at all.
    expect(transcript).toHaveAttribute("tabindex", "0")
    // Named, so the extra tab stop is announced as something rather than
    // dropping the user onto an anonymous group (and so <section> resolves to
    // a region landmark rather than a generic element).
    expect(transcript).toHaveAccessibleName("Chat transcript")
  })

  it("teacher conversation themes have no axe violations", async () => {
    const { container, getByText } = renderPage(
      <ConversationsPage useParams={useParams} />,
      [
        [queries.allConversationsQuery(COURSE_ID).queryKey, []],
        [
          queries.conversationTopicsQuery(COURSE_ID).queryKey,
          [
            {
              topic: "Data storage architecture",
              summary: "Students need clarification on how course data is persisted.",
              conversation_count: 3,
              unique_users: 2,
              total_messages: 8,
              conversation_ids: ["conversation-1", "conversation-2", "conversation-3"],
            },
          ],
        ],
        [
          queries.courseFeedbackStatsQuery(COURSE_ID).queryKey,
          { total_up: 0, total_down: 0, categories: [] },
        ],
        [queries.conversationFlagKindsQuery(COURSE_ID).queryKey, {}],
      ],
    )
    expect(getByText("Data storage architecture")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("teacher help page has no axe violations", async () => {
    const { container, getByText } = renderPage(<TeacherHelpPage />, [])
    expect(getByText("Set up Minerva for your course")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("admin course management has no axe violations", async () => {
    const { container, getByText } = renderPage(<CourseManagementPanel />, [
      [queries.adminCoursesQuery.queryKey, [course, archivedCourse]],
      [queries.adminUsersQuery.queryKey, adminUsers],
      [queries.adminMergeSuggestionsQuery.queryKey, []],
    ])
    expect(getByText("Programming 2")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("admin course management has no axe violations with rows selected", async () => {
    // The bulk action bar only mounts once something is ticked, so the
    // default render never sees it.
    const { container, getByText, getAllByRole } = renderPage(
      <CourseManagementPanel />,
      [
        [queries.adminCoursesQuery.queryKey, [course, archivedCourse]],
        [queries.adminUsersQuery.queryKey, adminUsers],
        [queries.adminMergeSuggestionsQuery.queryKey, []],
      ],
    )
    // First checkbox is the header select-all.
    getAllByRole("checkbox")[0].click()
    expect(getByText("Edit settings")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("admin Daisy imports has no axe violations", async () => {
    const { container, getByText } = renderPage(<DaisyImportsPanel />, [
      [queries.daisyPendingQuery.queryKey, daisyPending],
    ])
    expect(getByText("Programming 1 VT2026")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("admin defaults has no axe violations", async () => {
    const { container, getByText } = renderPage(<AdminDefaultsPanel />, [
      [["admin", "system-defaults"], systemDefaults],
    ])
    expect(getByText("Default temperature")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("admin role rules has no axe violations", async () => {
    const { container, getByText } = renderPage(<RoleRulesPanel />, [
      [queries.adminRoleRulesQuery.queryKey, roleRules],
      [
        queries.adminRoleRuleAttributeValuesQuery.queryKey,
        { by_attribute: {}, min_users: 2 },
      ],
    ])
    expect(getByText("DSV staff to teacher")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("admin per-user AI usage has no axe violations", async () => {
    const { container, getByText } = renderPage(
      <AdminUserUsagePage useParams={() => ({ userId: "user-1" })} />,
      [[queries.adminUserUsageQuery("user-1", 30).queryKey, ownerUsage]],
    )
    expect(getByText("AI usage for Teacher One")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("teacher AI usage has no axe violations", async () => {
    const { container, getAllByText } = renderPage(<OwnerUsagePage />, [
      [queries.userQuery.queryKey, user],
      [queries.teacherUsageQuery(30).queryKey, ownerUsage],
    ])
    // The course name appears twice on a loaded page: the per-course
    // table and the course picker in the limit-increase card.
    expect(getAllByText("Database Systems (DBSYS)")).toHaveLength(2)
    expect(await axe(container)).toHaveNoViolations()
  })

  it("home page with a staff tool has no axe violations", async () => {
    const staffTool: Course = {
      ...course,
      id: "workspace-ct",
      kind: "credit_transfer",
      name: "Credit transfer",
      description: null,
      semester_label: null,
      course_code: null,
      my_role: "teacher",
    }
    const { container, getByText } = renderPage(<Home />, [
      [queries.userQuery.queryKey, user],
      [queries.coursesQuery.queryKey, [staffTool, course]],
      [queries.unreadCountsQuery.queryKey, {}],
    ])
    // The staff tool gets its own section, apart from the term-grouped courses.
    expect(getByText("Staff tools")).toBeInTheDocument()
    expect(getByText("Credit transfer")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("credit transfer case files have no axe violations", async () => {
    const files = [
      {
        id: "att-1",
        conversation_id: "conv-1",
        filename: "KTH DD1337 kursplan.pdf",
        mime_type: "application/pdf",
        size_bytes: 22403,
        text_chars: 3487,
        created_at: "2026-11-04T10:00:00Z",
      },
      {
        id: "att-2",
        conversation_id: "conv-1",
        filename: "scan.pdf",
        mime_type: "application/pdf",
        size_bytes: 9000,
        text_chars: 3,
        created_at: "2026-11-04T10:01:00Z",
      },
    ]
    const { container, getByText, getByRole } = renderPage(
      <AttachmentsBar courseId="ws-ct" conversationId="conv-1" />,
      [[queries.attachmentsQuery("ws-ct", "conv-1").queryKey, files]],
    )
    expect(getByText("KTH DD1337 kursplan.pdf")).toBeInTheDocument()
    expect(getByRole("button", { name: "Remove scan.pdf" })).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("starting a credit transfer case has no axe violations", async () => {
    const { container, getByRole } = renderPage(
      <AttachmentsBar courseId="ws-ct" conversationId={null} />,
      [],
    )
    expect(getByRole("button", { name: /Attach syllabus/ })).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("credit transfer assessment has no axe violations", async () => {
    const { container, getByText, getAllByRole, getByRole, queryByText } = renderPage(
      <AssessmentView assessment={caseAssessment} />,
      [],
    )
    expect(getByText("Partial overlap")).toBeInTheDocument()
    expect(getByText("Networking is absent from DD1337.")).toBeInTheDocument()
    // Staff decide: no recommendation and no advisory banner.
    expect(queryByText(/Suggestion|Advisory|credited/i)).toBeNull()
    // Citations open the cited page of either document.
    const cites = getAllByRole("link", { name: /IB130N p\.1/ })
    expect(cites[0]).toHaveAttribute("href", expect.stringMatching(/IB130N\/HT2020#page=1$/))
    expect(getAllByRole("link", { name: /DD1337 p\.2/ })[0]).toHaveAttribute(
      "href",
      expect.stringMatching(/attachments\/att-1\/file#page=2$/),
    )
    // Rule points cite their document, at the page when it is known.
    expect(getByRole("heading", { name: "What SU's rules say" })).toBeInTheDocument()
    expect(
      getByRole("link", { name: /Regler och handläggningsordning för tillgodoräknande p\.2/ }),
    ).toHaveAttribute("href", "https://medarbetare.su.se/download/rules.pdf#page=2")
    expect(getByText("Lokal examensordning")).toBeInTheDocument()
    // The weak candidate starts collapsed, behind a disclosure button.
    expect(getByRole("button", { name: "Show details" })).toHaveAttribute("aria-expanded", "false")
    expect(getByText(/1 more DSV course searched/)).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("credit transfer case page has no axe violations", async () => {
    const assessed = {
      ...chatMessage("message-2", "assistant", "Rendered assessment"),
      assessment: caseAssessment,
    }
    const { container, getByText, getByRole } = renderPage(
      <ChatRouteComponent useParams={() => ({ courseId: "ws-ct", conversationId: "case-1" })} />,
      [
        [queries.courseQuery("ws-ct").queryKey, creditTransferWorkspace],
        [
          queries.conversationsQuery("ws-ct").queryKey,
          [
            {
              id: "case-1",
              workspace_id: "ws-ct",
              title: "KTH: DD1337 Programmeringsteknik",
              pinned: false,
              created_at: "2026-11-04T10:00:00Z",
              updated_at: "2026-11-04T10:05:00Z",
            },
          ],
        ],
        [queries.pinnedConversationsQuery("ws-ct").queryKey, []],
        [queries.userQuery.queryKey, user],
        [queries.attachmentsQuery("ws-ct", "case-1").queryKey, []],
        [
          queries.conversationDetailQuery("ws-ct", "case-1").queryKey,
          {
            messages: [chatMessage("message-1", "user", "Assess this."), assessed],
            notes: [],
            feedback: [],
            flags: [],
            prompt_analyses: [],
          },
        ],
      ],
    )
    expect(getByRole("heading", { name: "KTH: DD1337 Programmeringsteknik" })).toBeInTheDocument()
    expect(getByRole("button", { name: "Export as PDF" })).toBeInTheDocument()
    // The assessment replaces the markdown body of its message.
    expect(getByText("IB130N: Introduktion till data- och systemvetenskap")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("credit transfer chats tab has no axe violations", async () => {
    const { container, getByText } = renderPage(
      <CreditTransferWorkspacePage workspace={creditTransferWorkspace} tab="chats" />,
      [
        [
          queries.creditTransferSummaryQuery("ws-ct").queryKey,
          { plan_count: 214, plans_changed_this_week: 2, plans_checked_at: "2026-11-04T04:10:00Z", my_case_count: 1, case_retention_days: 90 },
        ],
        [
          queries.creditTransferCasesQuery("ws-ct").queryKey,
          [
            {
              id: "case-1",
              title: "KTH: DD1337 Programmeringsteknik",
              created_at: "2026-11-04T10:00:00Z",
              updated_at: "2026-11-04T10:05:00Z",
              deleted_on: "2027-02-02T10:05:00Z",
              attachments: ["DD1337.pdf"],
              best_match: { code: "IB130N", verdict: "partial" },
              candidate_count: 2,
            },
          ],
        ],
      ],
    )
    expect(getByText("KTH: DD1337 Programmeringsteknik")).toBeInTheDocument()
    expect(getByText("Partial")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("credit transfer plans tab has no axe violations", async () => {
    const { container, getByText } = renderPage(
      <CreditTransferWorkspacePage workspace={creditTransferWorkspace} tab="plans" />,
      [
        [
          queries.creditTransferSummaryQuery("ws-ct").queryKey,
          { plan_count: 214, plans_changed_this_week: 2, plans_checked_at: "2026-11-04T04:10:00Z", my_case_count: 1, case_retention_days: 90 },
        ],
        [
          queries.dsvPlansQuery("ws-ct").queryKey,
          [
            {
              code: "IB440C",
              name_sv: "Programmering 2",
              name_en: "Programming 2",
              ects: 7.5,
              level: "G2F",
              latest: { valid_from: "HT2020", files: [{ language: "sv", pdf_url: "https://albatross.it.su.se/x" }] },
              older_versions: ["VT2015", "VT2013"],
              status: "indexed",
              changed_this_week: true,
            },
            {
              code: "DA1003",
              name_sv: "Datorstödd rapportframställning",
              name_en: null,
              ects: 7.5,
              level: null,
              latest: null,
              older_versions: [],
              status: "discontinued",
              changed_this_week: false,
            },
          ],
        ],
      ],
    )
    expect(getByText("VT2015, VT2013")).toBeInTheDocument()
    expect(getByText("Discontinued")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("credit transfer rules tab has no axe violations", async () => {
    const section = "https://medarbetare.su.se/vart-su/styrning/regelboken/utbildning"
    const { container, getByText, getByRole } = renderPage(
      <CreditTransferWorkspacePage workspace={creditTransferWorkspace} tab="rules" />,
      [
        [
          queries.creditTransferSummaryQuery("ws-ct").queryKey,
          { plan_count: 214, plans_changed_this_week: 2, plans_checked_at: "2026-11-04T04:10:00Z", my_case_count: 1, case_retention_days: 90 },
        ],
        [
          queries.suRulesQuery("ws-ct").queryKey,
          {
            checked_at: "2026-11-05T04:00:00Z",
            documents: [
              {
                url: `${section}/regler-och-handlaggningsordning-for-tillgodoraknande`,
                title: "Regler och handläggningsordning för tillgodoräknande",
                category: "Regler",
                updated_on: "2026-08-24",
                files: [
                  { url: "https://medarbetare.su.se/download/18.1/1/Regler.pdf", title: "Regler och handläggningsordning för tillgodoräknande" },
                  { url: "https://medarbetare.su.se/download/18.2/2/Handbok.pdf", title: "Handbok i ärendehandläggning" },
                ],
                status: "indexed",
              },
              {
                url: `${section}/regler-for-stipendier-med-aterbetalningskrav`,
                title: "Regler för stipendier med återbetalningskrav",
                category: "Regler",
                updated_on: "2026-04-29",
                files: [],
                status: "indexing",
              },
              {
                url: "https://medarbetare.su.se/download/18.3/3/Lista.pdf",
                title: "Lista över stödformer för riktat pedagogiskt stöd",
                category: "Stöddokument",
                updated_on: null,
                files: [],
                status: "failed",
              },
            ],
          },
        ],
      ],
    )
    expect(getByRole("table", { name: "Stöddokument" })).toBeInTheDocument()
    expect(getByText("Handbok i ärendehandläggning")).toBeInTheDocument()
    expect(getByText("Could not be read")).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("AI assistants page has no axe violations", async () => {
    const { container, getByText, getByRole } = renderPage(<AssistantsPage />, [
      [
        queries.mcpConnectionsQuery.queryKey,
        {
          mcp_url: "https://minerva.dsv.su.se/mcp",
          allowed: true,
          connections: [
            {
              id: "grant-1",
              client_name: "Example Assistant",
              client_id: "https://assistant.example/oauth/mcp-client.json",
              connected_at: "2026-10-30T09:00:00Z",
              last_used_at: "2026-11-04T09:00:00Z",
            },
          ],
        },
      ],
    ])
    expect(getByText("https://minerva.dsv.su.se/mcp")).toBeInTheDocument()
    expect(getByRole("button", { name: "Revoke Example Assistant" })).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })

  it("assistant consent page has no axe violations", async () => {
    const { container, getByRole } = renderPage(<ConnectPage requestId="req-1" />, [
      [
        ["oauth", "requests", "req-1"],
        {
          id: "req-1",
          client_name: "Example Assistant",
          client_id: "https://assistant.example/oauth/mcp-client.json",
          redirect_host: "localhost",
          redirect_is_loopback: true,
          scope: "minerva:read",
        },
      ],
    ])
    expect(getByRole("button", { name: "Approve" })).toBeInTheDocument()
    expect(await axe(container)).toHaveNoViolations()
  })
})

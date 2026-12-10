import { useId, useState } from "react"
import { useTranslation } from "react-i18next"
import { ChevronDown, ChevronRight } from "lucide-react"
import type {
  AssessmentCandidate,
  CaseAssessment,
  Coverage,
  ExternalCourse,
  FactMatch,
  RulePoint,
} from "@/lib/types"
import { TONE_CLASS, VERDICT_TONE, type Tone } from "./tones"

export function StatusBadge({ tone, children }: { tone: Tone; children: React.ReactNode }) {
  return (
    <span
      className={`inline-flex items-center whitespace-nowrap rounded-full border px-2 py-0.5 text-xs font-medium ${TONE_CLASS[tone]}`}
    >
      {children}
    </span>
  )
}

const COVERAGE_TONE: Record<Coverage, Tone> = { covered: "ok", partly: "warn", gap: "bad" }
const MATCH_TONE: Record<FactMatch, Tone> = { match: "ok", differs: "warn", unknown: "neutral" }

/** `7.5` and `4`, in the reader's locale. */
function useCredits() {
  const { i18n } = useTranslation()
  return (n: number | null | undefined) =>
    n == null ? null : new Intl.NumberFormat(i18n.language, { maximumFractionDigits: 1 }).format(n)
}

/**
 * A page citation: opens the document at the page in a new tab. The PDF
 * viewer reads `#page=N`; a text attachment simply opens.
 */
function Cite({ href, label, page }: { href: string | null; label: string; page: number | null }) {
  const { t } = useTranslation("student")
  if (!href || page == null) return null
  return (
    <a
      href={`${href}#page=${page}`}
      target="_blank"
      rel="noopener noreferrer"
      className="ml-1 inline-block whitespace-nowrap rounded bg-blue-50 px-1.5 text-[11px] font-medium text-blue-800 underline-offset-2 hover:underline dark:bg-blue-950/60 dark:text-blue-200"
    >
      {t("creditTransfer.assessment.cite", { doc: label, page })}
      <span className="sr-only"> ({t("creditTransfer.opensInNewTab")})</span>
    </a>
  )
}

/**
 * The structured kind of answer in a credit transfer chat: one card per
 * candidate DSV course (facts, outcome-by-outcome mapping, overlap), weak
 * candidates collapsed, what SU's rules say about the application, and the
 * plans searched without a match.
 *
 * `writing` is the plan code of the card the model is still writing,
 * while the reply streams. That card is always shown open and without a
 * verdict, because the verdict is written after the tables it belongs to
 * and a card short of it would otherwise read as "no overlap".
 */
export function AssessmentView({
  assessment,
  writing,
}: {
  assessment: CaseAssessment
  writing?: string | null
}) {
  const { t } = useTranslation("student")
  const unfinished = (c: AssessmentCandidate) => c.code === writing
  const strong = assessment.candidates.filter(
    (c) => c.verdict !== "none" || unfinished(c),
  )
  const weak = assessment.candidates.filter(
    (c) => c.verdict === "none" && !unfinished(c),
  )
  return (
    <div className="space-y-3 text-sm" data-assessment>
      {assessment.summary && <p>{assessment.summary}</p>}
      {assessment.external_courses.map((e) => (
        <ExternalFacts key={e.file} course={e} />
      ))}
      {assessment.candidates.length === 0 && (
        <p className="text-muted-foreground">{t("creditTransfer.assessment.noCandidates")}</p>
      )}
      {strong.map((c) => (
        <CandidateCard
          key={c.code}
          candidate={c}
          defaultOpen
          writing={unfinished(c)}
        />
      ))}
      {weak.map((c) => (
        <CandidateCard key={c.code} candidate={c} defaultOpen={false} />
      ))}
      {assessment.rules && assessment.rules.length > 0 && (
        <RulesCard rules={assessment.rules} />
      )}
      {assessment.ruled_out.length > 0 && <RuledOut items={assessment.ruled_out} />}
    </div>
  )
}

function ExternalFacts({ course }: { course: ExternalCourse }) {
  const { t } = useTranslation("student")
  const credits = useCredits()
  const name = [course.code, course.name].filter(Boolean).join(" ") || course.file
  const parts = [
    course.institution,
    course.credits != null
      ? t("creditTransfer.assessment.ects", { credits: credits(course.credits) })
      : t("creditTransfer.assessment.creditsUnknown"),
    [course.level, course.level_note].filter(Boolean).join(", "),
    course.outcome_count != null
      ? t("creditTransfer.assessment.outcomeCount", { count: course.outcome_count })
      : null,
    course.examination
      ? t("creditTransfer.assessment.examination", { examination: course.examination })
      : null,
  ].filter(Boolean)
  return (
    <p className="text-muted-foreground">
      <span className="font-semibold text-foreground">
        {t("creditTransfer.assessment.externalCourse")}:
      </span>{" "}
      {name}. {parts.join(". ")}.
      {course.source_url && (
        <>
          {" "}
          <a
            href={course.source_url}
            target="_blank"
            rel="noopener noreferrer"
            className="underline hover:text-foreground"
          >
            {t("creditTransfer.assessment.sourcePage")}
            <span className="sr-only"> ({t("creditTransfer.opensInNewTab")})</span>
          </a>
        </>
      )}
      {course.url && (
        <>
          {" "}
          <a
            href={course.url}
            target="_blank"
            rel="noopener noreferrer"
            className="underline hover:text-foreground"
          >
            {course.file}
            <span className="sr-only"> ({t("creditTransfer.opensInNewTab")})</span>
          </a>
        </>
      )}
    </p>
  )
}

function CandidateCard({
  candidate: c,
  defaultOpen,
  writing = false,
}: {
  candidate: AssessmentCandidate
  defaultOpen: boolean
  /** Still being written: no verdict yet, and it cannot be collapsed. */
  writing?: boolean
}) {
  const { t } = useTranslation("student")
  const credits = useCredits()
  const [open, setOpen] = useState(defaultOpen)
  const headingId = useId()
  const bodyId = useId()
  const covered = c.outcomes.filter((o) => o.coverage === "covered").length
  const partly = c.outcomes.filter((o) => o.coverage === "partly").length
  // Absent from assessments made before the content table (version 4).
  const content = c.content ?? []
  const contentCovered = content.filter((x) => x.coverage === "covered").length
  const contentPartly = content.filter((x) => x.coverage === "partly").length
  const externalLabel = c.external_file.replace(/\.[^.]+$/, "")
  const verdictText =
    c.verdict === "full"
      ? t("creditTransfer.verdict.full")
      : c.verdict === "partial"
        ? t("creditTransfer.verdict.partial")
        : t("creditTransfer.verdict.none")

  return (
    <section
      aria-labelledby={headingId}
      className="rounded-lg border bg-background break-inside-avoid"
    >
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-t-lg border-b bg-muted/40 px-4 py-3">
        {/* h2: the card follows the chat's h1 in the reading order. */}
        <h2 id={headingId} className="font-semibold">
          <a
            href={c.plan_url}
            target="_blank"
            rel="noopener noreferrer"
            className="hover:underline"
          >
            {c.code}: {c.name}
            <span className="sr-only"> ({t("creditTransfer.opensInNewTab")})</span>
          </a>{" "}
          <span className="text-xs font-normal text-muted-foreground">
            {t("creditTransfer.assessment.planVersion", { version: c.plan_version })}
          </span>
        </h2>
        {writing ? (
          <span className="text-xs text-muted-foreground">
            {t("creditTransfer.assessment.writingCard")}
          </span>
        ) : (
          <StatusBadge tone={VERDICT_TONE[c.verdict]}>{verdictText}</StatusBadge>
        )}
      </div>

      {!open && !writing && (
        <div className="flex flex-wrap items-center gap-2 px-4 py-2 text-muted-foreground">
          <span>{c.overlap_note || c.verdict_reason}</span>
          <button
            type="button"
            className="inline-flex items-center gap-1 underline hover:text-foreground print:hidden"
            aria-expanded={false}
            aria-controls={bodyId}
            onClick={() => setOpen(true)}
          >
            <ChevronRight className="h-3.5 w-3.5" aria-hidden="true" />
            {t("creditTransfer.assessment.showDetails")}
          </button>
        </div>
      )}

      <div id={bodyId} hidden={!open && !writing} className="space-y-3 px-4 py-3">
        {!defaultOpen && (
          <button
            type="button"
            className="inline-flex items-center gap-1 text-xs text-muted-foreground underline hover:text-foreground print:hidden"
            aria-expanded
            aria-controls={bodyId}
            onClick={() => setOpen(false)}
          >
            <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
            {t("creditTransfer.assessment.hideDetails")}
          </button>
        )}
        <dl className="flex flex-wrap gap-x-6 gap-y-2">
          <Fact label={t("creditTransfer.assessment.credits")}>
            {t("creditTransfer.assessment.versus", {
              dsv: credits(c.dsv_credits) ?? "?",
              external: credits(c.external_credits) ?? "?",
            })}{" "}
            <StatusBadge tone={MATCH_TONE[c.credits_match]}>
              {t(`creditTransfer.match.${c.credits_match}`)}
            </StatusBadge>
          </Fact>
          <Fact label={t("creditTransfer.assessment.level")}>
            {t("creditTransfer.assessment.versus", {
              dsv: c.dsv_level ?? "?",
              external: c.external_level ?? "?",
            })}{" "}
            <StatusBadge tone={MATCH_TONE[c.level_match]}>
              {t(`creditTransfer.match.${c.level_match}`)}
            </StatusBadge>
          </Fact>
          {c.overlap_percent && (
            <Fact label={t("creditTransfer.assessment.estimatedOverlap")}>
              {c.overlap_percent.low === c.overlap_percent.high
                ? t("creditTransfer.assessment.percent", { value: c.overlap_percent.low })
                : t("creditTransfer.assessment.percentRange", c.overlap_percent)}
              {c.overlap_credits != null && c.dsv_credits != null && (
                <span className="font-normal text-muted-foreground">
                  {", "}
                  {t("creditTransfer.assessment.overlapCredits", {
                    credits: credits(c.overlap_credits),
                    total: credits(c.dsv_credits),
                  })}
                </span>
              )}
            </Fact>
          )}
          <Fact label={t("creditTransfer.assessment.outcomesCovered")}>
            {t("creditTransfer.assessment.coveredOf", { covered, total: c.outcomes.length })}
            {partly > 0 && (
              <span className="font-normal text-muted-foreground">
                {" "}
                {t("creditTransfer.assessment.partlyCount", { count: partly })}
              </span>
            )}
          </Fact>
          {content.length > 0 && (
            <Fact label={t("creditTransfer.assessment.contentCovered")}>
              {t("creditTransfer.assessment.coveredOf", {
                covered: contentCovered,
                total: content.length,
              })}
              {contentPartly > 0 && (
                <span className="font-normal text-muted-foreground">
                  {" "}
                  {t("creditTransfer.assessment.partlyCount", { count: contentPartly })}
                </span>
              )}
            </Fact>
          )}
          {c.notes.map((n) => (
            <Fact key={n.label} label={n.label}>
              {n.value}
            </Fact>
          ))}
        </dl>

        {c.outcomes.length > 0 && (
          <CoverageTable
            candidate={c}
            rows={c.outcomes.map((o) => ({
              dsv: o.dsv_outcome,
              dsvPage: o.dsv_page,
              external: o.external_outcome,
              externalPage: o.external_page,
              coverage: o.coverage,
              percent: o.percent,
            }))}
            tableLabel={t("creditTransfer.assessment.outcomeTable", { code: c.code })}
            dsvHeading={t("creditTransfer.assessment.dsvOutcome", { code: c.code })}
            externalHeading={t("creditTransfer.assessment.externalOutcome", {
              course: externalLabel,
            })}
            emptyLabel={t("creditTransfer.assessment.noCorresponding")}
            writing={writing}
          />
        )}

        {content.length > 0 && (
          <CoverageTable
            candidate={c}
            rows={content.map((x) => ({
              dsv: x.dsv_topic,
              dsvPage: x.dsv_page,
              external: x.external_topic,
              externalPage: x.external_page,
              coverage: x.coverage,
              percent: x.percent,
            }))}
            tableLabel={t("creditTransfer.assessment.contentTable", { code: c.code })}
            dsvHeading={t("creditTransfer.assessment.dsvContent", { code: c.code })}
            externalHeading={t("creditTransfer.assessment.externalContent", {
              course: externalLabel,
            })}
            emptyLabel={t("creditTransfer.assessment.noCorrespondingContent")}
            writing={writing}
          />
        )}

        {/* What overlaps and what is missing. Deliberately no recommended
            decision: the staff member reading this makes it. */}
        {c.verdict_reason && (
          <div className="rounded-md border bg-muted/40 px-3 py-2">
            <p className="font-semibold">{t("creditTransfer.assessment.analysis")}</p>
            <p className="mt-1 text-[13px]">{c.verdict_reason}</p>
          </div>
        )}
      </div>
    </section>
  )
}

/** One row of either comparison table. */
interface CoverageRow {
  dsv: string
  dsvPage: number | null
  external: string | null
  externalPage: number | null
  coverage: Coverage
  percent?: number | null
}

/**
 * One of a candidate's two comparison tables: the DSV side, the closest
 * thing in the external course, and how far it is covered. The learning
 * outcomes and the course content are compared the same way and differ
 * only in their headings.
 */
function CoverageTable({
  candidate: c,
  rows,
  tableLabel,
  dsvHeading,
  externalHeading,
  emptyLabel,
  writing = false,
}: {
  candidate: AssessmentCandidate
  rows: CoverageRow[]
  tableLabel: string
  dsvHeading: string
  externalHeading: string
  emptyLabel: string
  /**
   * The card is still being written. A row arrives field by field, so
   * one that has no external text yet may simply not have reached it:
   * the cell stays blank until the card is finished rather than saying
   * there is no counterpart.
   */
  writing?: boolean
}) {
  const { t } = useTranslation("student")
  const externalLabel = c.external_file.replace(/\.[^.]+$/, "")
  return (
    // A wide table scrolls sideways on a narrow screen, so the
    // region takes focus for keyboard users (see chat-surface.tsx).
    <section
      className="overflow-x-auto"
      // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex
      tabIndex={0}
      aria-label={tableLabel}
    >
      <table className="w-full border-collapse text-[13px]">
        <thead>
          <tr className="border-b text-left text-muted-foreground">
            <th scope="col" className="w-[40%] py-2 pr-3 font-medium">
              {dsvHeading}
            </th>
            <th scope="col" className="w-[40%] py-2 pr-3 font-medium">
              {externalHeading}
            </th>
            <th scope="col" className="py-2 font-medium">
              {t("creditTransfer.assessment.coverage")}
            </th>
          </tr>
        </thead>
        <tbody>
          {rows.map((row, i) => (
            <tr key={i} className="border-b align-top last:border-b-0">
              <td className="py-2 pr-3">
                {row.dsv}
                <Cite href={c.plan_url} label={c.code} page={row.dsvPage} />
              </td>
              <td className="py-2 pr-3">
                {row.external ??
                  (writing ? null : (
                    <span className="text-muted-foreground">{emptyLabel}</span>
                  ))}
                {row.external && (
                  <Cite href={c.external_url} label={externalLabel} page={row.externalPage} />
                )}
              </td>
              <td className="py-2">
                <StatusBadge tone={COVERAGE_TONE[row.coverage]}>
                  {row.coverage === "partly" && row.percent != null
                    ? t("creditTransfer.coverage.partlyPercent", { percent: row.percent })
                    : t(`creditTransfer.coverage.${row.coverage}`)}
                </StatusBadge>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </section>
  )
}

function Fact({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div>
      <dt className="text-xs text-muted-foreground">{label}</dt>
      <dd className="font-medium">{children}</dd>
    </div>
  )
}

/** What SU's rules say about the application, each point linked to the
    rule document (at its page when the excerpt had one). */
function RulesCard({ rules }: { rules: RulePoint[] }) {
  const { t } = useTranslation("student")
  const headingId = useId()
  return (
    <section aria-labelledby={headingId} className="rounded-lg border bg-background break-inside-avoid">
      <h2
        id={headingId}
        className="rounded-t-lg border-b bg-muted/40 px-4 py-3 font-semibold"
      >
        {t("creditTransfer.assessment.rulesTitle")}
      </h2>
      <ul className="list-disc space-y-1.5 py-3 pl-9 pr-4">
        {rules.map((r) => (
          <li key={r.point}>
            {r.point}{" "}
            {r.url ? (
              <a
                href={r.page != null ? `${r.url}#page=${r.page}` : r.url}
                target="_blank"
                rel="noopener noreferrer"
                className="inline-block rounded bg-blue-50 px-1.5 text-[11px] font-medium text-blue-800 underline-offset-2 hover:underline dark:bg-blue-950/60 dark:text-blue-200"
              >
                {r.page != null
                  ? t("creditTransfer.assessment.cite", { doc: r.document, page: r.page })
                  : r.document}
                <span className="sr-only"> ({t("creditTransfer.opensInNewTab")})</span>
              </a>
            ) : (
              <span className="text-[11px] text-muted-foreground">
                {r.page != null
                  ? t("creditTransfer.assessment.cite", { doc: r.document, page: r.page })
                  : r.document}
              </span>
            )}
          </li>
        ))}
      </ul>
    </section>
  )
}

function RuledOut({ items }: { items: CaseAssessment["ruled_out"] }) {
  const { t } = useTranslation("student")
  return (
    <details className="text-muted-foreground">
      <summary className="cursor-pointer">
        {t("creditTransfer.assessment.ruledOut", { count: items.length })}
      </summary>
      <ul className="mt-1 list-disc space-y-0.5 pl-6">
        {items.map((r) => (
          <li key={r.code}>
            <span className="font-medium text-foreground">
              {r.code} {r.name}
            </span>
            {r.reason && <>: {r.reason}</>}
          </li>
        ))}
      </ul>
    </details>
  )
}

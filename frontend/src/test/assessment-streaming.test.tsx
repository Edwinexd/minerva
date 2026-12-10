/**
 * The comparison while it is still being written.
 *
 * A credit transfer reply is one schema-bound call, so its cards are
 * drawn from the envelope as it arrives rather than at the end. A card
 * part-way through has no verdict yet (the model writes it after the
 * tables) and rows whose second column has not arrived are not gaps, so
 * neither may be rendered as though it were final.
 */
import { render as rtlRender, screen, within } from "@testing-library/react"
import { I18nextProvider } from "react-i18next"
import i18n from "i18next"
import { describe, expect, it } from "vitest"

import { AssessmentView } from "@/components/credit-transfer/assessment-view"
import type { AssessmentCandidate, CaseAssessment } from "@/lib/types"

// The card's labels all come from the bundles, so it renders under the
// real i18n instance rather than key passthrough.
import "@/i18n"

const render = (ui: React.ReactElement) =>
  rtlRender(<I18nextProvider i18n={i18n}>{ui}</I18nextProvider>)

const candidate = (over: Partial<AssessmentCandidate> = {}): AssessmentCandidate => ({
  code: "IB130N",
  name: "Introduktion till data- och systemvetenskap",
  plan_version: "HT2026",
  plan_language: "sv",
  plan_url: "https://example.org/IB130N.pdf",
  dsv_credits: 7.5,
  dsv_level: "G1N",
  modules: [],
  external_file: "syllabus.txt",
  external_url: null,
  external_credits: 7.5,
  external_level: null,
  credits_match: "match",
  level_match: "unknown",
  verdict: "none",
  verdict_reason: "",
  overlap_note: "",
  overlap_percent: null,
  overlap_credits: null,
  outcomes: [
    {
      dsv_outcome: "redogöra för objektorienterade begrepp",
      dsv_page: 1,
      external_outcome: "explain object oriented concepts",
      external_page: 1,
      coverage: "covered",
      percent: null,
    },
    {
      // The row the model is in the middle of: its second column has
      // not been written yet.
      dsv_outcome: "skriva program",
      dsv_page: 1,
      external_outcome: null,
      external_page: null,
      coverage: "covered",
      percent: null,
    },
  ],
  content: [],
  notes: [],
  ...over,
})

const assessment = (c: AssessmentCandidate): CaseAssessment => ({
  version: 4,
  language: "sv",
  summary: "",
  external_courses: [],
  candidates: [c],
  ruled_out: [],
  rules: [],
  searched: 1,
})

describe("a comparison being written", () => {
  it("shows the card open, with no verdict and no gap it has not decided", () => {
    render(<AssessmentView assessment={assessment(candidate())} writing="IB130N" />)

    // Open: the table is on screen without a click, even though the
    // verdict so far reads "none" (the model has not written one).
    const table = screen.getByRole("table")
    const rows = within(table).getAllByRole("row")
    expect(rows).toHaveLength(3)
    expect(screen.getByText("Comparing...")).toBeInTheDocument()
    expect(screen.queryByText("No meaningful overlap")).not.toBeInTheDocument()
    expect(screen.queryByText("No corresponding outcome")).not.toBeInTheDocument()
  })

  it("renders the finished card exactly as before", () => {
    render(<AssessmentView assessment={assessment(candidate())} />)

    expect(screen.getByText("No meaningful overlap")).toBeInTheDocument()
    expect(screen.queryByText("Comparing...")).not.toBeInTheDocument()
    // A card with no overlap is collapsed, so its table is not shown.
    expect(screen.queryByRole("table")).not.toBeInTheDocument()
  })

  it("names the gap once the card is finished", () => {
    render(
      <AssessmentView
        assessment={assessment(candidate({ verdict: "partial" }))}
      />,
    )

    expect(screen.getByText("No corresponding outcome")).toBeInTheDocument()
  })
})

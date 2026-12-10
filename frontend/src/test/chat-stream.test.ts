/**
 * The SSE state machine in `useChatStream`, driven event by event.
 *
 * A schema-bound reply (credit transfer) is the case these cover: it
 * arrives as reasoning, then either prose read out of the envelope or a
 * named candidate per card, and the three have to hand over to each
 * other without leaving the disclosure pulsing or a stale label up.
 */
import { act, renderHook } from "@testing-library/react"
import { describe, expect, it } from "vitest"

import { useChatStream } from "@/components/chat/use-chat-stream"

interface Read {
  done: boolean
  value?: Uint8Array
}

/**
 * A response whose body is fed one SSE event at a time, so the test can
 * assert on the state between events rather than after the stream ends
 * (`send`'s `finally` resets the live flags).
 */
function sseResponse() {
  const encoder = new TextEncoder()
  const buffered: Read[] = []
  let waiting: ((r: Read) => void) | null = null

  const emit = (read: Read) => {
    if (waiting) {
      const resolve = waiting
      waiting = null
      resolve(read)
    } else {
      buffered.push(read)
    }
  }

  const response = {
    ok: true,
    body: {
      getReader: () => ({
        read: () =>
          new Promise<Read>((resolve) => {
            const next = buffered.shift()
            if (next) resolve(next)
            else waiting = resolve
          }),
      }),
    },
  } as unknown as Response

  return {
    response,
    event: (data: unknown) =>
      emit({
        done: false,
        value: encoder.encode(`data: ${JSON.stringify(data)}\n\n`),
      }),
    close: () => emit({ done: true }),
  }
}

/** Let the hook's reader loop drain what has been emitted so far. */
const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 0))))

describe("useChatStream", () => {
  it("shows the reply's reasoning, then what it is writing", async () => {
    const { result } = renderHook(() => useChatStream("Unknown error"))
    const sse = sseResponse()

    let finished: Promise<boolean> | undefined
    await act(async () => {
      finished = result.current.send("Compare these", async () => sse.response)
    })

    // Research phase: the disclosure opens and closes on the backend's
    // own events, as it always has.
    sse.event({ type: "thinking_token", token: "Searching" })
    await settle()
    expect(result.current.thinkingActive).toBe(true)
    sse.event({ type: "thinking_done", duration_ms: 1200 })
    await settle()
    expect(result.current.thinkingActive).toBe(false)
    expect(result.current.thinkingDurationMs).toBe(1200)

    // Reply call: a reasoning model thinks before it writes anything,
    // and that reopens the disclosure because it is the only progress
    // there is to show.
    sse.event({ type: "thinking_token", token: " the plans" })
    await settle()
    expect(result.current.thinkingActive).toBe(true)
    expect(result.current.thinkingTokens).toBe("Searching the plans")

    // Then the envelope starts: a comparison names each candidate, and
    // the model is no longer thinking.
    sse.event({ type: "writing", code: "IB440C" })
    await settle()
    expect(result.current.writingCode).toBe("IB440C")
    expect(result.current.thinkingActive).toBe(false)

    sse.event({ type: "writing", code: "DA200A" })
    await settle()
    expect(result.current.writingCode).toBe("DA200A")

    sse.close()
    await act(async () => void (await finished))
  })

  it("grows the comparison as its rows arrive", async () => {
    const { result } = renderHook(() => useChatStream("Unknown error"))
    const sse = sseResponse()

    let finished: Promise<boolean> | undefined
    await act(async () => {
      finished = result.current.send("Compare these", async () => sse.response)
    })

    const card = (rows: number) => ({
      version: 4,
      language: "sv",
      summary: "",
      external_courses: [],
      ruled_out: [],
      rules: [],
      searched: 1,
      candidates: [
        {
          code: "IB130N",
          outcomes: Array.from({ length: rows }, (_, i) => ({
            dsv_outcome: `mål ${i + 1}`,
          })),
        },
      ],
    })

    sse.event({ type: "assessment", assessment: card(1), writing: "IB130N" })
    await settle()
    expect(result.current.partialAssessment?.candidates[0].outcomes).toHaveLength(1)
    expect(result.current.writingCode).toBe("IB130N")
    // The model is writing the card, not thinking.
    expect(result.current.thinkingActive).toBe(false)

    sse.event({ type: "assessment", assessment: card(3), writing: "IB130N" })
    await settle()
    expect(result.current.partialAssessment?.candidates[0].outcomes).toHaveLength(3)

    sse.close()
    await act(async () => void (await finished))
  })

  it("drops the writing label as soon as prose arrives", async () => {
    const { result } = renderHook(() => useChatStream("Unknown error"))
    const sse = sseResponse()

    let finished: Promise<boolean> | undefined
    await act(async () => {
      finished = result.current.send("Any rule on this?", async () => sse.response)
    })

    sse.event({ type: "writing", code: "IB440C" })
    await settle()
    expect(result.current.writingCode).toBe("IB440C")

    sse.event({ type: "token", token: "Regelboken " })
    sse.event({ type: "token", token: "says" })
    await settle()
    expect(result.current.writingCode).toBeNull()
    expect(result.current.streamedTokens).toBe("Regelboken says")

    sse.close()
    await act(async () => void (await finished))
  })
})

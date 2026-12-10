import type { RefObject } from "react"
import { render } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"

import { ChatTranscript } from "@/components/chat/chat-transcript"
import type {
  ChatBubbleLabels,
  ChatBubbleMessage,
} from "@/components/chat/chat-bubble"

const bubbleLabels: ChatBubbleLabels = {
  sourceCount: (count) => `${count} sources`,
  unknownSource: "Unknown source",
  sourceUnavailable: "Source unavailable",
}

describe("ChatTranscript", () => {
  it("scrolls its transcript viewport rather than the document on send", () => {
    const scrollTo = vi.fn()
    const scrollIntoView = vi.spyOn(Element.prototype, "scrollIntoView")
    const scrollContainerRef = {
      current: { scrollHeight: 864, scrollTo },
    } as unknown as RefObject<HTMLElement | null>
    const props = {
      scrollContainerRef,
      messages: [] as ChatBubbleMessage[],
      isLoading: false,
      streaming: false,
      streamedTokens: "",
      error: null,
      bubbleLabels,
      assistantResponseLabel: "Assistant response",
    }

    const { rerender } = render(
      <ChatTranscript {...props} pendingUserMsg={null} />,
    )
    rerender(<ChatTranscript {...props} pendingUserMsg="Question" />)

    expect(scrollTo).toHaveBeenCalledWith({ top: 864, behavior: "smooth" })
    expect(scrollIntoView).not.toHaveBeenCalled()
  })

  it("says what the reply is working on while it has no prose to show", () => {
    const scrollContainerRef = {
      current: { scrollHeight: 0, scrollTo: vi.fn() },
    } as unknown as RefObject<HTMLElement | null>
    const props = {
      scrollContainerRef,
      messages: [] as ChatBubbleMessage[],
      isLoading: false,
      pendingUserMsg: null,
      streaming: true,
      streamedTokens: "",
      error: null,
      bubbleLabels,
      assistantResponseLabel: "Assistant response",
    }

    const bare = render(<ChatTranscript {...props} />)
    expect(bare.getByLabelText("Assistant response")).toHaveTextContent(
      "Assistant response",
    )
    bare.unmount()

    // The label replaces the generic one for a screen reader too: the
    // bouncing dots are decorative, so it is the only thing announced.
    const writing = render(
      <ChatTranscript {...props} writingLabel="Comparing IB440C..." />,
    )
    const bubble = writing.getByLabelText("Assistant response")
    expect(bubble).toHaveTextContent("Comparing IB440C...")
    expect(bubble).not.toHaveTextContent("Assistant response")
  })
})

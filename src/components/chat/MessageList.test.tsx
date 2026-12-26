// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, test, vi } from "vitest"
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react"
import type { MouseEvent as ReactMouseEvent } from "react"

import type { FileChangeMetadata, Message } from "@/types/chat"
import MessageList from "./MessageList"
import type { MessageFileAttachment } from "./chatUtils"
import type { AskUserQuestionGroup } from "./ask-user/AskUserQuestionBlock"
import type { PlanCardData } from "./plan-mode/PlanCardBlock"

const originalScrollIntoView = Object.getOwnPropertyDescriptor(Element.prototype, "scrollIntoView")
const originalScrollTo = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTo")

vi.mock("react-i18next", () => ({
  initReactI18next: { type: "3rdParty", init: () => {} },
  useTranslation: () => ({ t: (key: string) => key }),
}))

vi.mock("./MessageBubble", () => ({
  default: ({
    msg,
    executionState,
    goalCompletionReportOverride,
    suppressGoalCompletionFooter,
    hideActionBar,
    forceExpandUserContent,
    footerFiles,
    index,
    onContextMenu,
  }: {
    msg: Message
    executionState?: string | null
    goalCompletionReportOverride?: { status?: string } | null
    suppressGoalCompletionFooter?: boolean
    hideActionBar?: boolean
    forceExpandUserContent?: boolean
    footerFiles?: MessageFileAttachment[]
    index: number
    onContextMenu: (event: ReactMouseEvent, index: number) => void
  }) => (
    <div
      data-testid="message-bubble"
      data-footer-files={JSON.stringify(footerFiles ?? [])}
      data-message-db-id={msg.dbId ?? ""}
      data-execution-state={executionState ?? "none"}
      data-goal-report-status={goalCompletionReportOverride?.status ?? ""}
      data-suppress-goal-footer={suppressGoalCompletionFooter ? "true" : "false"}
      data-hide-action-bar={hideActionBar ? "true" : "false"}
      data-force-expand-user-content={forceExpandUserContent ? "true" : "false"}
      onContextMenuCapture={(event) => onContextMenu(event, index)}
    >
      {msg.content}
    </div>
  ),
}))

vi.mock("./message/ScheduleEntityCard", () => ({
  default: ({ metadata }: { metadata: { entityId: string } }) => (
    <div data-testid="schedule-card">{metadata.entityId}</div>
  ),
}))

vi.mock("./ask-user/AskUserQuestionBlock", () => ({
  default: ({ group }: { group: AskUserQuestionGroup }) => (
    <div data-testid="ask-user-block">{group.requestId}</div>
  ),
}))

vi.mock("./plan-mode/PlanCardBlock", () => ({
  default: ({ data }: { data: PlanCardData }) => (
    <div data-testid="plan-card-block">{data.title}</div>
  ),
}))

beforeEach(() => {
  vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb: FrameRequestCallback) => {
    cb(0)
    return 0
  })
  vi.spyOn(window, "cancelAnimationFrame").mockImplementation(() => {})
  installElementMethod("scrollIntoView")
  installElementMethod("scrollTo")
})

afterEach(() => {
  cleanup()
  vi.useRealTimers()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
  restoreElementMethod("scrollIntoView", originalScrollIntoView)
  restoreElementMethod("scrollTo", originalScrollTo)
})

function installElementMethod(name: "scrollIntoView" | "scrollTo") {
  Object.defineProperty(Element.prototype, name, {
    configurable: true,
    writable: true,
    value: () => {},
  })
}

function restoreElementMethod(
  name: "scrollIntoView" | "scrollTo",
  descriptor: PropertyDescriptor | undefined,
) {
  if (descriptor) {
    Object.defineProperty(Element.prototype, name, descriptor)
  } else {
    delete (Element.prototype as Partial<Record<"scrollIntoView" | "scrollTo", unknown>>)[name]
  }
}

function baseMessage(patch: Partial<Message>): Message {
  return {
    role: "assistant",
    content: "",
    timestamp: "2026-04-26T00:00:00.000Z",
    ...patch,
  } as Message
}

function patchScrollMetrics(
  container: HTMLElement,
  metrics: { scrollHeight: number; clientHeight: number; scrollTop?: number },
) {
  Object.defineProperty(container, "scrollHeight", {
    configurable: true,
    get: () => metrics.scrollHeight,
  })
  Object.defineProperty(container, "clientHeight", {
    configurable: true,
    get: () => metrics.clientHeight,
  })
  if (metrics.scrollTop !== undefined) {
    container.scrollTop = metrics.scrollTop
  }
}

function getScroller(): HTMLElement {
  const el = document.querySelector<HTMLElement>(".overflow-y-auto")
  if (!el) throw new Error("scroll container not found")
  return el
}

function makeMessages(count: number, prefix: string): Message[] {
  return Array.from({ length: count }, (_, i) =>
    baseMessage({
      role: i % 2 === 0 ? "user" : "assistant",
      content: `${prefix}-${i}`,
      dbId: i + 1,
      timestamp: `2026-04-26T00:${String(Math.floor(i / 60)).padStart(2, "0")}:${String(
        i % 60,
      ).padStart(2, "0")}.000Z`,
    }),
  )
}

function selectText(element: HTMLElement, start: number, end: number): void {
  const node = element.firstChild
  if (!node) throw new Error("text node not found")
  const range = document.createRange()
  range.setStart(node, start)
  range.setEnd(node, end)
  const selection = window.getSelection()
  selection?.removeAllRanges()
  selection?.addRange(range)
}

describe("MessageList", () => {
  test("opens the selection actions automatically after selecting message text", async () => {
    render(
      <MessageList
        messages={[baseMessage({ role: "assistant", content: "prefix selected suffix", dbId: 1 })]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        onAddMessageQuote={vi.fn()}
        sessionId="s1"
      />,
    )

    const bubble = screen.getByTestId("message-bubble")
    selectText(bubble, 7, 15)
    document.dispatchEvent(new Event("selectionchange"))

    await waitFor(() => {
      expect(screen.getByText("chat.copy")).toBeTruthy()
      expect(screen.getByText("chat.messageQuote.addToChat")).toBeTruthy()
    })
  })

  test("adds an exact user-message selection to chat from the custom menu", () => {
    const onAddMessageQuote = vi.fn()
    render(
      <MessageList
        messages={[baseMessage({ role: "user", content: "prefix selected suffix", dbId: 1 })]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        onAddMessageQuote={onAddMessageQuote}
        sessionId="s1"
      />,
    )

    const bubble = screen.getByTestId("message-bubble")
    selectText(bubble, 7, 15)
    fireEvent.contextMenu(bubble, { clientX: 20, clientY: 30 })
    fireEvent.click(screen.getByText("chat.messageQuote.addToChat"))

    expect(onAddMessageQuote).toHaveBeenCalledWith({ role: "user", content: "selected" })
    expect(screen.queryByText("chat.messageQuote.addToChat")).toBeNull()
  })

  test("copies the exact assistant selection instead of the whole message", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    })
    render(
      <MessageList
        messages={[baseMessage({ role: "assistant", content: "copy only this part", dbId: 2 })]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        onAddMessageQuote={vi.fn()}
        sessionId="s1"
      />,
    )

    const bubble = screen.getByTestId("message-bubble")
    selectText(bubble, 5, 14)
    fireEvent.contextMenu(bubble, { clientX: 20, clientY: 30 })
    fireEvent.click(screen.getByText("chat.copy"))

    await waitFor(() => expect(writeText).toHaveBeenCalledWith("only this"))
  })

  test("leaves a cross-message selection to the native context menu", () => {
    render(
      <MessageList
        messages={[
          baseMessage({ role: "user", content: "first message", dbId: 1 }),
          baseMessage({ role: "assistant", content: "second message", dbId: 2 }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        onAddMessageQuote={vi.fn()}
        sessionId="s1"
      />,
    )

    const bubbles = screen.getAllByTestId("message-bubble")
    const range = document.createRange()
    range.setStart(bubbles[0]!.firstChild!, 0)
    range.setEnd(bubbles[1]!.firstChild!, 6)
    window.getSelection()?.removeAllRanges()
    window.getSelection()?.addRange(range)
    fireEvent.contextMenu(bubbles[0], { clientX: 20, clientY: 30 })

    expect(screen.queryByText("chat.messageQuote.addToChat")).toBeNull()
  })

  test.each([
    ["default", undefined],
    ["timeline", "timeline" as const],
  ])("reserves the environment lane in %s mode", (_label, displayMode) => {
    render(
      <MessageList
        messages={[baseMessage({ role: "user", content: "hello", dbId: 1 })]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
        displayMode={displayMode}
        environmentInsetPx={348}
      />,
    )

    expect(getScroller().style.paddingRight).toBe("348px")
  })

  test("renders non-meta messages and hides isMeta entries", () => {
    render(
      <MessageList
        messages={[
          baseMessage({ role: "assistant", content: "hidden meta", isMeta: true }),
          baseMessage({ role: "user", content: "visible user message", dbId: 1 }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    expect(screen.getByText("visible user message")).toBeTruthy()
    expect(screen.queryByText("hidden meta")).toBeNull()
  })

  test("centers sub-agent result messages even when persisted as user role", () => {
    render(
      <MessageList
        messages={[
          baseMessage({
            role: "user",
            content: "sub-agent result",
            dbId: 1,
            isSubagentResult: true,
          }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    const row = document.querySelector<HTMLElement>('[data-message-id="1"]')
    expect(row?.className).toContain("justify-items-center")
    expect(row?.className).not.toContain("justify-items-end")
  })

  test("passes execution state only to the current assistant bubble", () => {
    render(
      <MessageList
        messages={[
          baseMessage({ role: "assistant", content: "old task", dbId: 1 }),
          baseMessage({ role: "assistant", content: "current task", dbId: 2 }),
        ]}
        loading
        executionState="running"
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    const bubbles = screen.getAllByTestId("message-bubble")
    expect(bubbles[0].getAttribute("data-execution-state")).toBe("none")
    expect(bubbles[1].getAttribute("data-execution-state")).toBe("running")
  })

  test("keeps failed terminal state on the current assistant bubble after loading ends", () => {
    render(
      <MessageList
        messages={[
          baseMessage({ role: "assistant", content: "old task", dbId: 1 }),
          baseMessage({ role: "assistant", content: "failed task", dbId: 2 }),
        ]}
        loading={false}
        executionState="failed"
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    const bubbles = screen.getAllByTestId("message-bubble")
    expect(bubbles[0].getAttribute("data-execution-state")).toBe("none")
    expect(bubbles[1].getAttribute("data-execution-state")).toBe("failed")
  })

  test("collapses intermediate assistant messages in a completed turn", () => {
    render(
      <MessageList
        messages={[
          baseMessage({
            role: "user",
            content: "question",
            dbId: 1,
            timestamp: "2026-04-26T00:00:00.000Z",
          }),
          baseMessage({
            role: "assistant",
            content: "step one",
            dbId: 2,
            timestamp: "2026-04-26T00:00:03.000Z",
          }),
          baseMessage({
            role: "assistant",
            content: "step two",
            dbId: 3,
            timestamp: "2026-04-26T00:00:07.000Z",
          }),
          baseMessage({
            role: "assistant",
            content: "final answer",
            dbId: 4,
            timestamp: "2026-04-26T00:00:10.000Z",
          }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    expect(screen.getByText("question")).toBeTruthy()
    expect(screen.getByText("final answer")).toBeTruthy()
    expect(screen.getByText("chat.completedTurnCollapsedWithDuration")).toBeTruthy()
    expect(screen.queryByText("step one")).toBeNull()
    expect(screen.queryByText("step two")).toBeNull()
  })

  test("keeps successive Home replies visible while folding work inside a reply", () => {
    render(
      <MessageList
        messages={[
          baseMessage({ role: "user", content: "keep me posted", dbId: 1 }),
          baseMessage({ content: "morning slot available", dbId: 2 }),
          baseMessage({
            content: "registration closes tonight",
            dbId: 3,
            contentBlocks: [
              { type: "thinking", content: "checking" },
              { type: "text", content: "intermediate step" },
              { type: "text", content: "registration closes tonight" },
            ],
          }),
          baseMessage({ content: "south entrance", dbId: 4 }),
        ]}
        separateAssistantReplies
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="home"
      />,
    )

    expect(screen.getByText("morning slot available")).toBeTruthy()
    expect(screen.getByText("registration closes tonight")).toBeTruthy()
    expect(screen.getByText("south entrance")).toBeTruthy()
    expect(screen.queryByText("intermediate step")).toBeNull()
    fireEvent.click(screen.getByRole("button", { expanded: false }))
    expect(screen.getByText("intermediate step")).toBeTruthy()
  })

  test("keeps a scheduled trigger prompt visible instead of folding it into the previous turn", () => {
    render(
      <MessageList
        messages={[
          baseMessage({
            role: "user",
            content: "question",
            dbId: 1,
            timestamp: "2026-04-26T00:00:00.000Z",
          }),
          baseMessage({
            role: "assistant",
            content: "manual answer",
            dbId: 2,
            timestamp: "2026-04-26T00:00:03.000Z",
          }),
          baseMessage({
            role: "user",
            content: "scheduled prompt",
            dbId: 3,
            isCronTrigger: true,
            cronJobName: "Daily summary",
            cronJobId: "job-1",
            timestamp: "2026-04-26T01:00:00.000Z",
          }),
          baseMessage({
            role: "assistant",
            content: "scheduled answer",
            dbId: 4,
            timestamp: "2026-04-26T01:00:05.000Z",
          }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    // The occurrence is its own turn: its prompt explains the answer below it.
    expect(screen.getByText("scheduled prompt")).toBeTruthy()
    expect(screen.getByText("scheduled answer")).toBeTruthy()
    expect(screen.getByText("manual answer")).toBeTruthy()
    expect(screen.queryByText("chat.completedTurnCollapsedWithDuration")).toBeNull()
  })

  test("collapses historical assistant content blocks before the final answer", () => {
    render(
      <MessageList
        messages={[
          baseMessage({ role: "user", content: "question", dbId: 1 }),
          baseMessage({
            role: "assistant",
            content: "final answer",
            dbId: 2,
            usage: { durationMs: 10_000 },
            contentBlocks: [
              { type: "thinking", content: "thinking details", durationMs: 2000 },
              {
                type: "tool_call",
                tool: {
                  callId: "call-1",
                  name: "exec",
                  arguments: "{}",
                  result: "done",
                  durationMs: 3000,
                },
              },
              { type: "text", content: "intermediate note" },
              { type: "text", content: "final answer" },
            ],
          }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    expect(screen.getByText("final answer")).toBeTruthy()
    expect(screen.getByText("chat.completedTurnCollapsedWithDuration")).toBeTruthy()
    expect(screen.queryByText("intermediate note")).toBeNull()

    fireEvent.click(screen.getByRole("button", { expanded: false }))
    expect(screen.getByText("intermediate note")).toBeTruthy()
  })

  test("hoists goal completion reports from collapsed process blocks to the final answer", () => {
    render(
      <MessageList
        messages={[
          baseMessage({ role: "user", content: "goal request", dbId: 1 }),
          baseMessage({
            role: "assistant",
            content: "final summary",
            dbId: 2,
            usage: { durationMs: 10_000, lastInputTokens: 50, outputTokens: 7 },
            contentBlocks: [
              {
                type: "tool_call",
                tool: {
                  callId: "goal-finish-1",
                  name: "goal_finish_request",
                  arguments: "{}",
                  result: JSON.stringify({
                    ok: true,
                    status: "completed",
                    report: {
                      status: "completed",
                      usage: { elapsedSecs: 10, tokensUsed: 0, turnsUsed: 1 },
                    },
                  }),
                },
              },
              { type: "text", content: "final summary" },
            ],
          }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    const finalBubble = screen
      .getAllByTestId("message-bubble")
      .find((bubble) => bubble.textContent === "final summary")
    expect(finalBubble?.getAttribute("data-goal-report-status")).toBe("completed")
    expect(finalBubble?.getAttribute("data-suppress-goal-footer")).toBe("false")

    fireEvent.click(screen.getByRole("button", { expanded: false }))
    expect(
      screen
        .getAllByTestId("message-bubble")
        .some((bubble) => bubble.getAttribute("data-suppress-goal-footer") === "true"),
    ).toBe(true)
  })

  test("keeps scheduled-task cards visible when the completed turn is collapsed", () => {
    render(
      <MessageList
        messages={[
          baseMessage({ role: "user", content: "create a task", dbId: 1 }),
          baseMessage({
            role: "assistant",
            content: "created",
            dbId: 2,
            contentBlocks: [
              { type: "thinking", content: "creating" },
              {
                type: "tool_call",
                tool: {
                  callId: "cron-create-1",
                  name: "manage_cron",
                  arguments: '{"action":"create"}',
                  result: "created",
                  metadata: {
                    kind: "schedule_entity",
                    entityType: "cronTask",
                    entityId: "job-1",
                  },
                },
              },
              { type: "text", content: "created" },
            ],
          }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    expect(screen.getByRole("button", { expanded: false })).toBeTruthy()
    expect(screen.getByTestId("schedule-card").textContent).toBe("job-1")
    expect(screen.queryByTestId("completed-turn-details")).toBeNull()
  })

  test("expands collapsed historical prefix when search targets text inside it", async () => {
    const scrolled: Element[] = []
    vi.spyOn(Element.prototype, "scrollIntoView").mockImplementation(function (this: Element) {
      scrolled.push(this)
    })

    render(
      <MessageList
        messages={[
          baseMessage({ role: "user", content: "question", dbId: 1 }),
          baseMessage({
            role: "assistant",
            content: "final answer",
            dbId: 2,
            contentBlocks: [
              { type: "thinking", content: "thinking details" },
              { type: "text", content: "needle intermediate note" },
              { type: "text", content: "final answer" },
            ],
          }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
        pendingScrollIntent={{ messageId: 2, highlightTerms: ["needle"] }}
      />,
    )

    await waitFor(() => {
      expect(screen.getByText("needle intermediate note")).toBeTruthy()
      expect(scrolled.length).toBeGreaterThan(0)
    })
    expect(scrolled[0]?.textContent).toContain("needle intermediate note")
  })

  test("animates completed turn details out before destroying the hidden subtree", () => {
    vi.useFakeTimers()
    const resizeObservers: Array<{
      callback: ResizeObserverCallback
      observer: ResizeObserver
    }> = []
    class ResizeObserverMock implements ResizeObserver {
      readonly callback: ResizeObserverCallback

      constructor(callback: ResizeObserverCallback) {
        this.callback = callback
        resizeObservers.push({ callback, observer: this })
      }

      observe() {}
      unobserve() {}
      disconnect() {}
    }
    vi.stubGlobal("ResizeObserver", ResizeObserverMock)

    render(
      <MessageList
        messages={[
          baseMessage({ role: "user", content: "question", dbId: 1 }),
          baseMessage({ role: "assistant", content: "step one", dbId: 2 }),
          baseMessage({ role: "assistant", content: "final answer", dbId: 3 }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    const scroller = getScroller()
    const scrollMetrics = { scrollHeight: 1_000, clientHeight: 400, scrollTop: 600 }
    patchScrollMetrics(scroller, scrollMetrics)
    const toggle = screen.getByRole("button", { expanded: false })
    expect(toggle.classList.contains("w-fit")).toBe(true)
    expect(toggle.classList.contains("w-full")).toBe(false)
    expect(toggle.classList.contains("hover:bg-transparent")).toBe(true)
    expect(toggle.closest("[data-message-key]")?.classList.contains("border-b")).toBe(true)
    fireEvent.click(toggle)
    expect(screen.getByText("step one")).toBeTruthy()
    expect(screen.getByTestId("completed-turn-details")).toBeTruthy()
    const collapseGroup = toggle.closest("[data-message-key]")?.parentElement
    const finalReply = document.querySelector('[data-message-id="3"]')
    expect(collapseGroup?.nextElementSibling).toBe(finalReply)
    scrollMetrics.scrollHeight = 1_200
    act(() => {
      for (const { callback, observer } of resizeObservers) callback([], observer)
    })
    expect(scroller.scrollTop).toBe(600)

    fireEvent.click(toggle)
    expect(toggle.getAttribute("aria-expanded")).toBe("false")
    expect(screen.getByText("step one")).toBeTruthy()
    expect(
      screen.getByTestId("completed-turn-details").closest('[aria-hidden="true"]'),
    ).toBeTruthy()

    act(() => vi.runAllTimers())
    expect(screen.queryByText("step one")).toBeNull()
    expect(screen.queryByTestId("completed-turn-details")).toBeNull()
  })

  test("drops the per-message action bar inside the expanded processed fold", () => {
    render(
      <MessageList
        messages={[
          baseMessage({ role: "user", content: "question", dbId: 1 }),
          baseMessage({ role: "assistant", content: "step one", dbId: 2 }),
          baseMessage({ role: "assistant", content: "step two", dbId: 3 }),
          baseMessage({ role: "assistant", content: "final answer", dbId: 4 }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    fireEvent.click(screen.getByRole("button", { expanded: false }))
    const folded = Array.from(
      screen
        .getByTestId("completed-turn-details")
        .querySelectorAll('[data-testid="message-bubble"]'),
    )
    expect(folded.map((bubble) => bubble.getAttribute("data-message-db-id"))).toEqual(["2", "3"])
    for (const bubble of folded) {
      expect(bubble.getAttribute("data-hide-action-bar")).toBe("true")
    }
    for (const dbId of ["1", "4"]) {
      expect(
        document
          .querySelector(`[data-message-id="${dbId}"] [data-testid="message-bubble"]`)
          ?.getAttribute("data-hide-action-bar"),
      ).toBe("false")
    }
  })

  test("does not collapse completed turns when the preference is disabled", () => {
    render(
      <MessageList
        messages={[
          baseMessage({ role: "user", content: "question", dbId: 1 }),
          baseMessage({ role: "assistant", content: "step one", dbId: 2 }),
          baseMessage({ role: "assistant", content: "final answer", dbId: 3 }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
        autoCollapseCompletedTurns={false}
      />,
    )

    expect(screen.queryByText("chat.completedTurnCollapsed")).toBeNull()
    expect(screen.getByText("step one")).toBeTruthy()
  })

  test("renders LoadMoreRow when hasMore is true and click triggers onLoadMore", () => {
    const onLoadMore = vi.fn()
    render(
      <MessageList
        messages={[baseMessage({ role: "user", content: "first message", dbId: 1 })]}
        loading={false}
        agents={[]}
        hasMore
        loadingMore={false}
        onLoadMore={onLoadMore}
        sessionId="s1"
      />,
    )

    fireEvent.click(screen.getByRole("button", { name: "chat.loadMore" }))
    expect(onLoadMore).toHaveBeenCalledTimes(1)
  })

  test("scrolling near top triggers onLoadMore when hasMore", () => {
    const onLoadMore = vi.fn()
    render(
      <MessageList
        messages={[baseMessage({ role: "user", content: "msg", dbId: 1 })]}
        loading={false}
        agents={[]}
        hasMore
        loadingMore={false}
        onLoadMore={onLoadMore}
        sessionId="s1"
      />,
    )

    const el = getScroller()
    patchScrollMetrics(el, { scrollHeight: 2000, clientHeight: 600, scrollTop: 50 })
    act(() => {
      fireEvent.scroll(el)
    })
    expect(onLoadMore).toHaveBeenCalledTimes(1)
  })

  test("scrolling near top is a no-op while loadingMore", () => {
    const onLoadMore = vi.fn()
    render(
      <MessageList
        messages={[baseMessage({ role: "user", content: "msg", dbId: 1 })]}
        loading={false}
        agents={[]}
        hasMore
        loadingMore
        onLoadMore={onLoadMore}
        sessionId="s1"
      />,
    )

    const el = getScroller()
    patchScrollMetrics(el, { scrollHeight: 2000, clientHeight: 600, scrollTop: 50 })
    act(() => {
      fireEvent.scroll(el)
    })
    expect(onLoadMore).not.toHaveBeenCalled()
  })

  test("uses the incognito empty state for empty private sessions", () => {
    render(
      <MessageList
        messages={[]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
        incognito
      />,
    )

    expect(screen.getByText("chat.incognitoEmptyBody")).toBeTruthy()
    expect(screen.queryByText("chat.howCanIHelp")).toBeNull()
  })

  test("uses the default empty state for empty non-private sessions", () => {
    render(
      <MessageList
        messages={[]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    expect(screen.getByText("chat.howCanIHelp")).toBeTruthy()
    expect(screen.queryByText("chat.incognitoEmptyBody")).toBeNull()
  })

  test("uses the knowledge empty state for knowledge conversations", () => {
    render(
      <MessageList
        messages={[]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
        welcomeContext="knowledge"
      />,
    )

    expect(screen.getByText("knowledge.chatPanel.welcome")).toBeTruthy()
    expect(screen.queryByText("chat.howCanIHelp")).toBeNull()
  })

  test("renders ask-user, plan-card and plan-running blocks in the footer", () => {
    const askUserGroup: AskUserQuestionGroup = {
      requestId: "ask-1",
      questions: [],
    } as unknown as AskUserQuestionGroup
    const planCard: PlanCardData = { title: "test plan" }

    render(
      <MessageList
        messages={[baseMessage({ role: "user", content: "ping", dbId: 1 })]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
        pendingQuestionGroup={askUserGroup}
        planCardData={planCard}
        planState="executing"
        planSubagentRunning
      />,
    )

    expect(screen.getByTestId("ask-user-block")).toBeTruthy()
    expect(screen.getByTestId("plan-card-block")).toBeTruthy()
    expect(screen.getByText("planMode.planningInProgress")).toBeTruthy()
  })

  test("keeps the reading position when a streamed update grows below a focused answer widget", () => {
    const props = {
      loading: true,
      agents: [],
      hasMore: false,
      loadingMore: false,
      onLoadMore: vi.fn(),
      onAtBottomChange: vi.fn(),
      sessionId: "s1",
      renderMessageActions: () => (
        <section data-inline-answer-widget="">
          <button type="button">Answer control</button>
        </section>
      ),
    }
    const answer = baseMessage({ content: "First part", dbId: 1 })
    const { rerender } = render(<MessageList {...props} messages={[answer]} />)
    const el = getScroller()
    const metrics = { scrollHeight: 1000, clientHeight: 400, scrollTop: 600 }
    patchScrollMetrics(el, metrics)
    const control = screen.getByRole("button", { name: "Answer control" })
    control.focus()

    metrics.scrollHeight = 1600
    rerender(<MessageList {...props} messages={[{ ...answer, content: "First part and more" }]} />)

    expect(control).toHaveFocus()
    expect(el.scrollTop).toBe(600)
    expect(props.onAtBottomChange).toHaveBeenLastCalledWith(false)
  })

  test("scrolls pending ask-user footer into view when it appears", () => {
    const askUserGroup: AskUserQuestionGroup = {
      requestId: "ask-1",
      questions: [],
    } as unknown as AskUserQuestionGroup
    const messages = [baseMessage({ role: "user", content: "ping", dbId: 1 })]
    const { rerender } = render(
      <MessageList
        messages={messages}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    const el = getScroller()
    const metrics = { scrollHeight: 2000, clientHeight: 600, scrollTop: 800 }
    patchScrollMetrics(el, metrics)
    act(() => {
      fireEvent.scroll(el)
    })

    metrics.scrollHeight = 2400
    rerender(
      <MessageList
        messages={messages}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
        pendingQuestionGroup={askUserGroup}
      />,
    )

    expect(screen.getByTestId("ask-user-block")).toBeTruthy()
    expect(el.scrollTop).toBe(2400)
  })

  test("does not render plan-card while plan state is off or planning", () => {
    const planCard: PlanCardData = { title: "test plan" }
    const { rerender } = render(
      <MessageList
        messages={[baseMessage({ role: "user", content: "ping", dbId: 1 })]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
        planCardData={planCard}
        planState="off"
      />,
    )
    expect(screen.queryByTestId("plan-card-block")).toBeNull()

    rerender(
      <MessageList
        messages={[baseMessage({ role: "user", content: "ping", dbId: 1 })]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
        planCardData={planCard}
        planState="planning"
      />,
    )
    expect(screen.queryByTestId("plan-card-block")).toBeNull()
  })

  test("scrolls to a search target by dbId and reports it as handled", () => {
    const onScrollTargetHandled = vi.fn()
    const scrollIntoViewSpy = vi
      .spyOn(Element.prototype, "scrollIntoView")
      .mockImplementation(() => {})

    render(
      <MessageList
        messages={[
          baseMessage({ role: "assistant", content: "earlier", dbId: 41 }),
          baseMessage({ role: "assistant", content: "search hit", dbId: 42 }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
        pendingScrollIntent={{ messageId: 42, highlightTerms: null }}
        onScrollTargetHandled={onScrollTargetHandled}
      />,
    )

    expect(scrollIntoViewSpy).toHaveBeenCalled()
    expect(scrollIntoViewSpy.mock.calls[0]?.[0]).toMatchObject({ block: "center" })
    expect(onScrollTargetHandled).toHaveBeenCalledTimes(1)
  })

  test("auto-expands a user message before scrolling to a search hit", async () => {
    const scrollIntoViewSpy = vi
      .spyOn(Element.prototype, "scrollIntoView")
      .mockImplementation(() => {})

    render(
      <MessageList
        messages={[
          baseMessage({ role: "assistant", content: "earlier", dbId: 41 }),
          baseMessage({
            role: "user",
            content: `first line\n${"middle\n".repeat(20)}hidden needle`,
            dbId: 42,
          }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
        pendingScrollIntent={{ messageId: 42, highlightTerms: ["needle"] }}
      />,
    )

    await waitFor(() => {
      const target = screen.getByText(/hidden needle/).closest("[data-message-db-id='42']")
      expect(target?.getAttribute("data-force-expand-user-content")).toBe("true")
      expect(scrollIntoViewSpy).toHaveBeenCalled()
    })
  })

  test("shows a loading comet on the jump-to-bottom button while streaming", () => {
    const scrollToSpy = vi.spyOn(Element.prototype, "scrollTo").mockImplementation(() => {})

    const { rerender } = render(
      <MessageList
        messages={[baseMessage({ role: "assistant", content: "streaming", dbId: 1 })]}
        loading
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    const el = getScroller()
    patchScrollMetrics(el, { scrollHeight: 2000, clientHeight: 600, scrollTop: 800 })
    act(() => {
      fireEvent.scroll(el)
    })

    const button = screen.getByRole("button", { name: "chat.scrollToBottom" })
    expect(button.querySelector(".animate-spin")).toBeTruthy()

    fireEvent.click(button)

    expect(scrollToSpy).toHaveBeenCalled()
    expect(scrollToSpy.mock.calls[0]?.[0]).toMatchObject({ behavior: "smooth" })

    rerender(
      <MessageList
        messages={[baseMessage({ role: "assistant", content: "complete", dbId: 1 })]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    const completedButton = screen.getByRole("button", { name: "chat.scrollToBottom" })
    expect(completedButton.querySelector(".animate-spin")).toBeNull()
  })

  test("forces bottom-follow when a new user message arrives after reading history", () => {
    const { rerender } = render(
      <MessageList
        messages={[baseMessage({ role: "assistant", content: "old", dbId: 1 })]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    const el = getScroller()
    patchScrollMetrics(el, { scrollHeight: 2000, clientHeight: 600, scrollTop: 800 })
    act(() => {
      fireEvent.scroll(el)
    })

    rerender(
      <MessageList
        messages={[
          baseMessage({ role: "assistant", content: "old", dbId: 1 }),
          baseMessage({ role: "user", content: "new question", dbId: 2 }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    expect(el.scrollTop).toBe(2000)
  })

  test("frames the latest human turn so short replies grow into reserved viewport space", () => {
    const observed = new Set<Element>()
    class ResizeObserverMock {
      observe(target: Element) {
        observed.add(target)
      }
      unobserve() {}
      disconnect() {}
    }
    vi.stubGlobal("ResizeObserver", ResizeObserverMock)

    const initialMessages = [
      baseMessage({ role: "user", content: "earlier question", dbId: 1 }),
      baseMessage({ role: "assistant", content: "earlier answer", dbId: 2 }),
      baseMessage({ role: "user", content: "latest question", dbId: 3 }),
      baseMessage({ role: "assistant", content: "short reply", dbId: 4 }),
    ]
    const { rerender } = render(
      <MessageList
        messages={initialMessages}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
        anchorLatestTurn
      />,
    )

    const frame = screen.getByTestId("latest-turn-frame")
    expect(frame.classList.contains("min-h-[calc(100%-4rem)]")).toBe(true)
    expect(frame.contains(screen.getByText("latest question"))).toBe(true)
    expect(frame.contains(screen.getByText("short reply"))).toBe(true)
    expect(frame.contains(screen.getByText("earlier answer"))).toBe(false)
    expect(frame.parentElement?.classList.contains("h-full")).toBe(true)

    const earlierAnswer = screen.getByText("earlier answer")
    const earlierTurn = earlierAnswer.closest("[data-transcript-segment]")
    expect(earlierTurn).toBeTruthy()
    expect(observed.has(earlierTurn as Element)).toBe(true)

    rerender(
      <MessageList
        messages={[
          ...initialMessages,
          baseMessage({ role: "user", content: "next question", dbId: 5 }),
          baseMessage({ role: "assistant", content: "next reply", dbId: 6 }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
        anchorLatestTurn
      />,
    )

    expect(screen.getByText("earlier answer")).toBe(earlierAnswer)
    expect(earlierAnswer.closest("[data-transcript-segment]")).toBe(earlierTurn)
    expect(screen.getByTestId("latest-turn-frame").textContent).toContain("next question")
  })

  test("does not frame an around-window search result as the latest turn", () => {
    render(
      <MessageList
        messages={[
          baseMessage({ role: "user", content: "search-window question", dbId: 1 }),
          baseMessage({ role: "assistant", content: "search-window answer", dbId: 2 }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        hasMoreAfter
        sessionId="s1"
        anchorLatestTurn
      />,
    )

    expect(screen.queryByTestId("latest-turn-frame")).toBeNull()
  })

  test("does not force-scroll to the last user message when switching sessions", () => {
    const scrollIntoViewSpy = vi
      .spyOn(Element.prototype, "scrollIntoView")
      .mockImplementation(() => {})

    const { rerender } = render(
      <MessageList
        messages={[
          baseMessage({ role: "user", content: "session one question", dbId: 1 }),
          baseMessage({ role: "assistant", content: "session one answer", dbId: 2 }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    scrollIntoViewSpy.mockClear()

    rerender(
      <MessageList
        messages={[
          baseMessage({ role: "user", content: "session two question", dbId: 11 }),
          baseMessage({ role: "assistant", content: "session two answer", dbId: 12 }),
        ]}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s2"
      />,
    )

    expect(scrollIntoViewSpy).not.toHaveBeenCalled()
  })

  test("resets the rendered window when the loaded message set shrinks", () => {
    const longMessages = makeMessages(231, "long")
    const shortMessages = makeMessages(10, "short")
    const { rerender } = render(
      <MessageList
        messages={longMessages}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    const el = getScroller()
    patchScrollMetrics(el, { scrollHeight: 2000, clientHeight: 600, scrollTop: 1400 })
    act(() => {
      fireEvent.scroll(el)
    })

    rerender(
      <MessageList
        messages={shortMessages}
        loading={false}
        agents={[]}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
        sessionId="s1"
      />,
    )

    expect(screen.getByText("short-0")).toBeTruthy()
    expect(screen.getByText("short-9")).toBeTruthy()
  })
})

test("hoists the latest saved diff through completed-turn file deduplication", () => {
  const change: FileChangeMetadata = {
    kind: "file_change",
    path: "/repo/repeated.ts",
    action: "edit",
    before: "old",
    after: "latest",
    linesAdded: 1,
    linesRemoved: 1,
    language: "typescript",
    truncated: false,
  }
  const step = (dbId: number, after: string) =>
    baseMessage({
      dbId,
      content: "step " + dbId,
      contentBlocks: [
        {
          type: "tool_call",
          tool: {
            callId: String(dbId),
            name: "edit",
            arguments: "{}",
            metadata: { ...change, after },
          },
        },
      ],
    })
  render(
    <MessageList
      messages={[
        baseMessage({ role: "user", dbId: 1, content: "question" }),
        step(2, "earlier"),
        step(3, "latest"),
        baseMessage({ dbId: 4, content: "final answer" }),
      ]}
      loading={false}
      agents={[]}
      hasMore={false}
      loadingMore={false}
      onLoadMore={vi.fn()}
      sessionId="s1"
    />,
  )
  const final = screen.getByText("final answer")
  expect(JSON.parse(final.getAttribute("data-footer-files")!)).toEqual([
    { kind: "path", path: change.path, language: change.language, diff: change },
  ])
})

// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { afterEach, expect, test, vi } from "vitest"
import AskUserQuestionBlock from "@/components/chat/ask-user/AskUserQuestionBlock"
import { useAssistantQuestionPortal } from "./useAssistantQuestionPortal"
import { PersonalAssistantPanel } from "./PersonalAssistantPanel"
import {
  assistantAttentionCounts,
  type AssistantItem,
  type PersonalAssistantState,
} from "./usePersonalAssistant"

const answer = vi.hoisted(() => vi.fn())
vi.mock("@/lib/transport-provider", () => ({ getTransport: () => ({ call: answer }) }))
vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }))
afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

function fixture() {
  const dueAt = 1_900_000_800
  const criteria = "Deliver the verified review summary."
  const waitingFor = "Waiting for the review to be approved."
  const checkInstruction = "Read the review status."
  const item: AssistantItem = {
    id: "item",
    requestId: "request",
    targetSessionId: "work",
    instruction: "Follow the release review.",
    state: "waiting",
    reason: "external_dependency",
    revision: 1,
    turnsUsed: 1,
    toolsUsed: 1,
    activeSeconds: 5,
    turnLimit: 8,
    toolLimit: 64,
    activeSecondsLimit: 1800,
    updatedAt: "2026-12-02T12:00:00Z",
    expiresAt: dueAt + 86_400,
    completionCriteria: criteria,
    waitingFor,
    nextCheck: { dueAt, instruction: checkInstruction, checkVersion: "first" },
  }
  const state: PersonalAssistantState = {
    authorized: true,
    loading: false,
    error: null,
    profile: null,
    items: [item],
    requests: [],
    updates: [],
    watches: [],
    refresh: vi.fn(),
    open: vi.fn(),
    cancel: vi.fn(),
    watchGoal: vi.fn(),
    saveProfile: vi.fn(),
    itemAction: vi.fn(),
    saveItemReportStyle: vi.fn(),
    rescheduleCheck: vi.fn(),
    getResultLocation: vi.fn(),
  }
  const panel = (state: PersonalAssistantState) => (
    <PersonalAssistantPanel state={state} onOpenRequest={vi.fn()} onOpenGoal={vi.fn()} />
  )
  return { item, state, panel, dueAt, criteria, waitingFor, checkInstruction }
}

test("a waiting assignment shows the agreed criteria and the recorded next check", () => {
  const { item, state, panel, dueAt, criteria, waitingFor, checkInstruction } = fixture()
  const { container, rerender } = render(panel(state))
  expect(screen.getByText("personalAssistant.completionCriteria")).toBeVisible()
  expect(screen.getByText(criteria)).toBeVisible()
  expect(screen.getByText(waitingFor)).toBeVisible()
  expect(screen.getByText(checkInstruction)).toBeVisible()
  expect(container.querySelector("time")).toHaveAttribute(
    "datetime",
    new Date(dueAt * 1000).toISOString(),
  )
  rerender(
    panel({
      ...state,
      items: [
        { ...item, state: "done", reason: null, waitingFor: undefined, nextCheck: undefined },
      ],
    }),
  )
  expect(screen.getByText(criteria)).toBeVisible()
  expect(screen.queryByText("personalAssistant.nextCheck")).toBeNull()
})

function setClock() {
  vi.useFakeTimers({ toFake: ["Date"] })
  vi.setSystemTime(new Date(1_900_000_000_000))
}

test("actionable items come first, then checks by due time, without duplicating a delegation", () => {
  setClock()
  const { item, state, panel, dueAt } = fixture()
  const items: AssistantItem[] = [
    {
      ...item,
      id: "stopped",
      instruction: "Cancelled",
      state: "stopped",
      reason: "owner_stopped",
      nextCheck: undefined,
      waitingFor: undefined,
    },
    {
      ...item,
      id: "active",
      instruction: "Drafting",
      state: "open",
      reason: null,
      nextCheck: undefined,
      waitingFor: undefined,
    },
    item,
    {
      ...item,
      id: "sooner",
      instruction: "Check release",
      nextCheck: { dueAt: dueAt - 60, instruction: "Read the result", checkVersion: "b" },
    },
    {
      ...item,
      id: "input",
      instruction: "Needs reply",
      reason: "needs_input",
      nextCheck: undefined,
      waitingFor: undefined,
    },
    { ...item, id: "passive", instruction: "Wait for news", nextCheck: undefined },
  ]
  render(panel({ ...state, items }))
  expect(screen.getAllByRole("heading").map((node) => node.textContent)).toEqual([
    "personalAssistant.groups.attention1",
    "personalAssistant.groups.scheduled2",
    "personalAssistant.groups.active2",
    "personalAssistant.groups.finished1",
  ])
  expect(
    screen.getAllByRole("article").map((node) => node.querySelector("p")?.textContent),
  ).toEqual([
    "Needs reply",
    "Check release",
    item.instruction,
    "Drafting",
    "Wait for news",
    "Cancelled",
  ])
  expect(screen.getByText("personalAssistant.check.unscheduled")).toBeVisible()
  expect(
    within(screen.getAllByRole("article")[0]).queryByRole("button", {
      name: "personalAssistant.continueItem",
    }),
  ).toBeNull()
  expect(screen.getAllByRole("button", { name: "personalAssistant.check.now" })).toHaveLength(2)
  expect(state.itemAction).not.toHaveBeenCalled()
})

test("checking now edits only this item and blocks double submission while pending", async () => {
  setClock()
  const { state, panel } = fixture()
  let finish!: () => void
  const rescheduleCheck = vi.fn(
    () =>
      new Promise<void>((resolve) => {
        finish = resolve
      }),
  )
  render(panel({ ...state, rescheduleCheck }))
  const button = screen.getByRole("button", { name: "personalAssistant.check.now" })
  fireEvent.click(button)
  expect(button).toBeDisabled()
  fireEvent.click(button)
  expect(rescheduleCheck).toHaveBeenCalledExactlyOnceWith("item", {
    itemRevision: 1,
    checkVersion: "first",
    when: { kind: "now" },
  })
  expect(state.itemAction).not.toHaveBeenCalled()
  finish()
  await waitFor(() => expect(button).toBeEnabled())
})

function localMinute(seconds: number) {
  const date = new Date(seconds * 1000)
  return new Date(date.getTime() - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 16)
}

test("rescheduling validates local time and discards an open editor after a remote change", async () => {
  setClock()
  const { item, state, panel, dueAt } = fixture()
  const { rerender } = render(panel(state))
  const edit = () =>
    fireEvent.click(screen.getByRole("button", { name: "personalAssistant.check.change" }))
  edit()
  const pick = (value: string) =>
    fireEvent.change(screen.getByLabelText("personalAssistant.check.localTime"), {
      target: { value },
    })
  const apply = screen.getByRole("button", { name: "common.apply" })
  expect(apply).toBeDisabled()
  for (const seconds of [dueAt - 1200, item.expiresAt + 60]) {
    pick(localMinute(seconds))
    expect(apply).toBeDisabled()
    expect(screen.getByRole("alert")).toBeVisible()
  }
  const updatedTime = Math.floor(dueAt / 60) * 60 + 3600
  pick(localMinute(updatedTime))
  fireEvent.click(apply)
  expect(state.rescheduleCheck).toHaveBeenCalledExactlyOnceWith("item", {
    itemRevision: 1,
    checkVersion: "first",
    when: { kind: "at", dueAt: updatedTime },
  })
  await waitFor(() => expect(apply).toBeEnabled())
  rerender(
    panel({
      ...state,
      items: [
        {
          ...item,
          nextCheck: { instruction: "Review", dueAt: updatedTime, checkVersion: "second" },
        },
      ],
    }),
  )
  expect(screen.queryByLabelText("personalAssistant.check.localTime")).toBeNull()
  edit()
  expect(screen.getByLabelText("personalAssistant.check.localTime")).toHaveValue(
    localMinute(updatedTime),
  )
  fireEvent.click(screen.getByRole("button", { name: "common.cancel" }))
  expect(state.rescheduleCheck).toHaveBeenCalledTimes(1)
})

test("an already due check cannot be started twice, and older servers stay read-only", () => {
  setClock()
  const { item, state, panel, dueAt } = fixture()
  const { rerender } = render(
    panel({
      ...state,
      items: [
        { ...item, nextCheck: { dueAt: dueAt - 1200, instruction: "Read", checkVersion: "due" } },
      ],
    }),
  )
  expect(screen.getByText("personalAssistant.check.due")).toBeVisible()
  expect(screen.queryByText("personalAssistant.check.now")).toBeNull()
  rerender(panel({ ...state, items: [{ ...item, nextCheck: { dueAt, instruction: "Legacy" } }] }))
  expect(screen.getByText("Legacy")).toBeVisible()
  expect(screen.queryByText("personalAssistant.check.change")).toBeNull()
  expect(screen.queryByText("personalAssistant.check.now")).toBeNull()
})

function needsAnswer(item: AssistantItem): AssistantItem {
  return {
    ...item,
    reason: "needs_input",
    waitingFor: undefined,
    nextCheck: undefined,
    pendingQuestion: {
      requestId: "question-b",
      sessionId: "home",
      source: "personal_assistant",
      ownerResponse: {
        action: "assistant_item_answer",
        assistantItem: { itemId: item.id, itemRevision: item.revision, executionId: "exec-b" },
      },
      questions: [
        {
          questionId: "decision",
          text: "When to meet?",
          options: [
            { label: "Monday", value: "monday" },
            { label: "Friday", value: "friday" },
          ],
          allowCustom: true,
          multiSelect: false,
        },
      ],
    },
  }
}

test("the Items shortcut counts a pending decision once, even after its request finishes", () => {
  const { item, state } = fixture()
  const pending = needsAnswer(item)
  const request = {
    id: item.requestId,
    itemKey: "send",
    sourceTurnId: "turn",
    sourceMessageId: 3,
    targetSessionId: item.targetSessionId,
    instruction: item.instruction,
    status: "completed" as const,
    createdAt: item.updatedAt,
    updatedAt: item.updatedAt,
  }
  const update = {
    id: "question",
    itemId: item.id,
    kind: "waiting",
    summary: "When to meet?",
    resultMessageId: null,
    createdAt: item.updatedAt,
    viewedAt: null,
  }
  const data = { ...state, requests: [request], items: [pending], updates: [update] }
  expect(assistantAttentionCounts(data)).toEqual({ actionable: 1, total: 1 })
  expect(
    assistantAttentionCounts({
      ...data,
      requests: [{ ...request, status: "running", pendingInteractionCount: 1 }],
      updates: [update, { ...update, id: "result", itemId: "another" }],
    }),
  ).toEqual({ actionable: 1, total: 2 })
  expect(assistantAttentionCounts({ ...data, items: [item], updates: [] })).toEqual({
    actionable: 0,
    total: 0,
  })
})

test("chat and the matching item move a single form without losing an unsent answer", async () => {
  const { item, state } = fixture()
  const pending = needsAnswer(item)
  const question = pending.pendingQuestion!
  function ChatAndPanel({ sessionId }: { sessionId: string }) {
    const group = { ...question, sessionId }
    const { target, outlet } = useAssistantQuestionPortal(group)
    return (
      <>
        <AskUserQuestionBlock group={group} portalTarget={target} />
        <PersonalAssistantPanel
          state={{ ...state, items: [pending] }}
          questionOutlet={outlet}
          onOpenRequest={vi.fn()}
          onOpenGoal={vi.fn()}
        />
      </>
    )
  }
  const { rerender } = render(<ChatAndPanel sessionId={question.sessionId} />)
  const itemCard = within(screen.getByRole("article"))
  fireEvent.click(screen.getByText("Friday"))
  const toggle = screen.getByText("personalAssistant.answerHere")
  fireEvent.click(toggle)
  await waitFor(() =>
    expect(itemCard.getByRole("button", { name: "Friday" })).toHaveAttribute(
      "aria-pressed",
      "true",
    ),
  )
  expect(screen.getAllByText("planMode.question.submit")).toHaveLength(1)
  fireEvent.click(toggle)
  await waitFor(() => expect(itemCard.queryByText("Friday")).toBeNull())
  expect(screen.getByRole("button", { name: "Friday" })).toHaveAttribute("aria-pressed", "true")
  fireEvent.click(toggle)
  await waitFor(() => expect(itemCard.getByText("Friday")).toBeVisible())
  rerender(<ChatAndPanel sessionId="another-session" />)
  expect(itemCard.getByRole("button", { name: "Friday" })).toHaveAttribute("aria-pressed", "false")
  expect(screen.getAllByText("planMode.question.submit")).toHaveLength(2)
})

test("an owner answers the exact pending question from its item, then the controls disappear", async () => {
  const { item, state, panel } = fixture()
  const pending = needsAnswer(item)
  const { rerender } = render(panel({ ...state, items: [pending] }))
  fireEvent.click(screen.getByText("personalAssistant.answerHere"))
  fireEvent.click(screen.getByText("Friday"))
  fireEvent.click(screen.getByText("planMode.question.submit"))
  await waitFor(() => expect(state.refresh).toHaveBeenCalledTimes(1))
  expect(answer).toHaveBeenCalledExactlyOnceWith("respond_ask_user_question", {
    requestId: "question-b",
    answers: [{ questionId: "decision", selected: ["friday"], customInput: undefined }],
  })
  expect(state.itemAction).not.toHaveBeenCalled()
  rerender(
    panel({
      ...state,
      items: [{ ...pending, state: "open", reason: null, pendingQuestion: undefined }],
    }),
  )
  expect(screen.queryByText("personalAssistant.answerHere")).toBeNull()
})

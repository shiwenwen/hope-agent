// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react"
import { afterEach, expect, test, vi } from "vitest"
import { PersonalAssistantPanel } from "./PersonalAssistantPanel"
import type { AssistantItem, PersonalAssistantState } from "./usePersonalAssistant"

vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }))
afterEach(cleanup)

test("a waiting assignment shows the agreed criteria and the recorded next check", () => {
  const dueAt = 1_796_220_000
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
    nextCheck: { dueAt, instruction: checkInstruction },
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
    getResultLocation: vi.fn(),
  }
  const panel = (state: PersonalAssistantState) => (
    <PersonalAssistantPanel state={state} onOpenRequest={vi.fn()} onOpenGoal={vi.fn()} />
  )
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

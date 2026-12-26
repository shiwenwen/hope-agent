// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, within } from "@testing-library/react"
import { afterEach, expect, test, vi } from "vitest"
import { AnswerText } from "./AnswerText"

vi.mock("react-i18next", () => ({
  initReactI18next: { type: "3rdParty", init: () => {} },
  useTranslation: () => ({ t: (key: string) => key, i18n: { language: "en" } }),
}))
vi.mock("@/components/common/MarkdownRenderer", () => ({
  default: ({ content }: { content: string }) => <div>{content}</div>,
}))

afterEach(() => {
  cleanup()
  window.sessionStorage.clear()
})

const widgetFence = (widget: unknown) =>
  ["```hope-ui", JSON.stringify(widget), "```", ""].join("\n")
const checklist = widgetFence({
  v: 1,
  title: "Launch plan",
  type: "checklist",
  summary: "Review and confirm the plan.",
  items: ["Review the plan", "Confirm the date"],
})

test("controls are usable before stream end and keep focus and selection through new tokens", () => {
  const response = "Prepare these steps.\n\n" + checklist
  const { rerender } = render(<AnswerText content={response} mode="markdown" isStreaming />)
  const item = screen.getByRole("checkbox", { name: "Review the plan" })
  item.focus()
  fireEvent.click(item)
  rerender(<AnswerText content={response + "Then notify the team."} mode="markdown" isStreaming />)
  expect(item).toHaveFocus()
  expect(item).toHaveAttribute("aria-checked", "true")
  rerender(
    <AnswerText content={response + "Then notify the team."} mode="markdown" isStreaming={false} />,
  )
  expect(screen.getByRole("checkbox", { name: "Review the plan" })).toBe(item)
})

test("a regular persisted checklist restores in the same view; session-less views keep local state", () => {
  const { rerender, unmount } = render(
    <AnswerText content={checklist} mode="markdown" isStreaming />,
  )
  fireEvent.click(screen.getByRole("checkbox", { name: "Review the plan" }))
  expect(window.sessionStorage.length).toBe(0)
  rerender(
    <AnswerText
      content={checklist}
      mode="markdown"
      storagePrefix="test-normal-session"
      isStreaming={false}
    />,
  )
  expect(window.sessionStorage.length).toBe(1)
  unmount()
  const restored = render(
    <AnswerText
      content={checklist}
      mode="markdown"
      storagePrefix="test-normal-session"
      isStreaming={false}
    />,
  )
  expect(screen.getByRole("checkbox", { name: "Review the plan" })).toHaveAttribute(
    "aria-checked",
    "true",
  )
  restored.unmount()
  render(<AnswerText content={checklist} mode="markdown" isStreaming={false} />)
  expect(screen.getByRole("checkbox", { name: "Review the plan" })).toHaveAttribute(
    "aria-checked",
    "false",
  )
})

test("comparison sorts numerically and filters locally; text mode shows the readable answer", () => {
  const comparison = widgetFence({
    v: 1,
    title: "Options",
    type: "comparison",
    summary: "The second option costs less.",
    columns: ["Option", "Cost"],
    rows: [
      ["Alpha", 25],
      ["Bravo", 8],
    ],
  })
  const { rerender } = render(
    <AnswerText content={comparison} mode="markdown" isStreaming={false} />,
  )
  fireEvent.click(screen.getByRole("button", { name: "Cost" }))
  const data = within(screen.getByRole("table"))
  expect(data.getAllByRole("row")[1]).toHaveTextContent("Bravo")
  fireEvent.change(screen.getByRole("searchbox"), { target: { value: "alpha" } })
  expect(data.getAllByRole("row")).toHaveLength(2)
  expect(data.queryByText("Bravo")).not.toBeInTheDocument()
  rerender(<AnswerText content={comparison} mode="text" isStreaming={false} />)
  expect(screen.queryByRole("table")).not.toBeInTheDocument()
  expect(screen.getByText("The second option costs less.")).toBeVisible()
})

test("unsupported actions and raw markup are never interpreted as controls", () => {
  const text = "<img src=x> appears as text"
  const response = widgetFence({
    v: 1,
    title: "Unsupported",
    type: "actions",
    summary: text,
    actions: [{ command: "anything" }],
  })
  const { container } = render(
    <AnswerText content={response} mode="markdown" isStreaming={false} />,
  )
  expect(screen.getByText(text)).toBeVisible()
  expect(container.querySelector("img, iframe, button")).toBeNull()
})

// @vitest-environment jsdom

import { afterEach, describe, expect, test, vi } from "vitest"
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react"

import type { ActiveModel, AvailableModel, PendingSendPreview, SessionMode } from "@/types/chat"
import type { TaskProgressSnapshot } from "@/components/chat/tasks/taskProgress"
import { TooltipProvider } from "@/components/ui/tooltip"
import type { GoalSnapshot } from "@/components/chat/workspace/useGoal"
import ChatInput from "./ChatInput"
import IncognitoToggle from "./IncognitoToggle"
import PermissionModeSwitcher from "./PermissionModeSwitcher"
import SandboxModeSwitcher from "./SandboxModeSwitcher"
import { getPastedTextFileMeta } from "./pastedTextAttachment"
import { createDraftAttachment, type DraftAttachment } from "@/components/chat/files/types"
import { emitEnterToSendPreference } from "../enterToSendPreference"
import { installFocusVisibilityTracker } from "@/lib/focus-visibility"

vi.mock("react-i18next", () => ({
  initReactI18next: { type: "3rdParty", init: () => {} },
  useTranslation: () => ({
    t: (key: string, options?: { defaultValue?: string }) => options?.defaultValue ?? key,
  }),
}))

vi.mock("@/components/common/ProviderIcon", () => ({
  default: () => <span data-testid="provider-icon" />,
}))

// MentionComposerInput is a heavy CodeMirror 6 editor (Phase 1 composer refactor)
// that doesn't drive its updateListener reliably under jsdom. Stub it with a
// plain contenteditable so these ChatInput-wiring tests can fire onChange without
// simulating CM internals; the editor's own behavior is covered elsewhere.
vi.mock("./MentionComposerInput", async () => {
  const React = await import("react")
  return {
    default: React.forwardRef(function MockComposer(
      props: {
        value?: string
        placeholder?: string
        onChange?: (v: string) => void
        onKeyDown?: (e: React.KeyboardEvent<HTMLElement>) => void
        onPaste?: (e: {
          clipboardData: DataTransfer | null
          preventDefault: () => void
          defaultPrevented?: boolean
        }) => void
        onSelectionChange?: () => void
        readOnly?: boolean
      },
      ref: React.Ref<{
        focus: () => void
        getValue: () => string
        insertNewline: () => void
        getSelectionRange: () => { start: number; end: number }
        setSelectionRange: (start: number, end: number) => void
      }>,
    ) {
      const value = props.value ?? ""
      const onChange = props.onChange
      // Emulate the real ComposerInputHandle so the `@`-mention hook (which reads
      // the caret via getSelectionRange) can drive the popper under jsdom. Caret
      // sits at end-of-value, which is where these wiring tests expect it.
      React.useImperativeHandle(
        ref,
        () => ({
          focus: () => {},
          getValue: () => value,
          insertNewline: () => onChange?.(`${value}\n`),
          getSelectionRange: () => ({ start: value.length, end: value.length }),
          setSelectionRange: () => {},
        }),
        [onChange, value],
      )
      return React.createElement("div", {
        role: "textbox",
        "aria-multiline": "true",
        "aria-placeholder": props.placeholder,
        contentEditable: !props.readOnly,
        suppressContentEditableWarning: true,
        onInput: (e: React.FormEvent<HTMLDivElement>) =>
          props.onChange?.(e.currentTarget.textContent ?? ""),
        onKeyDown: props.onKeyDown,
        onSelect: props.onSelectionChange,
        onPaste: (e: React.ClipboardEvent<HTMLElement>) => props.onPaste?.(e),
      })
    }),
  }
})

type MockTransportCall = (command: string, args?: unknown) => Promise<unknown>
type MockDirEntry = { name: string; path: string; isDir: boolean }
type MockDirectoryResult = { path: string; entries: MockDirEntry[]; truncated: boolean }
type MockFileMatch = {
  name: string
  path: string
  relPath: string
  isDir: boolean
  score: number
}
type MockSearchResult = { root: string; matches: MockFileMatch[]; truncated: boolean }

const transportMock = vi.hoisted(() => {
  const defaultCall: MockTransportCall = (command) => {
    if (command === "get_awareness_config") return Promise.resolve({ enabled: false })
    return Promise.resolve([])
  }
  return {
    defaultCall,
    call: vi.fn<MockTransportCall>(defaultCall),
    searchFiles: vi.fn<() => Promise<MockSearchResult>>(() =>
      Promise.resolve({ root: "", matches: [], truncated: false }),
    ),
    supportsLocalFileOps: () => false,
    fileRuntime: () => ({ workspaceHost: "remote", openMode: "browser", canReveal: false }),
    listen: vi.fn(() => () => {}),
    listServerDirectory: vi.fn<() => Promise<MockDirectoryResult>>(() =>
      Promise.resolve({ path: "/tmp", entries: [], truncated: false }),
    ),
  }
})

vi.mock("@/lib/transport-provider", () => ({
  getTransport: () => transportMock,
  useTransport: () => transportMock,
  useTransportRevision: () => 0,
}))

if (!Element.prototype.scrollIntoView) {
  Element.prototype.scrollIntoView = vi.fn()
}

afterEach(() => {
  cleanup()
  vi.clearAllMocks()
  transportMock.call.mockImplementation(transportMock.defaultCall)
  transportMock.searchFiles.mockResolvedValue({ root: "", matches: [], truncated: false })
  transportMock.listServerDirectory.mockResolvedValue({
    path: "/tmp",
    entries: [],
    truncated: false,
  })
})

const model: AvailableModel = {
  providerId: "openai",
  providerName: "OpenAI",
  apiType: "openai-chat",
  modelId: "gpt-test",
  modelName: "GPT Test",
  inputTypes: ["text"],
  contextWindow: 128_000,
  maxTokens: 4_096,
  reasoning: true,
}

const activeModel: ActiveModel = {
  providerId: model.providerId,
  modelId: model.modelId,
}

function pendingSend(overrides: Partial<PendingSendPreview> = {}): PendingSendPreview {
  return {
    id: "pending-1",
    text: "Queued message",
    mode: "queue",
    status: "queued",
    canForceInsert: true,
    attachmentCount: 0,
    quoteCount: 0,
    ...overrides,
  }
}

const inProgressTaskSnapshot: TaskProgressSnapshot = {
  tasks: [
    {
      id: 1,
      sessionId: "s1",
      content: "Run tests",
      activeForm: "Running tests",
      status: "in_progress",
      createdAt: "2026-04-29T00:00:00.000Z",
      updatedAt: "2026-04-29T00:00:00.000Z",
    },
  ],
  total: 1,
  completed: 0,
  remaining: 1,
  inProgress: true,
}

const activeGoalSnapshot: GoalSnapshot = {
  goal: {
    id: "goal-1",
    sessionId: "s1",
    objective: "Complete Goal v2 review",
    completionCriteria: "[required] code is reviewed\n[required] GUI path works",
    revision: 4,
    state: "active",
    modeSnapshot: null,
    budgetTokenLimit: null,
    budgetTimeLimitSecs: null,
    budgetTurnLimit: null,
    createdAt: "2026-01-01T00:00:00Z",
    updatedAt: "2026-01-01T00:10:00Z",
    completedAt: null,
    finalSummary: null,
    finalEvidence: {},
    blockedReason: null,
    lastEvaluatorResult: {},
  },
  links: [],
  events: [],
  auditStale: false,
  criteriaItems: [
    { id: "criterion-1", text: "code is reviewed", kind: "required" },
    { id: "criterion-2", text: "GUI path works", kind: "required" },
  ],
  criteria: [
    {
      id: "criterion-1",
      text: "code is reviewed",
      kind: "required",
      status: "satisfied",
      evidenceIds: ["workflow:wf-1"],
      reason: "Reviewed.",
    },
    {
      id: "criterion-2",
      text: "GUI path works",
      kind: "required",
      status: "missing",
      evidenceIds: [],
      reason: "Needs GUI evidence.",
    },
  ],
  evidence: [],
  timeline: [],
  budget: undefined,
  workflowRuns: [],
  tasks: [],
}

function renderChatInput(overrides: Partial<Parameters<typeof ChatInput>[0]> = {}) {
  const props: Parameters<typeof ChatInput>[0] = {
    input: "",
    onInputChange: vi.fn(),
    onSend: vi.fn(),
    loading: false,
    availableModels: [model],
    activeModel,
    reasoningEffort: "medium",
    onModelChange: vi.fn(),
    onEffortChange: vi.fn(),
    attachedFiles: [],
    onAttachFiles: vi.fn(),
    onRemoveFile: vi.fn(),
    onUpdateFile: vi.fn(),
    permissionMode: "default",
    onPermissionModeChange: vi.fn(),
    sandboxMode: "off",
    onSandboxModeChange: vi.fn(),
    ...overrides,
  }

  return {
    props,
    view: render(
      <TooltipProvider>
        <ChatInput {...props} />
      </TooltipProvider>,
    ),
  }
}

function openRadixMenu(trigger: HTMLElement) {
  fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false })
  fireEvent.mouseDown(trigger, { button: 0 })
  fireEvent.click(trigger)
}

describe("IncognitoToggle", () => {
  test("emits the next enabled state", () => {
    const onChange = vi.fn()
    render(
      <TooltipProvider>
        <IncognitoToggle sessionId={null} enabled={false} onChange={onChange} />
      </TooltipProvider>,
    )

    fireEvent.click(screen.getByRole("button", { name: "chat.incognito" }))

    expect(onChange).toHaveBeenCalledWith(true)
  })

  test("stays disabled when project or channel context forbids incognito", () => {
    const onChange = vi.fn()
    render(
      <TooltipProvider>
        <IncognitoToggle
          sessionId="s1"
          enabled={false}
          disabledReason="project"
          onChange={onChange}
        />
      </TooltipProvider>,
    )

    const button = screen.getByRole("button", { name: "chat.incognito" }) as HTMLButtonElement
    expect(button.disabled).toBe(true)
    fireEvent.click(button)
    expect(onChange).not.toHaveBeenCalled()
  })
})

describe("Collapsed toolbar mode switchers", () => {
  test("uses the standard tooltip for toolbar permission and sandbox controls", () => {
    render(
      <TooltipProvider>
        <PermissionModeSwitcher permissionMode="default" onPermissionModeChange={vi.fn()} />
        <SandboxModeSwitcher sandboxMode="off" onSandboxModeChange={vi.fn()} />
      </TooltipProvider>,
    )

    const permissionButton = screen.getByRole("button", {
      name: "chat.permissionMode.default.label (Shift+Tab)",
    })
    const sandboxButton = screen.getByRole("button", { name: "off" })

    expect(permissionButton.getAttribute("title")).toBeNull()
    expect(permissionButton.getAttribute("data-ha-tip")).toBe(
      "chat.permissionMode.default.label (Shift+Tab)",
    )
    expect(sandboxButton.getAttribute("title")).toBeNull()
    expect(sandboxButton.getAttribute("data-ha-tip")).toBe("off")
  })

  test("renders sandbox choices inside the inline permission menu", async () => {
    render(
      <TooltipProvider>
        <PermissionModeSwitcher
          variant="menu"
          permissionMode="default"
          onPermissionModeChange={vi.fn()}
          sandboxMode="off"
          onSandboxModeChange={vi.fn()}
        />
      </TooltipProvider>,
    )

    fireEvent.click(
      screen.getByRole("button", { name: "chat.permissionMode.default.label (Shift+Tab)" }),
    )
    const smartOption = screen.getByText("chat.permissionMode.smart.label")
    expect(smartOption.closest(".rounded-floating")).toBeFalsy()
    expect(smartOption.closest(".absolute")).toBeFalsy()

    expect(screen.queryByText("standard")).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "沙箱" }))
    const standardOption = await screen.findByText("standard")
    expect(standardOption.closest(".rounded-floating")).toBeFalsy()
    expect(standardOption.closest(".absolute")).toBeFalsy()
  })
})

describe("ChatInput", () => {
  test("forwards composer changes and disables empty sends", () => {
    const onInputChange = vi.fn()
    const onSend = vi.fn()
    const { props, view } = renderChatInput({ onInputChange, onSend })

    const textbox = screen.getByRole("textbox")
    textbox.textContent = "hello"
    fireEvent.input(textbox)
    expect(onInputChange).toHaveBeenCalledWith("hello")
    expect((screen.getByRole("button", { name: "chat.send" }) as HTMLButtonElement).disabled).toBe(
      true,
    )

    view.rerender(
      <TooltipProvider>
        <ChatInput {...props} input="hello" />
      </TooltipProvider>,
    )
    fireEvent.click(screen.getByRole("button", { name: "chat.send" }))
    expect(onSend).toHaveBeenCalledTimes(1)
  })

  test("sends on the first click before the hover hint delay elapses", () => {
    const onSend = vi.fn()
    renderChatInput({ input: "hello", onSend })

    const sendButton = screen.getByRole("button", { name: "chat.send" })
    fireEvent.pointerOver(sendButton)
    fireEvent.pointerDown(sendButton)
    fireEvent.mouseDown(sendButton)
    fireEvent.focus(sendButton)
    fireEvent.pointerUp(sendButton)
    fireEvent.mouseUp(sendButton)
    fireEvent.click(sendButton)

    expect(onSend).toHaveBeenCalledTimes(1)
    expect(screen.queryByRole("tooltip")).toBeNull()
  })

  test("blocks mouse and keyboard sends while send is disabled", () => {
    const onSend = vi.fn()
    renderChatInput({ input: "hello", onSend, sendDisabled: true })

    const sendButton = screen.getByRole("button", { name: "chat.send" }) as HTMLButtonElement
    expect(sendButton.disabled).toBe(true)
    fireEvent.click(sendButton)
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" })

    expect(onSend).not.toHaveBeenCalled()
  })

  test("supports Enter for newline and Ctrl+Enter for send when configured", () => {
    const onSend = vi.fn()
    const onInputChange = vi.fn()
    renderChatInput({ input: "first line", onInputChange, onSend })

    act(() => emitEnterToSendPreference(false))
    const textbox = screen.getByRole("textbox")

    fireEvent.keyDown(textbox, { key: "Enter" })
    expect(onSend).not.toHaveBeenCalled()
    expect(onInputChange).toHaveBeenCalledWith("first line\n")

    fireEvent.keyDown(textbox, { key: "Enter", ctrlKey: true })
    expect(onSend).toHaveBeenCalledTimes(1)
  })

  test("does not send with Enter before the persisted shortcut preference loads", () => {
    transportMock.call.mockImplementation((command) => {
      if (command === "get_user_config") {
        return new Promise(() => {})
      }
      return transportMock.defaultCall(command)
    })
    const onSend = vi.fn()
    const onInputChange = vi.fn()
    renderChatInput({ input: "first line", onInputChange, onSend })

    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" })
    expect(onSend).not.toHaveBeenCalled()
    expect(onInputChange).toHaveBeenCalledWith("first line\n")
  })

  test("allows sending when only attachments are present", () => {
    const onSend = vi.fn()
    const file = new File(["image"], "photo.png", { type: "image/png" })
    renderChatInput({ attachedFiles: [createDraftAttachment(file, "picker")], onSend })

    const sendButton = screen.getByRole("button", { name: "chat.send" }) as HTMLButtonElement
    expect(sendButton.disabled).toBe(false)

    fireEvent.click(sendButton)
    expect(onSend).toHaveBeenCalledTimes(1)
  })

  test("allows quote-only sends and removes stacked message quotes independently", () => {
    const onSend = vi.fn()
    const onRemoveMessageQuote = vi.fn()
    renderChatInput({
      pendingMessageQuotes: [
        { role: "user", content: "First selected excerpt" },
        { role: "assistant", content: "Second selected excerpt" },
      ],
      onRemoveMessageQuote,
      onSend,
    })

    expect(screen.getByText("chat.messageQuote.yourMessage")).toBeTruthy()
    expect(screen.getByText("chat.messageQuote.assistantMessage")).toBeTruthy()
    const removeButtons = screen.getAllByRole("button", { name: "chat.messageQuote.remove" })
    fireEvent.click(removeButtons[0]!)
    expect(onRemoveMessageQuote).toHaveBeenCalledWith(0)

    const sendButton = screen.getByRole("button", { name: "chat.send" }) as HTMLButtonElement
    expect(sendButton.disabled).toBe(false)
    fireEvent.click(sendButton)
    expect(onSend).toHaveBeenCalledTimes(1)
  })

  test("turns long pasted text into a staged text attachment", async () => {
    const onAttachFiles = vi.fn()
    const onInputChange = vi.fn()
    renderChatInput({ onAttachFiles, onInputChange })

    const longText = "# THIS IS AN AUTO ATTACHMENT\n" + "line\n".repeat(40)
    fireEvent.paste(screen.getByRole("textbox"), {
      clipboardData: {
        items: [],
        getData: (type: string) => (type === "text/plain" ? longText : ""),
      },
    })

    expect(onInputChange).not.toHaveBeenCalled()
    expect(onAttachFiles).toHaveBeenCalledTimes(1)
    const files = onAttachFiles.mock.calls[0]?.[0] as DraftAttachment[]
    expect(files).toHaveLength(1)
    expect(files[0].file.type).toBe("text/plain")
    expect(await files[0].file.text()).toBe(longText)
    expect(getPastedTextFileMeta(files[0].file)?.source).toBe("pasted_text")
  })

  test("uses the configured attachment byte limit for pasted files", () => {
    const onAttachFiles = vi.fn()
    const file = new File([new Uint8Array([1, 2])], "two-bytes.bin")
    renderChatInput({ onAttachFiles, maxAttachmentBytes: 1 })

    fireEvent.paste(screen.getByRole("textbox"), {
      clipboardData: {
        items: [{ kind: "file", getAsFile: () => file }],
        getData: () => "",
      },
    })

    expect(onAttachFiles).not.toHaveBeenCalled()
  })

  test("keeps the input dock from clipping upward toolbar menus", () => {
    renderChatInput()

    const inputDock = screen.getByRole("textbox").closest(".rounded-input-dock")

    expect(inputDock).toBeTruthy()
    expect(inputDock?.className).toContain("overflow-visible")
    expect(inputDock?.className).not.toContain("overflow-hidden")
  })

  test("uses the shared tooltip on the accessible overflow menu trigger", () => {
    renderChatInput({
      overflowLeadingItems: <button type="button">Design next step</button>,
    })

    const trigger = screen.getByRole("button", { name: "chat.moreActions" })
    expect(trigger.getAttribute("data-ha-tip")).toBe("chat.moreActions")
    expect(trigger.getAttribute("aria-haspopup")).toBe("menu")
    expect(trigger.getAttribute("aria-expanded")).toBe("false")
  })

  test("renders queued messages as neutral rows with insert and menu actions", async () => {
    const onForceInsertPending = vi.fn()
    const onDiscardPendingItem = vi.fn()
    renderChatInput({
      loading: true,
      pendingSends: [
        pendingSend({ id: "queued", text: "Queued copy" }),
        pendingSend({
          id: "fallback",
          text: "Fallback copy",
          status: "fallback_after_reply",
        }),
      ],
      onForceInsertPending,
      onDiscardPendingItem,
      onEditPending: vi.fn(() => Promise.resolve(true)),
    })

    const list = screen.getByRole("list", { name: "chat.pendingQueueTitle" })
    expect(list.parentElement?.className).not.toContain("amber")

    for (const text of ["Queued copy", "Fallback copy"]) {
      const row = screen.getByText(text).closest('[role="listitem"]') as HTMLElement
      expect(within(row).getByText("chat.pendingFallbackAfterReply")).toBeTruthy()
      const insert = within(row).getByRole("button", { name: "chat.pendingInsert" })
      expect(insert.getAttribute("title")).toBeNull()
      expect(insert.getAttribute("data-ha-tip")).toBe("chat.pendingForceInsertTip")
    }

    fireEvent.click(
      within(screen.getByText("Queued copy").closest('[role="listitem"]') as HTMLElement).getByRole(
        "button",
        { name: "chat.pendingInsert" },
      ),
    )
    expect(onForceInsertPending).toHaveBeenCalledWith("queued")

    const queuedRow = screen.getByText("Queued copy").closest('[role="listitem"]') as HTMLElement
    const more = within(queuedRow).getByRole("button", { name: "chat.pendingMoreActions" })
    expect(more.getAttribute("title")).toBeNull()
    openRadixMenu(more)

    expect(await screen.findByRole("menuitem", { name: "chat.pendingEdit" })).toBeTruthy()
    fireEvent.click(screen.getByRole("menuitem", { name: "chat.pendingDelete" }))
    expect(onDiscardPendingItem).toHaveBeenCalledWith("queued")
  })

  test("hides insert when the backend marks a queued row ineligible", () => {
    renderChatInput({
      loading: true,
      pendingSends: [
        pendingSend({
          id: "full-turn-sidecar",
          text: "Typed capability queued copy",
          status: "fallback_after_reply",
          canForceInsert: false,
        }),
      ],
      onForceInsertPending: vi.fn(),
      onDiscardPendingItem: vi.fn(),
    })

    const row = screen
      .getByText("Typed capability queued copy")
      .closest('[role="listitem"]') as HTMLElement
    expect(within(row).queryByRole("button", { name: "chat.pendingInsert" })).toBeNull()
  })

  test("only sends the FIFO head while idle and does not expose insert", () => {
    const onSendPending = vi.fn()
    renderChatInput({
      loading: false,
      pendingSends: [
        pendingSend({ id: "idle-head", text: "Idle queued copy" }),
        pendingSend({
          id: "idle-tail",
          text: "Idle fallback copy",
          status: "fallback_after_reply",
        }),
      ],
      onSendPending,
      onForceInsertPending: vi.fn(),
      onDiscardPendingItem: vi.fn(),
    })

    const headRow = screen.getByText("Idle queued copy").closest('[role="listitem"]') as HTMLElement
    const tailRow = screen
      .getByText("Idle fallback copy")
      .closest('[role="listitem"]') as HTMLElement
    expect(within(headRow).getByText("chat.pendingFallbackAfterReply")).toBeTruthy()
    expect(within(headRow).queryByRole("button", { name: "chat.pendingInsert" })).toBeNull()
    const sendNow = within(headRow).getByRole("button", { name: "chat.pendingSendNow" })
    expect(sendNow.getAttribute("title")).toBeNull()
    fireEvent.click(sendNow)
    expect(onSendPending).toHaveBeenCalledWith("idle-head")

    expect(within(tailRow).queryByRole("button", { name: "chat.pendingInsert" })).toBeNull()
    expect(within(tailRow).queryByRole("button", { name: "chat.pendingSendNow" })).toBeNull()
  })

  test("renders Scheduled rows read-only and does not skip their global FIFO head", () => {
    const onSendPending = vi.fn()
    renderChatInput({
      loading: false,
      pendingSends: [
        pendingSend({
          id: "scheduled-head",
          text: "Scheduled copy",
          managedBy: "scheduled",
          canForceInsert: false,
        }),
        pendingSend({ id: "desktop-tail", text: "Desktop copy" }),
      ],
      onSendPending,
      onDiscardPendingItem: vi.fn(),
      onEditPending: vi.fn(() => Promise.resolve(true)),
    })

    const scheduled = screen.getByText("Scheduled copy").closest('[role="listitem"]') as HTMLElement
    const desktop = screen.getByText("Desktop copy").closest('[role="listitem"]') as HTMLElement
    expect(scheduled.querySelector(".lucide-timer")).toBeTruthy()
    expect(within(scheduled).queryByRole("button", { name: "chat.pendingSendNow" })).toBeNull()
    expect(within(scheduled).queryByRole("button", { name: "chat.pendingMoreActions" })).toBeNull()
    expect(within(desktop).queryByRole("button", { name: "chat.pendingSendNow" })).toBeNull()
    expect(onSendPending).not.toHaveBeenCalled()
  })

  test("lets a waiting insertion return to send-after-reply from its menu", async () => {
    const onCancelForceInsertPending = vi.fn()
    renderChatInput({
      loading: true,
      pendingSends: [
        pendingSend({
          id: "waiting",
          text: "Waiting copy",
          mode: "force_insert",
          status: "waiting_tool_boundary",
          canForceInsert: false,
        }),
      ],
      onCancelForceInsertPending,
      onDiscardPendingItem: vi.fn(),
      onEditPending: vi.fn(() => Promise.resolve(true)),
    })

    const row = screen.getByText("Waiting copy").closest('[role="listitem"]') as HTMLElement
    const status = within(row).getByText("chat.pendingWaitingToolBoundary")
    expect(status.closest("span")?.getAttribute("aria-live")).toBe("polite")
    expect(row.querySelector(".animate-spin")).toBeTruthy()
    expect(within(row).queryByRole("button", { name: "chat.pendingInsert" })).toBeNull()

    openRadixMenu(within(row).getByRole("button", { name: "chat.pendingMoreActions" }))
    const changeMode = await screen.findByRole("menuitem", {
      name: "chat.pendingCancelForceInsert",
    })
    expect(screen.getByRole("menuitem", { name: "chat.pendingEdit" })).toBeTruthy()
    expect(screen.getByRole("menuitem", { name: "chat.pendingDelete" })).toBeTruthy()
    fireEvent.click(changeMode)

    expect(onCancelForceInsertPending).toHaveBeenCalledWith("waiting")
  })

  test("locks transient and channel rows while stopped rows only allow deletion", async () => {
    const onDiscardPendingItem = vi.fn()
    renderChatInput({
      loading: true,
      pendingSends: [
        pendingSend({ id: "saving", text: "Saving copy", status: "saving" }),
        pendingSend({ id: "inserting", text: "Inserting copy", status: "inserting" }),
        pendingSend({ id: "dispatching", text: "Dispatching copy", status: "dispatching" }),
        // Defensive legacy/local projection: non-channel held rows remain deletable.
        pendingSend({ id: "stopped", text: "Stopped copy", status: "held_after_stop" }),
        pendingSend({ id: "channel", text: "Channel copy", managedBy: "channel" }),
        pendingSend({
          id: "channel-stopped",
          text: "Channel stopped copy",
          status: "held_after_stop",
          managedBy: "channel",
        }),
      ],
      onDiscardPendingItem,
      onForceInsertPending: vi.fn(),
      onCancelForceInsertPending: vi.fn(),
      onEditPending: vi.fn(() => Promise.resolve(true)),
    })

    fireEvent.click(screen.getByRole("button", { name: "common.expand" }))

    for (const text of ["Saving copy", "Inserting copy", "Dispatching copy"]) {
      const row = screen.getByText(text).closest('[role="listitem"]') as HTMLElement
      expect(within(row).queryByRole("button", { name: "chat.pendingMoreActions" })).toBeNull()
    }

    const channelRow = screen.getByText("Channel copy").closest('[role="listitem"]') as HTMLElement
    expect(within(channelRow).queryByRole("button", { name: "chat.pendingInsert" })).toBeNull()
    expect(within(channelRow).queryByRole("button", { name: "chat.pendingMoreActions" })).toBeNull()

    const channelStoppedRow = screen
      .getByText("Channel stopped copy")
      .closest('[role="listitem"]') as HTMLElement
    expect(within(channelStoppedRow).getByText("chat.pendingHeldAfterStop")).toBeTruthy()
    expect(
      within(channelStoppedRow).queryByRole("button", { name: "chat.pendingSendNow" }),
    ).toBeNull()
    expect(
      within(channelStoppedRow).queryByRole("button", { name: "chat.pendingMoreActions" }),
    ).toBeNull()

    const stoppedRow = screen.getByText("Stopped copy").closest('[role="listitem"]') as HTMLElement
    expect(within(stoppedRow).getByText("chat.pendingHeldAfterStop")).toBeTruthy()
    openRadixMenu(within(stoppedRow).getByRole("button", { name: "chat.pendingMoreActions" }))

    const menuItems = await screen.findAllByRole("menuitem")
    expect(menuItems).toHaveLength(1)
    expect(menuItems[0]?.textContent).toContain("chat.pendingDelete")
    fireEvent.click(menuItems[0]!)
    expect(onDiscardPendingItem).toHaveBeenCalledWith("stopped")
  })

  test("shows saving then saved feedback and closes a successful pending edit", async () => {
    let resolveEdit!: (changed: boolean) => void
    const onEditPending = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          resolveEdit = resolve
        }),
    )
    renderChatInput({
      loading: true,
      pendingSends: [pendingSend({ id: "editable", text: "Original copy" })],
      onDiscardPendingItem: vi.fn(),
      onEditPending,
    })

    const row = screen.getByText("Original copy").closest('[role="listitem"]') as HTMLElement
    openRadixMenu(within(row).getByRole("button", { name: "chat.pendingMoreActions" }))
    fireEvent.click(await screen.findByRole("menuitem", { name: "chat.pendingEdit" }))

    const editor = within(row).getByRole("textbox", { name: "chat.pendingEdit" })
    fireEvent.change(editor, { target: { value: "Updated copy" } })
    vi.useFakeTimers()
    try {
      fireEvent.keyDown(editor, { key: "Enter" })
      expect(within(row).getByRole("button", { name: "common.saving" })).toBeTruthy()
      expect(within(row).getByRole("status").textContent).toBe("common.saving")

      await act(async () => {
        resolveEdit(true)
        await Promise.resolve()
      })

      expect(onEditPending).toHaveBeenCalledWith("editable", "Updated copy")
      expect(within(row).queryByRole("textbox", { name: "chat.pendingEdit" })).toBeNull()
      const saved = within(row).getByRole("status")
      expect(saved.textContent).toBe("common.saved")
      expect(saved.className).toContain("text-emerald-600")

      act(() => vi.advanceTimersByTime(1999))
      expect(within(row).getByRole("status")).toBeTruthy()
      act(() => vi.advanceTimersByTime(1))
      expect(within(row).queryByRole("status")).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })

  test("keeps a pending edit open with failed feedback when saving returns false", async () => {
    const onEditPending = vi.fn(() => Promise.resolve(false))
    renderChatInput({
      loading: true,
      pendingSends: [pendingSend({ id: "editable-false", text: "Original false copy" })],
      onDiscardPendingItem: vi.fn(),
      onEditPending,
    })

    const row = screen.getByText("Original false copy").closest('[role="listitem"]') as HTMLElement
    openRadixMenu(within(row).getByRole("button", { name: "chat.pendingMoreActions" }))
    fireEvent.click(await screen.findByRole("menuitem", { name: "chat.pendingEdit" }))

    const editor = within(row).getByRole("textbox", { name: "chat.pendingEdit" })
    fireEvent.change(editor, { target: { value: "Rejected copy" } })
    fireEvent.keyDown(editor, { key: "Enter" })

    await waitFor(() =>
      expect(within(row).getByRole("button", { name: "common.saveFailed" })).toBeTruthy(),
    )
    expect(within(row).getByRole("status").textContent).toBe("common.saveFailed")
    expect(within(row).getByDisplayValue("Rejected copy")).toBeTruthy()
  })

  test("catches rejected pending edits and exposes failed feedback", async () => {
    const onEditPending = vi.fn(() => Promise.reject(new Error("save failed")))
    renderChatInput({
      loading: true,
      pendingSends: [pendingSend({ id: "editable-reject", text: "Original reject copy" })],
      onDiscardPendingItem: vi.fn(),
      onEditPending,
    })

    const row = screen.getByText("Original reject copy").closest('[role="listitem"]') as HTMLElement
    openRadixMenu(within(row).getByRole("button", { name: "chat.pendingMoreActions" }))
    fireEvent.click(await screen.findByRole("menuitem", { name: "chat.pendingEdit" }))
    fireEvent.click(within(row).getByRole("button", { name: "common.save" }))

    await waitFor(() =>
      expect(within(row).getByRole("button", { name: "common.saveFailed" })).toBeTruthy(),
    )
    expect(within(row).getByRole("status").textContent).toBe("common.saveFailed")
    expect(within(row).getByRole("textbox", { name: "chat.pendingEdit" })).toBeTruthy()
  })

  test("shows loop as a direct semantic toolbar action and enters loop mode", () => {
    renderChatInput({ onLoopModeSubmit: vi.fn(() => Promise.resolve(true)) })

    fireEvent.click(screen.getByRole("button", { name: "chat.loopMode.enter" }))

    expect(screen.getByText("chat.loopMode.restricted")).toBeTruthy()
  })

  test("suppresses unsupported Goal and Plan modes without swallowing slash input", () => {
    const onSend = vi.fn()
    const onGoalModeSubmit = vi.fn(() => Promise.resolve(true))
    renderChatInput({
      input: "/goal verify the side chat",
      onSend,
      onGoalModeSubmit,
      onEnterPlanMode: vi.fn(),
      enableGoalAndPlanModes: false,
    })

    expect(screen.queryByRole("button", { name: "chat.goalMode.enter" })).toBeNull()
    expect(screen.queryByRole("button", { name: "planMode.enter" })).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "chat.send" }))

    expect(onSend).toHaveBeenCalledOnce()
    expect(onGoalModeSubmit).not.toHaveBeenCalled()
  })

  test("places model submenus below when neither horizontal side fits and space below is larger", async () => {
    const originalInnerWidth = window.innerWidth
    const originalGetBoundingClientRect = HTMLElement.prototype.getBoundingClientRect
    const longModel: AvailableModel = {
      ...model,
      providerId: "anthropic",
      providerName: "Anthropic",
      apiType: "anthropic",
      modelId: "claude-long-name",
      modelName: "Claude Sonnet 工作流验证超长模型名称",
    }

    Object.defineProperty(window, "innerWidth", {
      configurable: true,
      value: 430,
    })
    HTMLElement.prototype.getBoundingClientRect = vi.fn(() => ({
      x: 120,
      y: 0,
      top: 0,
      left: 120,
      right: 220,
      bottom: 20,
      width: 100,
      height: 20,
      toJSON: () => ({}),
    }))

    try {
      renderChatInput({
        availableModels: [model, longModel],
      })

      fireEvent.click(screen.getByText("GPT Test"))
      await waitFor(() => expect(screen.getAllByText("GPT Test").length).toBeGreaterThan(1))

      fireEvent.click(screen.getAllByText("GPT Test")[1])

      await waitFor(() => {
        const submenuItem = screen.getByText(longModel.modelName)
        expect(submenuItem.closest(".ha-menu-from-bottom")).toBeTruthy()
        expect(submenuItem.closest(".ha-menu-from-left")).toBeFalsy()
      })
    } finally {
      Object.defineProperty(window, "innerWidth", {
        configurable: true,
        value: originalInnerWidth,
      })
      HTMLElement.prototype.getBoundingClientRect = originalGetBoundingClientRect
    }
  })

  test("renders the workflow mode menu through a portal outside the input dock", async () => {
    renderChatInput({
      onDraftWorkflowModeChange: vi.fn(),
      onOpenWorkspace: vi.fn(),
    })

    const inputDock = screen.getByRole("textbox").closest(".rounded-input-dock")
    expect(inputDock).toBeTruthy()

    const workflowMenuButton = screen.getByRole("button", { name: "工作流模式" })
    fireEvent.pointerDown(workflowMenuButton)
    fireEvent.mouseDown(workflowMenuButton)
    fireEvent.click(workflowMenuButton)

    await waitFor(() => expect(screen.getByText("Ultracode")).toBeTruthy())
    const ultracodeOption = screen.getByText("Ultracode")

    expect(inputDock?.contains(ultracodeOption)).toBe(false)
    expect(ultracodeOption.closest(".rounded-floating")).toBeTruthy()
  })

  test("insets the context usage bar inside the rounded input dock corners", () => {
    const { view } = renderChatInput({
      contextUsage: {
        usedTokens: 12_000,
        contextWindow: 128_000,
        usedK: 12,
        ctxK: 128,
        pct: 9,
      },
    })

    expect(view.container.querySelector(".absolute.inset-x-4.bottom-0")).toBeTruthy()
    expect(view.container.querySelector(".h-full.rounded-full")).toBeTruthy()
    expect(view.container.querySelector(".absolute.inset-x-0.bottom-0")).toBeNull()
  })

  test.each([
    ["default", "smart"],
    ["smart", "yolo"],
    ["yolo", "default"],
  ] satisfies Array<[SessionMode, SessionMode]>)(
    "cycles permission mode from %s to %s with Shift+Tab",
    (permissionMode, nextMode) => {
      const onPermissionModeChange = vi.fn()
      renderChatInput({ permissionMode, onPermissionModeChange })

      fireEvent.keyDown(screen.getByRole("textbox"), { key: "Tab", shiftKey: true })

      expect(onPermissionModeChange).toHaveBeenCalledTimes(1)
      expect(onPermissionModeChange).toHaveBeenCalledWith(nextMode)
    },
  )

  test("does not cycle permission mode on plain Tab", () => {
    const onPermissionModeChange = vi.fn()
    renderChatInput({ onPermissionModeChange })

    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Tab" })

    expect(onPermissionModeChange).not.toHaveBeenCalled()
  })

  test("lets slash command menu consume Shift+Tab before permission cycling", async () => {
    const onPermissionModeChange = vi.fn()
    transportMock.call.mockImplementation((command: string) => {
      if (command === "get_awareness_config") return Promise.resolve({ enabled: false })
      if (command === "list_slash_commands") {
        return Promise.resolve([
          {
            name: "new",
            category: "session",
            descriptionKey: "slashCommands.new.description",
            hasArgs: false,
          },
        ])
      }
      return Promise.resolve([])
    })

    renderChatInput({ input: "/", onPermissionModeChange })

    await waitFor(() => expect(screen.getByText("/new")).toBeTruthy())
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Tab", shiftKey: true })

    expect(onPermissionModeChange).not.toHaveBeenCalled()
  })

  test.each([
    [false, false],
    [true, true],
  ])("shows /side only when the chat surface supports it", async (enabled, expectedVisible) => {
    transportMock.call.mockImplementation((command: string) => {
      if (command === "get_awareness_config") return Promise.resolve({ enabled: false })
      if (command === "list_slash_commands") {
        return Promise.resolve([
          {
            name: "help",
            category: "utility",
            descriptionKey: "slashCommands.help.description",
            hasArgs: false,
          },
          {
            name: "side",
            category: "session",
            descriptionKey: "slashCommands.side.description",
            hasArgs: true,
            argsOptional: true,
          },
        ])
      }
      return Promise.resolve([])
    })

    renderChatInput({ input: "/", enableSideChatCommand: enabled })

    await waitFor(() => expect(screen.getByText("/help")).toBeTruthy())
    expect(screen.queryByText("/side") !== null).toBe(expectedVisible)
  })

  test("syncs workflow mode status from slash command events", async () => {
    transportMock.call.mockImplementation((command: string) => {
      if (command === "get_awareness_config") return Promise.resolve({ enabled: false })
      if (command === "get_workflow_mode") return Promise.resolve({ mode: "off" })
      return Promise.resolve([])
    })

    renderChatInput({ currentSessionId: "s1" })

    await waitFor(() => {
      expect(transportMock.call).toHaveBeenCalledWith("get_workflow_mode", { sessionId: "s1" })
    })
    expect(screen.queryByText("chat.workflowMode.active")).toBeNull()

    act(() => {
      window.dispatchEvent(
        new CustomEvent("hope-agent:workflow-mode-changed", {
          detail: { sessionId: "other", mode: "ultracode" },
        }),
      )
    })
    expect(screen.queryByText("chat.workflowMode.active")).toBeNull()

    act(() => {
      window.dispatchEvent(
        new CustomEvent("hope-agent:workflow-mode-changed", {
          detail: { sessionId: "s1", mode: "on" },
        }),
      )
    })

    expect(await screen.findByText("自动")).toBeTruthy()
    expect(screen.getByText("chat.workflowMode.activeOnDetail")).toBeTruthy()
  })

  test("disables workflow controls and ignores mode events on embedded surfaces", () => {
    renderChatInput({
      currentSessionId: "side",
      enableWorkflowMode: false,
      draftWorkflowMode: "on",
    })
    expect(transportMock.call).not.toHaveBeenCalledWith("get_workflow_mode", { sessionId: "side" })
    expect(screen.queryByRole("button", { name: "工作流模式" })).toBeNull()
    act(() => {
      window.dispatchEvent(
        new CustomEvent("hope-agent:workflow-mode-changed", {
          detail: { sessionId: "side", mode: "on" },
        }),
      )
    })
    expect(screen.queryByText("chat.workflowMode.active")).toBeNull()
    expect(transportMock.call).not.toHaveBeenCalledWith("set_workflow_mode", expect.anything())
  })

  test("submits the current draft through goal mode instead of normal send", async () => {
    const onGoalModeSubmit = vi.fn(() => Promise.resolve(true))
    const onInputChange = vi.fn()
    const onSend = vi.fn()
    const rectSpy = vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(
      () =>
        ({
          x: 0,
          y: 0,
          width: 1200,
          height: 80,
          top: 0,
          left: 0,
          right: 1200,
          bottom: 80,
          toJSON: () => ({}),
        }) as DOMRect,
    )

    try {
      renderChatInput({
        input: "Complete Goal v2 review",
        onGoalModeSubmit,
        onInputChange,
        onSend,
      })

      fireEvent.click(await screen.findByRole("button", { name: "chat.goalMode.enter" }))
      expect(screen.getByText("chat.goalMode.restricted")).toBeTruthy()

      fireEvent.click(screen.getByRole("button", { name: "chat.send" }))

      await waitFor(() => {
        expect(onGoalModeSubmit).toHaveBeenCalledWith("Complete Goal v2 review")
      })
      expect(onSend).not.toHaveBeenCalled()
      expect(onInputChange).toHaveBeenCalledWith("")
    } finally {
      rectSpy.mockRestore()
    }
  })

  test("treats /goal drafts as goal mode when sent directly", async () => {
    const onGoalModeSubmit = vi.fn(() => Promise.resolve(true))
    const onInputChange = vi.fn()
    const onSend = vi.fn()

    renderChatInput({
      input: "/goal Complete the product-grade UI pass",
      onGoalModeSubmit,
      onInputChange,
      onSend,
    })

    fireEvent.click(screen.getByRole("button", { name: "chat.send" }))

    await waitFor(() => {
      expect(onGoalModeSubmit).toHaveBeenCalledWith("Complete the product-grade UI pass")
    })
    expect(onSend).not.toHaveBeenCalled()
    expect(onInputChange).toHaveBeenCalledWith("")
  })

  test("strips /goal when the goal composer is already active", async () => {
    const onGoalModeSubmit = vi.fn(() => Promise.resolve(true))
    const onInputChange = vi.fn()

    renderChatInput({
      input: "/goal Complete the product-grade UI pass",
      onGoalModeSubmit,
      onInputChange,
    })

    fireEvent.click(await screen.findByRole("button", { name: "chat.goalMode.enter" }))
    fireEvent.click(screen.getByRole("button", { name: "chat.send" }))

    await waitFor(() => {
      expect(onGoalModeSubmit).toHaveBeenCalledWith("Complete the product-grade UI pass")
    })
    expect(onInputChange).toHaveBeenCalledWith("")
  })

  test("submits the current draft through loop mode instead of normal send", async () => {
    const onLoopModeSubmit = vi.fn(() => Promise.resolve(true))
    const onInputChange = vi.fn()
    const onSend = vi.fn()

    renderChatInput({
      input: "每天检查发布阻塞项",
      onLoopModeSubmit,
      onInputChange,
      onSend,
    })

    fireEvent.click(screen.getByRole("button", { name: "chat.loopMode.enter" }))
    expect(screen.getByText("chat.loopMode.restricted")).toBeTruthy()

    fireEvent.click(screen.getByRole("button", { name: "chat.send" }))

    await waitFor(() => {
      expect(onLoopModeSubmit).toHaveBeenCalledWith("每天检查发布阻塞项")
    })
    expect(onSend).not.toHaveBeenCalled()
    expect(onInputChange).toHaveBeenCalledWith("")
  })

  test("treats /loop drafts as loop mode when sent directly", async () => {
    const onLoopModeSubmit = vi.fn(() => Promise.resolve(true))
    const onInputChange = vi.fn()
    const onSend = vi.fn()

    renderChatInput({
      input: "/loop every 10m: check release blockers",
      onLoopModeSubmit,
      onInputChange,
      onSend,
    })

    fireEvent.click(screen.getByRole("button", { name: "chat.send" }))

    await waitFor(() => {
      expect(onLoopModeSubmit).toHaveBeenCalledWith("every 10m: check release blockers")
    })
    expect(onSend).not.toHaveBeenCalled()
    expect(onInputChange).toHaveBeenCalledWith("")
  })

  test("strips /loop when the loop composer is already active", async () => {
    const onLoopModeSubmit = vi.fn(() => Promise.resolve(true))
    const onInputChange = vi.fn()

    renderChatInput({
      input: "/loop every 10m: check release blockers",
      onLoopModeSubmit,
      onInputChange,
    })

    fireEvent.click(await screen.findByRole("button", { name: "chat.loopMode.enter" }))
    fireEvent.click(screen.getByRole("button", { name: "chat.send" }))

    await waitFor(() => {
      expect(onLoopModeSubmit).toHaveBeenCalledWith("every 10m: check release blockers")
    })
    expect(onInputChange).toHaveBeenCalledWith("")
  })

  test("lets /goal drafts bypass slash execution on Enter", async () => {
    const onGoalModeSubmit = vi.fn(() => Promise.resolve(true))
    const onCommandAction = vi.fn()
    transportMock.call.mockImplementation((command: string) => {
      if (command === "get_awareness_config") return Promise.resolve({ enabled: false })
      if (command === "list_slash_commands") {
        return Promise.resolve([
          {
            name: "goal",
            category: "utility",
            descriptionKey: "slashCommands.goal.description",
            hasArgs: true,
            argsOptional: true,
            argOptions: ["status", "pause", "resume", "clear"],
          },
        ])
      }
      if (command === "execute_slash_command") {
        return Promise.resolve({
          content: "should not execute",
          action: { type: "displayOnly" },
        })
      }
      return Promise.resolve([])
    })

    renderChatInput({
      input: "/goal Build a durable goal flow",
      onGoalModeSubmit,
      onCommandAction,
    })

    await waitFor(() => {
      expect(transportMock.call).toHaveBeenCalledWith("list_slash_commands", { sessionId: null })
    })
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" })

    await waitFor(() => {
      expect(onGoalModeSubmit).toHaveBeenCalledWith("Build a durable goal flow")
    })
    expect(onCommandAction).not.toHaveBeenCalled()
    expect(transportMock.call).not.toHaveBeenCalledWith("execute_slash_command", expect.anything())
  })

  test("lets /loop drafts bypass slash execution on Enter", async () => {
    const onLoopModeSubmit = vi.fn(() => Promise.resolve(true))
    const onCommandAction = vi.fn()
    transportMock.call.mockImplementation((command: string) => {
      if (command === "get_awareness_config") return Promise.resolve({ enabled: false })
      if (command === "list_slash_commands") {
        return Promise.resolve([
          {
            name: "loop",
            category: "utility",
            descriptionKey: "slashCommands.loop.description",
            hasArgs: true,
            argsOptional: true,
            argOptions: ["status", "pause", "resume", "stop"],
          },
        ])
      }
      if (command === "execute_slash_command") {
        return Promise.resolve({
          content: "should not execute",
          action: { type: "displayOnly" },
        })
      }
      return Promise.resolve([])
    })

    renderChatInput({
      input: "/loop Build release notes every 10m",
      onLoopModeSubmit,
      onCommandAction,
    })

    await waitFor(() => {
      expect(transportMock.call).toHaveBeenCalledWith("list_slash_commands", { sessionId: null })
    })
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" })

    await waitFor(() => {
      expect(onLoopModeSubmit).toHaveBeenCalledWith("Build release notes every 10m")
    })
    expect(onCommandAction).not.toHaveBeenCalled()
    expect(transportMock.call).not.toHaveBeenCalledWith("execute_slash_command", expect.anything())
  })

  test("executes /loop drafts as slash commands when loop composer submit is unavailable", async () => {
    const onCommandAction = vi.fn()
    const onSend = vi.fn()
    transportMock.call.mockImplementation((command: string) => {
      if (command === "get_awareness_config") return Promise.resolve({ enabled: false })
      if (command === "list_slash_commands") {
        return Promise.resolve([
          {
            name: "loop",
            category: "utility",
            descriptionKey: "slashCommands.loop.description",
            hasArgs: true,
            argsOptional: true,
            argOptions: ["status", "pause", "resume", "stop"],
          },
        ])
      }
      if (command === "execute_slash_command") {
        return Promise.resolve({
          content: "Loop created.",
          action: { type: "displayOnly" },
        })
      }
      return Promise.resolve([])
    })

    renderChatInput({
      input: "/loop Build release notes every 10m",
      currentSessionId: "s1",
      currentAgentId: "agent-test",
      onCommandAction,
      onSend,
    })

    await waitFor(() => {
      expect(transportMock.call).toHaveBeenCalledWith("list_slash_commands", { sessionId: "s1" })
    })
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" })

    await waitFor(() => {
      expect(transportMock.call).toHaveBeenCalledWith("execute_slash_command", {
        sessionId: "s1",
        agentId: "agent-test",
        commandText: "/loop Build release notes every 10m",
      })
    })
    expect(onCommandAction).toHaveBeenCalledWith(
      expect.objectContaining({
        content: "Loop created.",
        _slashCommandText: "/loop Build release notes every 10m",
      }),
    )
    expect(onSend).not.toHaveBeenCalled()
  })

  test("keeps goal composer and plan composer mutually exclusive", async () => {
    const onExitPlanMode = vi.fn(() => Promise.resolve())

    renderChatInput({
      planState: "planning",
      onExitPlanMode,
    })

    expect(screen.getByText("planMode.restricted")).toBeTruthy()

    fireEvent.click(await screen.findByRole("button", { name: "chat.goalMode.enter" }))

    expect(onExitPlanMode).toHaveBeenCalledTimes(1)
    expect(screen.getByText("chat.goalMode.restricted")).toBeTruthy()
    await waitFor(() => {
      expect(screen.queryByText("planMode.restricted")).toBeNull()
    })
  })

  test("passes the selected active-goal action when goal mode appends follow-up", async () => {
    const onGoalModeSubmit = vi.fn(() => Promise.resolve(true))
    const onInputChange = vi.fn()
    const rectSpy = vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(
      () =>
        ({
          x: 0,
          y: 0,
          width: 1200,
          height: 80,
          top: 0,
          left: 0,
          right: 1200,
          bottom: 80,
          toJSON: () => ({}),
        }) as DOMRect,
    )

    try {
      renderChatInput({
        input: "Manual browser smoke",
        goalSnapshot: activeGoalSnapshot,
        onGoalModeSubmit,
        onInputChange,
      })

      fireEvent.click(await screen.findByRole("button", { name: "chat.goalMode.enter" }))
      expect(screen.getByText("chat.goalMode.activeRestricted")).toBeTruthy()

      fireEvent.click(screen.getByRole("button", { name: "chat.goalMode.actionFollowUp" }))
      fireEvent.click(screen.getByRole("button", { name: "chat.send" }))

      await waitFor(() => {
        expect(onGoalModeSubmit).toHaveBeenCalledWith("Manual browser smoke", "append_follow_up")
      })
      expect(onInputChange).toHaveBeenCalledWith("")
    } finally {
      rectSpy.mockRestore()
    }
  })

  test("shows the active goal strip with required criteria progress above the composer", () => {
    renderChatInput({ goalSnapshot: activeGoalSnapshot })

    expect(screen.getByText("chat.goalMode.activeGoal")).toBeTruthy()
    expect(screen.getByText("Complete Goal v2 review")).toBeTruthy()
    expect(screen.getByText("1/2")).toBeTruthy()
  })

  test("projects goal acceptance as a compact user-attention activity", () => {
    renderChatInput({
      goalSnapshot: activeGoalSnapshot,
      autonomyActivity: {
        sessionId: "s1",
        state: "waiting_user",
        headlineCode: "waiting_goal_acceptance",
        currentStep: "Complete Goal v4 review",
        waitingOn: {
          kind: "goal",
          reasonCode: "goal_acceptance_required",
          sourceId: "goal-1",
          label: "Complete Goal v4 review",
        },
        nextAction: {
          kind: "user",
          reasonCode: "review_goal_closure",
          sourceId: "goal-1",
          label: "Complete Goal v4 review",
        },
        needsUser: true,
        counts: {
          activeWorkflows: 0,
          activeTasks: 0,
          activeLoops: 0,
          activeJobs: 0,
          awaitingApproval: 0,
        },
        sourceRefs: [],
        projectedAt: "2026-01-01T00:11:00Z",
      },
    })

    const activity = screen.getByText("chat.activity.waitingGoalAcceptance")
    expect(activity).toBeTruthy()
    expect(activity.getAttribute("data-ha-title-tip")).toContain("Complete Goal v4 review")
  })

  test("shows a compact workflow progress line for the most relevant run", () => {
    renderChatInput({
      workflowProgressRun: {
        id: "wfr_attention",
        sessionId: "s1",
        kind: "coding.workflow",
        state: "awaiting_approval",
        executionMode: "guarded",
        scriptHash: "abc",
        scriptSource: "export default async function main(workflow) {}",
        budget: { sizeGuideline: "large" },
        cursorSeq: 12,
        createdAt: "2026-07-08T00:00:00Z",
        updatedAt: "2026-07-08T00:03:00Z",
      },
      workflowProgressCount: 2,
      onOpenWorkspace: vi.fn(),
    })

    expect(screen.getByText("chat.workflowProgress.title")).toBeTruthy()
    expect(screen.getByText("coding.workflow")).toBeTruthy()
    expect(screen.getByText("chat.workflowProgress.stateAwaitingApproval")).toBeTruthy()
    expect(screen.getByText("chat.workflowProgress.steps")).toBeTruthy()
    expect(screen.getByText("chat.workflowProgress.more")).toBeTruthy()
    expect(screen.getByRole("button", { name: "chat.workflowProgress.view" })).toBeTruthy()
  })

  test("folds workflow progress into the single active-goal activity strip", () => {
    renderChatInput({
      goalSnapshot: activeGoalSnapshot,
      autonomyActivity: {
        sessionId: "s1",
        state: "active",
        headlineCode: "running_workflow",
        currentStep: "Review implementation evidence",
        needsUser: false,
        counts: {
          activeWorkflows: 1,
          activeTasks: 0,
          activeLoops: 0,
          activeJobs: 2,
          awaitingApproval: 0,
        },
        sourceRefs: [],
        projectedAt: "2026-07-08T00:03:00Z",
      },
      workflowProgressRun: {
        id: "wfr_goal_owned",
        sessionId: "s1",
        kind: "coding.workflow",
        state: "running",
        executionMode: "guarded",
        scriptHash: "abc",
        scriptSource: "export default async function main(workflow) {}",
        budget: { sizeGuideline: "large" },
        cursorSeq: 4,
        createdAt: "2026-07-08T00:00:00Z",
        updatedAt: "2026-07-08T00:03:00Z",
      },
    })

    expect(screen.getByText("chat.activity.runningWorkflow")).toBeTruthy()
    expect(screen.queryByText("chat.workflowProgress.title")).toBeNull()
  })

  test("shows unified Loop activity when no Goal or Workflow strip owns the status", () => {
    renderChatInput({
      autonomyActivity: {
        sessionId: "s1",
        state: "waiting_external",
        headlineCode: "waiting_loop_trigger",
        currentStep: "Wait for the monitored file",
        waitingOn: {
          kind: "loop",
          reasonCode: "loop_waiting_trigger",
          sourceId: "loop-1",
          label: "Wait for the monitored file",
        },
        nextWakeupAt: "2026-07-08T00:20:00Z",
        needsUser: false,
        counts: {
          activeWorkflows: 0,
          activeTasks: 0,
          activeLoops: 1,
          activeJobs: 1,
          awaitingApproval: 0,
        },
        sourceRefs: [],
        projectedAt: "2026-07-08T00:03:00Z",
      },
      onOpenWorkspace: vi.fn(),
    })

    expect(screen.getByText("chat.activity.waitingLoopTrigger")).toBeTruthy()
    expect(screen.getByText("Wait for the monitored file")).toBeTruthy()
  })

  test("replaces background subagent wire identifiers with a friendly label", () => {
    renderChatInput({
      autonomyActivity: {
        sessionId: "s1",
        state: "waiting_external",
        headlineCode: "waiting_background_work",
        currentStep: "subagent:batch",
        waitingOn: {
          kind: "job",
          reasonCode: "background_work_running",
          sourceId: "job-1",
          label: "subagent:batch",
        },
        needsUser: false,
        counts: {
          activeWorkflows: 0,
          activeTasks: 0,
          activeLoops: 0,
          activeJobs: 1,
          awaitingApproval: 0,
        },
        sourceRefs: [],
        projectedAt: "2026-07-08T00:03:00Z",
      },
      onOpenWorkspace: vi.fn(),
    })

    expect(screen.getByText("任务组")).toBeTruthy()
    expect(screen.queryByText("subagent:batch")).toBeNull()
  })

  test("previews required optional and follow-up criteria while editing the active goal", () => {
    renderChatInput({
      goalSnapshot: {
        ...activeGoalSnapshot,
        goal: {
          ...activeGoalSnapshot.goal,
          completionCriteria:
            "[required] code is reviewed\n[optional] polish copy\n[follow-up] browser smoke",
        },
      },
    })

    fireEvent.click(screen.getByRole("button", { name: "chat.goalMode.edit" }))

    expect(screen.getByText("chat.goalMode.criteriaPreview")).toBeTruthy()
    expect(screen.getByText("chat.goalMode.criteriaRequiredCount")).toBeTruthy()
    expect(screen.getByText("chat.goalMode.criteriaOptionalCount")).toBeTruthy()
    expect(screen.getByText("chat.goalMode.criteriaFollowUpCount")).toBeTruthy()
    expect(screen.getByText("code is reviewed")).toBeTruthy()
    expect(screen.getByText("polish copy")).toBeTruthy()
    expect(screen.getByText("browser smoke")).toBeTruthy()
  })

  test("stages workflow mode in a draft session without materializing it", async () => {
    const onEnsureSession = vi.fn(() => Promise.resolve("s-created"))
    const onDraftWorkflowModeChange = vi.fn()
    transportMock.call.mockImplementation((command: string, args?: unknown) => {
      if (command === "get_awareness_config") return Promise.resolve({ enabled: false })
      if (command === "set_workflow_mode") {
        return Promise.resolve({ mode: (args as { mode?: string } | undefined)?.mode ?? "off" })
      }
      return Promise.resolve([])
    })
    const rectSpy = vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(
      () =>
        ({
          x: 0,
          y: 0,
          width: 1200,
          height: 80,
          top: 0,
          left: 0,
          right: 1200,
          bottom: 80,
          toJSON: () => ({}),
        }) as DOMRect,
    )

    try {
      renderChatInput({ currentSessionId: null, onEnsureSession, onDraftWorkflowModeChange })

      const workflowButton = await screen.findByRole("button", {
        name: "工作流模式",
      })
      fireEvent.pointerDown(workflowButton, { button: 0, ctrlKey: false, pointerType: "mouse" })
      fireEvent.click(workflowButton)
      fireEvent.click((await screen.findByText("自动")).closest("button")!)

      await waitFor(() => {
        expect(onDraftWorkflowModeChange).toHaveBeenCalledWith("on")
      })
      expect(onEnsureSession).not.toHaveBeenCalled()
      expect(transportMock.call).not.toHaveBeenCalledWith("set_workflow_mode", expect.anything())
      expect(await screen.findByText("chat.workflowMode.activeOnDetail")).toBeTruthy()
    } finally {
      rectSpy.mockRestore()
    }
  })

  test("suggests workflow mode for explicit orchestration requests", async () => {
    const onDraftWorkflowModeChange = vi.fn()

    renderChatInput({
      input: "请用 workflow 多代理交叉验证完成这次迁移",
      currentSessionId: null,
      onDraftWorkflowModeChange,
    })

    expect(screen.getByText("chat.workflowTriggerHint.title")).toBeTruthy()
    fireEvent.click(screen.getByRole("button", { name: "chat.workflowTriggerHint.enable" }))

    await waitFor(() => {
      expect(onDraftWorkflowModeChange).toHaveBeenCalledWith("on")
    })
    expect(transportMock.call).not.toHaveBeenCalledWith("set_workflow_mode", expect.anything())
  })

  test("does not suggest workflow mode for plain workflow questions", () => {
    renderChatInput({ input: "workflow 是什么？" })

    expect(screen.queryByText("chat.workflowTriggerHint.title")).toBeNull()
  })

  test("materializes a draft session before executing workflow slash mode command", async () => {
    const onEnsureSession = vi.fn(() => Promise.resolve("s-created"))
    const onCommandAction = vi.fn()
    transportMock.call.mockImplementation((command: string) => {
      if (command === "get_awareness_config") return Promise.resolve({ enabled: false })
      if (command === "list_slash_commands") {
        return Promise.resolve([
          {
            name: "workflow",
            category: "utility",
            descriptionKey: "slashCommands.workflow.description",
            hasArgs: true,
            argsOptional: true,
            argOptions: ["on", "off", "ultracode"],
          },
        ])
      }
      if (command === "execute_slash_command") {
        return Promise.resolve({
          content: "Workflow Mode is now **On** (`on`).",
          action: { type: "setWorkflowMode", mode: "on" },
        })
      }
      return Promise.resolve([])
    })

    renderChatInput({
      input: "/workflow on",
      currentSessionId: null,
      onEnsureSession,
      onCommandAction,
    })

    await waitFor(() => expect(screen.getByText("on")).toBeTruthy())
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" })

    await waitFor(() => {
      expect(onEnsureSession).toHaveBeenCalledTimes(1)
      expect(transportMock.call).toHaveBeenCalledWith("execute_slash_command", {
        sessionId: "s-created",
        agentId: "ha-main",
        commandText: "/workflow on",
      })
      expect(onCommandAction).toHaveBeenCalledWith(
        expect.objectContaining({
          action: { type: "setWorkflowMode", mode: "on" },
          _sessionId: "s-created",
          _slashCommandText: "/workflow on",
        }),
      )
    })
  })

  test("lets file mention menu consume Shift+Tab before permission cycling", async () => {
    const uninstallFocusTracker = installFocusVisibilityTracker()
    const onInputChange = vi.fn()
    const onPermissionModeChange = vi.fn()
    // In the composer a bare `@` shows the note section; a query (`@notes`) drives
    // the file-search section. searchFiles backs that path (list mode is for `/`).
    transportMock.searchFiles.mockResolvedValue({
      root: "/tmp",
      matches: [
        { name: "notes.md", path: "/tmp/notes.md", relPath: "notes.md", isDir: false, score: 1 },
      ],
      truncated: false,
    })

    try {
      renderChatInput({
        input: "@notes",
        onInputChange,
        onPermissionModeChange,
        workingDir: "/tmp",
      })

      // Nudge the mention popper open (mirrors a caret move after typing `@notes`).
      const textbox = screen.getByRole("textbox")
      fireEvent.select(textbox)

      await waitFor(() => expect(screen.getByText("notes.md")).toBeTruthy())
      fireEvent.pointerDown(textbox)
      fireEvent.keyDown(textbox, { key: "Tab", shiftKey: true })

      expect(onPermissionModeChange).not.toHaveBeenCalled()
      expect(onInputChange).toHaveBeenCalledWith("@notes.md ")
      expect(document.documentElement.dataset.inputModality).toBe("pointer")
    } finally {
      uninstallFocusTracker()
      delete document.documentElement.dataset.inputModality
      delete document.documentElement.dataset.focusIndicators
    }
  })

  test("lists the current agent as a valid self-fork target in the @ menu", async () => {
    renderChatInput({
      input: "@",
      enableAgentMention: true,
      currentAgentId: "ha-main",
      agents: [
        {
          id: "ha-main",
          name: "Hope",
          description: "通用 AI 助手",
        },
      ],
    })

    fireEvent.select(screen.getByRole("textbox"))

    await waitFor(() => expect(screen.getByText("Hope")).toBeTruthy())
    expect(screen.getByText("@agent")).toBeTruthy()
  })

  test("cycles recent user input history only from an empty draft", () => {
    const onInputChange = vi.fn()
    const { props, view } = renderChatInput({
      input: "",
      inputHistory: ["second", "first"],
      onInputChange,
    })

    fireEvent.keyDown(screen.getByRole("textbox"), { key: "ArrowUp" })
    expect(onInputChange).toHaveBeenLastCalledWith("second")

    view.rerender(
      <TooltipProvider>
        <ChatInput {...props} input="second" />
      </TooltipProvider>,
    )
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "ArrowDown" })
    expect(onInputChange).toHaveBeenLastCalledWith("")
  })

  test("resets history browsing after sending a selected history item", () => {
    const onInputChange = vi.fn()
    const onSend = vi.fn()
    const { props, view } = renderChatInput({
      input: "",
      inputHistory: ["second", "first"],
      onInputChange,
      onSend,
    })

    fireEvent.keyDown(screen.getByRole("textbox"), { key: "ArrowUp" })
    expect(onInputChange).toHaveBeenLastCalledWith("second")

    view.rerender(
      <TooltipProvider>
        <ChatInput {...props} input="second" />
      </TooltipProvider>,
    )
    act(() => emitEnterToSendPreference(true))
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" })
    expect(onSend).toHaveBeenCalledTimes(1)

    view.rerender(
      <TooltipProvider>
        <ChatInput {...props} input="" />
      </TooltipProvider>,
    )
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "ArrowUp" })
    expect(onInputChange).toHaveBeenLastCalledWith("second")
  })

  test("does not replace a manual draft with input history", () => {
    const onInputChange = vi.fn()
    renderChatInput({
      input: "manual draft",
      inputHistory: ["previous"],
      onInputChange,
    })

    fireEvent.keyDown(screen.getByRole("textbox"), { key: "ArrowUp" })

    expect(onInputChange).not.toHaveBeenCalled()
  })

  test("inserts a selected quick prompt from the hash menu", async () => {
    const onInputChange = vi.fn()
    renderChatInput({
      input: "please #sum",
      onInputChange,
      quickPrompts: [
        {
          id: "qp1",
          title: "Summarize",
          content: "summarize this thread",
          createdAt: "2026-06-28T00:00:00Z",
        },
      ],
    })

    fireEvent.select(screen.getByRole("textbox"))

    await waitFor(() => expect(screen.getByText("Summarize")).toBeTruthy())
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" })

    expect(onInputChange).toHaveBeenCalledWith("please summarize this thread")
  })

  test("lets Enter send when the hash menu has no quick prompt matches", async () => {
    const onSend = vi.fn()
    renderChatInput({
      input: "#triage",
      onSend,
      quickPrompts: [
        {
          id: "qp1",
          title: "Summarize",
          content: "summarize this thread",
          createdAt: "2026-06-28T00:00:00Z",
        },
      ],
    })

    fireEvent.select(screen.getByRole("textbox"))

    await waitFor(() => expect(screen.getByText("chat.quickPrompts.noMatches")).toBeTruthy())
    act(() => emitEnterToSendPreference(true))
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" })

    expect(onSend).toHaveBeenCalledTimes(1)
  })

  test("explicit interrupted execution state wins over loading for task progress", () => {
    renderChatInput({
      loading: true,
      taskProgressSnapshot: inProgressTaskSnapshot,
      executionState: "interrupted",
    })

    expect(screen.getByText("chat.taskProgressWaiting")).toBeTruthy()
    expect(screen.queryByText("chat.taskProgressRunning")).toBeNull()
  })

  test("explicit cancelling execution state wins over loading for task progress", () => {
    renderChatInput({
      loading: true,
      taskProgressSnapshot: inProgressTaskSnapshot,
      executionState: "cancelling",
    })

    expect(screen.getByText("chat.taskProgressCancelling")).toBeTruthy()
    expect(screen.queryByText("chat.taskProgressRunning")).toBeNull()
  })

  test("explicit failed execution state wins over loading for task progress", () => {
    renderChatInput({
      loading: true,
      taskProgressSnapshot: inProgressTaskSnapshot,
      executionState: "failed",
    })

    expect(screen.getByText("chat.taskProgressFailed")).toBeTruthy()
    expect(screen.queryByText("chat.taskProgressRunning")).toBeNull()
  })
})

describe("assistant composer presentation", () => {
  test("keeps advanced choices on demand and uses the existing model and permission handlers", async () => {
    const alternativeModel = { ...model, modelId: "other", modelName: "Other Model" }
    const { props } = renderChatInput({
      presentation: "assistant",
      availableModels: [model, alternativeModel],
    })
    expect(screen.getByRole("textbox")).toHaveAttribute(
      "aria-placeholder",
      "personalAssistant.messagePlaceholder",
    )
    expect(screen.queryByRole("button", { name: /chat.permissionMode.default.label/ })).toBeNull()
    expect(screen.queryByText(model.modelName)).toBeNull()
    const options = screen.getByRole("button", { name: "chat.composerOptions" })
    fireEvent.click(options)
    expect(options).toHaveAttribute("aria-expanded", "true")
    fireEvent.click(screen.getByRole("button", { name: /GPT Test.*effort.medium/ }))
    fireEvent.click(await screen.findByRole("button", { name: "GPT Test" }))
    fireEvent.click(await screen.findByRole("button", { name: "Other Model" }))
    expect(props.onModelChange).toHaveBeenCalledWith("openai::other", {
      applyToAgentDefault: false,
    })
    fireEvent.click(screen.getByRole("button", { name: /chat.permissionMode.default.label/ }))
    fireEvent.click(screen.getByText("chat.permissionMode.smart.label"))
    expect(props.onPermissionModeChange).toHaveBeenCalledWith("smart", {
      applyToAgentDefault: false,
    })
    fireEvent.click(screen.getByRole("button", { name: /GPT Test.*effort.medium/ }))
    fireEvent.click(await screen.findByRole("button", { name: "GPT Test" }))
    fireEvent.click(options)
    expect(screen.queryByRole("menu")).toBeNull()
    expect(options).toHaveAttribute("aria-expanded", "false")
    expect(screen.queryByRole("button", { name: /chat.permissionMode.default.label/ })).toBeNull()
  })

  test("reveals permission controls when the keyboard shortcut changes the mode", () => {
    const { props } = renderChatInput({ presentation: "assistant" })
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Tab", shiftKey: true })
    expect(props.onPermissionModeChange).toHaveBeenCalledWith("smart")
    expect(screen.getByRole("button", { name: "chat.composerOptions" })).toHaveAttribute(
      "aria-expanded",
      "true",
    )
    expect(screen.getByRole("button", { name: /chat.permissionMode.default.label/ })).toBeVisible()
  })

  test("leaves Send and Stop reachable while options are closed", () => {
    const { props } = renderChatInput({
      presentation: "assistant",
      input: "Hello",
      loading: true,
      onStop: vi.fn(),
    })
    fireEvent.click(screen.getByRole("button", { name: "chat.stopReply" }))
    expect(props.onStop).toHaveBeenCalledOnce()
    fireEvent.click(screen.getByRole("button", { name: "chat.queueMessage" }))
    expect(props.onSend).toHaveBeenCalledOnce()
  })

  test("starts with compact task progress and still opens work details", () => {
    const onOpenWorkspace = vi.fn()
    renderChatInput({
      presentation: "assistant",
      taskProgressSnapshot: inProgressTaskSnapshot,
      onOpenWorkspace,
    })
    expect(screen.getByRole("button", { name: /^chat.tasks / })).toHaveAttribute(
      "aria-expanded",
      "false",
    )
    fireEvent.click(screen.getByRole("button", { name: "打开工作台" }))
    expect(onOpenWorkspace).toHaveBeenCalledOnce()
  })
})

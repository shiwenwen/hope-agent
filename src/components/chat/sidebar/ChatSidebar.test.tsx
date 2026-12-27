// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { afterEach, expect, test, vi } from "vitest"
import { TooltipProvider } from "@/components/ui/tooltip"
import type { SessionMeta, SessionSearchResult } from "@/types/chat"
import type { ProjectMeta } from "@/types/project"
import ChatSidebar from "./ChatSidebar"
import type { ChatSidebarProps } from "./types"

const mocks = vi.hoisted(() => ({
  call: vi.fn(),
  t: vi.fn((key: string) => key),
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn() },
}))

vi.mock("@/lib/transport-provider", () => ({
  getTransport: () => ({ call: mocks.call }),
}))
vi.mock("@/lib/logger", () => ({ logger: { error: vi.fn(), warn: vi.fn() } }))
vi.mock("sonner", () => ({ toast: mocks.toast }))
vi.mock("react-i18next", async (importOriginal) => ({
  ...(await importOriginal<typeof import("react-i18next")>()),
  useTranslation: () => ({ t: mocks.t }),
}))

function renderSidebar(props: Partial<ChatSidebarProps> = {}) {
  const onSwitchSession = vi.fn()
  const onSessionDeleted = vi.fn()
  const onArchiveSession = vi.fn()
  const view = (overrides: Partial<ChatSidebarProps>) => (
    <TooltipProvider>
      <ChatSidebar
        sessions={[]}
        agents={[]}
        currentSessionId={null}
        readableSessionId={null}
        loadingSessionIds={new Set()}
        totalUnreadCount={0}
        panelWidth={280}
        sidebarCollapsed={false}
        onPanelWidthChange={vi.fn()}
        onSidebarCollapsedChange={vi.fn()}
        onSwitchSession={onSwitchSession}
        onNewChat={vi.fn()}
        onArchiveSession={onArchiveSession}
        onSessionDeleted={onSessionDeleted}
        {...props}
        {...overrides}
      />
    </TooltipProvider>
  )
  const { rerender } = render(view({}))
  return {
    onSwitchSession,
    onSessionDeleted,
    onArchiveSession,
    rerender: (overrides: Partial<ChatSidebarProps>) => rerender(view(overrides)),
  }
}

afterEach(() => {
  cleanup()
  localStorage.clear()
  vi.clearAllMocks()
})

function searchHit(
  messageId: number,
  patch: Partial<SessionSearchResult> = {},
): SessionSearchResult {
  return {
    messageId,
    sessionId: "imported-session",
    sessionTitle: "Imported",
    agentId: "ha-main",
    messageRole: "user",
    contentSnippet: "matching original text",
    timestamp: "2026-09-24T00:00:00Z",
    relevanceRank: 0,
    isCron: false,
    parentSessionId: null,
    projectId: null,
    channelType: null,
    channelChatType: null,
    matchKind: "message",
    ...patch,
  }
}

function mockSearch(search: (params: { query: string; types: string[] }) => unknown) {
  mocks.call.mockImplementation(async (command: string, args) => {
    if (command === "get_sidebar_display_mode") return "compact"
    if (command === "list_sessions_cmd") return [[], 0]
    if (command === "search_sessions_cmd") return search(args)
    return null
  })
}

function openSearch() {
  fireEvent.click(screen.getByRole("button", { name: "chat.searchConversations" }))
  return screen.getByRole("combobox", { name: "chat.searchConversations" })
}

test("refreshes the open dialog when an in-flight Codex import replaces message IDs", async () => {
  let finishImport!: () => void
  const importing = new Promise<void>((resolve) => {
    finishImport = resolve
  })
  let currentHits = [searchHit(10)]
  mocks.call.mockImplementation(async (command: string) => {
    if (command === "get_sidebar_display_mode") return "compact"
    if (command === "list_sessions_cmd") return [[], 0]
    if (command === "search_sessions_cmd") return currentHits
    if (command === "import_local_codex_sessions_cmd") {
      await importing
      currentHits = [searchHit(42, { contentSnippet: "matching rewritten text" })]
      return { scanned: 5, created: 0, updated: 1, unchanged: 2, skipped: 1, failed: 1 }
    }
    return null
  })

  const { onSwitchSession } = renderSidebar()
  fireEvent.keyDown(screen.getByRole("button", { name: "chat.moreActions" }), { key: "Enter" })
  fireEvent.click(await screen.findByRole("menuitem", { name: "chat.codexImportAction" }))
  fireEvent.change(openSearch(), { target: { value: "matching" } })
  await screen.findByRole("option", { name: /matching original text/ })
  await act(async () => finishImport())
  expect(screen.queryByRole("option", { name: /matching original text/ })).toBeNull()
  fireEvent.click(await screen.findByRole("option", { name: /matching rewritten text/ }))
  expect(onSwitchSession).toHaveBeenCalledWith("imported-session", {
    targetMessageId: 42,
    highlightTerms: ["matching"],
  })
  expect(screen.queryByRole("dialog")).toBeNull()
  expect(mocks.t).toHaveBeenCalledWith("chat.codexImportSummary", {
    created: 0,
    updated: 1,
    skipped: 4,
  })
  expect(
    mocks.call.mock.calls.filter(([command]) => command === "search_sessions_cmd"),
  ).toHaveLength(2)
})

test("keeps browsing mounted and lets arrow keys select a recent chat without issuing a search", async () => {
  const search = vi.fn()
  mockSearch(search)
  const onNewChat = vi.fn()
  const onAddProject = vi.fn()
  const { onSwitchSession } = renderSidebar({
    agents: [{ id: "ha-main", name: "Hope" }],
    sessions: [
      disposableSession,
      { ...disposableSession, id: "private", title: "Private", incognito: true },
    ],
    onNewChatFromCurrentContext: onNewChat,
    onAddProject,
  })
  const filter = await screen.findByRole("button", { name: "chat.filterSubagent" })
  fireEvent.click(filter)
  expect(screen.queryByRole("combobox")).toBeNull()
  expect(screen.queryByRole("searchbox")).toBeNull()
  const input = openSearch()
  expect(input).toHaveFocus()
  expect(screen.getAllByRole("option")).toHaveLength(3)
  expect(screen.queryByText("Private")).toBeNull()
  fireEvent.keyDown(input, { key: "Enter", isComposing: true })
  expect(onNewChat).not.toHaveBeenCalled()
  fireEvent.keyDown(input, { key: "ArrowUp" })
  const recent = screen.getByRole("option", { name: /Disposable chat/ })
  expect(input).toHaveAttribute("aria-activedescendant", recent.id)
  fireEvent.keyDown(input, { key: "Enter" })
  expect(onSwitchSession).toHaveBeenCalledWith(disposableSession.id)
  expect(screen.queryByRole("dialog")).toBeNull()
  expect(screen.getByRole("button", { name: "chat.filterSubagent" })).toBe(filter)
  expect(search).not.toHaveBeenCalled()

  fireEvent.keyDown(openSearch(), { key: "n", metaKey: true })
  expect(onNewChat).toHaveBeenCalledOnce()
  fireEvent.keyDown(openSearch(), { key: "ArrowDown" })
  fireEvent.keyDown(screen.getByRole("combobox"), { key: "Enter" })
  expect(onAddProject).toHaveBeenCalledOnce()
})

test("opens from the shortcut without expanding a collapsed sidebar and clears state on Escape", async () => {
  const search = vi.fn()
  mockSearch(search)
  const onSidebarCollapsedChange = vi.fn()
  const { rerender } = renderSidebar({
    sidebarCollapsed: true,
    onSidebarCollapsedChange,
    searchFocusSignal: 0,
  })
  rerender({ searchFocusSignal: 1 })
  const input = await screen.findByRole("combobox")
  fireEvent.change(input, { target: { value: "discard me" } })
  fireEvent.keyDown(input, { key: "Escape", isComposing: true })
  expect(input).toHaveFocus()
  fireEvent.keyDown(input, { key: "Escape" })
  expect(screen.queryByRole("dialog")).toBeNull()
  rerender({ searchFocusSignal: 2 })
  expect(await screen.findByRole("combobox")).toHaveValue("")
  expect(search).not.toHaveBeenCalled()
  expect(onSidebarCollapsedChange).not.toHaveBeenCalled()
})

test("filters before the search limit, ignores outdated hits and opens title matches without a message jump", async () => {
  let release!: (hits: SessionSearchResult[]) => void
  const previous = new Promise<SessionSearchResult[]>((resolve) => {
    release = resolve
  })
  const search = vi.fn(({ query, types }: { query: string; types: string[] }) => {
    if (query === "old") return previous
    if (types.length > 1) return [searchHit(10)]
    return [
      searchHit(11, { channelType: "telegram", contentSnippet: "Body" }),
      searchHit(12, {
        matchKind: "title",
        channelType: "telegram",
        sessionId: "title",
        contentSnippet: "\u0002new\u0003 title",
      }),
    ]
  })
  mockSearch(search)
  const { onSwitchSession } = renderSidebar()
  const input = openSearch()
  fireEvent.change(input, { target: { value: "old" } })
  await waitFor(() => expect(search).toHaveBeenCalledOnce())
  fireEvent.change(input, { target: { value: " new " } })
  await screen.findByRole("option", { name: /matching original text/ })
  expect(search).toHaveBeenCalledWith({
    query: "new",
    limit: 200,
    types: ["regular", "subagent", "channel"],
  })
  await act(async () => release([searchHit(2, { contentSnippet: "stale" })]))
  expect(screen.queryByText("stale")).toBeNull()
  fireEvent.click(screen.getByRole("radio", { name: "chat.filterChannel" }))
  expect(screen.queryByRole("option")).toBeNull()
  fireEvent.keyDown(input, { key: "Enter" })
  expect(onSwitchSession).not.toHaveBeenCalled()
  expect((await screen.findByText("new")).tagName).toBe("MARK")
  expect(search).toHaveBeenLastCalledWith({ query: "new", limit: 200, types: ["channel"] })
  expect(screen.getAllByRole("option")[0]).toHaveAttribute("aria-selected", "true")
  fireEvent.keyDown(input, { key: "Enter" })
  expect(onSwitchSession).toHaveBeenCalledWith("title")
})

const disposableSession: SessionMeta = {
  id: "disposable",
  title: "Disposable chat",
  agentId: "ha-main",
  createdAt: "2026-12-10T00:00:00Z",
  updatedAt: "2026-12-10T00:00:00Z",
  messageCount: 1,
  unreadCount: 0,
  channelUnreadCount: 0,
  hasError: false,
  pendingInteractionCount: 0,
  isCron: false,
  incognito: false,
}

const project: ProjectMeta = {
  id: "project-id",
  name: "My project",
  createdAt: 0,
  updatedAt: 0,
  sortOrder: 0,
  archived: false,
  sessionCount: 1,
  unreadCount: 0,
}

const deleteLabel = "settings.conversationArchive.deletePermanently"

async function openDeleteDialog() {
  fireEvent.contextMenu(await screen.findByText("Disposable chat"))
  const menu = within(await screen.findByRole("menu"))
  const archiveItem = menu.getByRole("menuitem", { name: "chat.archiveSession" })
  const deleteItem = menu.getByRole("menuitem", { name: deleteLabel })
  expect(archiveItem.nextElementSibling).toBe(deleteItem)
  fireEvent.click(deleteItem)
  return within(await screen.findByRole("alertdialog"))
}

test.each(["recent", "pinned", "project"] as const)(
  "deletes a %s conversation after confirmation",
  async (location) => {
    const session: SessionMeta = {
      ...disposableSession,
      pinnedAt: location === "pinned" ? disposableSession.updatedAt : null,
      projectId: location === "project" ? project.id : null,
    }
    let deleted = false
    mocks.call.mockImplementation(
      async (command: string, args?: { pinned?: boolean; parentSession?: boolean }) => {
        if (command === "get_sidebar_display_mode") return "compact"
        if (command === "list_sessions_cmd") {
          const include =
            !deleted &&
            !args?.parentSession &&
            !session.projectId &&
            args?.pinned === Boolean(session.pinnedAt)
          return include ? [[session], 1] : [[], 0]
        }
        if (command === "list_project_sessions_cmd") return deleted ? [[], 0] : [[session], 1]
        if (command === "delete_session_cmd") deleted = true
        return null
      },
    )

    const { onSessionDeleted, onArchiveSession, rerender } = renderSidebar({
      projects: location === "project" ? [project] : [],
    })
    if (location === "project") fireEvent.click(await screen.findByText(project.name))
    const dialog = await openDeleteDialog()
    expect(mocks.t).toHaveBeenCalledWith("settings.conversationArchive.deleteWarning", {
      title: session.title,
    })
    expect(deleted).toBe(false)
    fireEvent.click(dialog.getByRole("button", { name: deleteLabel }))

    await waitFor(() => expect(onSessionDeleted).toHaveBeenCalledWith(session.id))
    expect(mocks.call).toHaveBeenCalledWith("delete_session_cmd", { sessionId: session.id })
    expect(onArchiveSession).not.toHaveBeenCalled()
    if (location === "project") {
      rerender({ projects: [{ ...project, sessionCount: 0 }] })
    }
    await waitFor(() => expect(screen.queryByText("Disposable chat")).toBeNull())
  },
)

test("cancels safely and allows a failed deletion to be retried", async () => {
  let rejectDelete!: (error: Error) => void
  const request = new Promise<void>((_resolve, reject) => {
    rejectDelete = reject
  })
  const deleteSession = vi.fn().mockReturnValueOnce(request).mockResolvedValueOnce(undefined)
  mocks.call.mockImplementation(
    async (command: string, args?: { pinned?: boolean; parentSession?: boolean }) => {
      if (command === "get_sidebar_display_mode") return "compact"
      if (command === "list_sessions_cmd") {
        return args?.pinned || args?.parentSession ? [[], 0] : [[disposableSession], 1]
      }
      if (command === "delete_session_cmd") return deleteSession()
      return null
    },
  )
  const { onSessionDeleted } = renderSidebar()
  let dialog = await openDeleteDialog()
  const cancel = dialog.getByRole("button", { name: "common.cancel" })
  expect(cancel).toHaveFocus()
  fireEvent.click(cancel)
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
  expect(deleteSession).not.toHaveBeenCalled()

  dialog = await openDeleteDialog()
  fireEvent.click(dialog.getByRole("button", { name: deleteLabel }))
  expect(dialog.getByRole("button", { name: deleteLabel })).toBeDisabled()
  expect(onSessionDeleted).not.toHaveBeenCalled()
  await act(async () => rejectDelete(new Error("Deletion rejected")))
  expect(mocks.toast.error).toHaveBeenCalledWith("settings.conversationArchive.deleteFailed", {
    description: disposableSession.title,
  })
  expect(onSessionDeleted).not.toHaveBeenCalled()

  fireEvent.click(dialog.getByRole("button", { name: deleteLabel }))
  await waitFor(() => expect(onSessionDeleted).toHaveBeenCalledWith(disposableSession.id))
  expect(deleteSession).toHaveBeenCalledTimes(2)
})

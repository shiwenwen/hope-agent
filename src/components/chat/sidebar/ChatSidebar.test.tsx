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

test("refreshes active search hits after Codex re-import replaces message IDs", async () => {
  const hit = (messageId: number): SessionSearchResult => ({
    messageId,
    sessionId: "imported-session",
    sessionTitle: "Imported",
    agentId: "ha-main",
    messageRole: "user",
    contentSnippet: messageId === 10 ? "matching original text" : "matching rewritten text",
    timestamp: "2026-09-24T00:00:00Z",
    relevanceRank: 0,
    isCron: false,
    parentSessionId: null,
    projectId: null,
    channelType: null,
    channelChatType: null,
    matchKind: "message",
  })
  let currentHits = [hit(10)]
  mocks.call.mockImplementation(async (command: string) => {
    if (command === "get_sidebar_display_mode") return "compact"
    if (command === "list_sessions_cmd") return [[], 0]
    if (command === "search_sessions_cmd") return currentHits
    if (command === "import_local_codex_sessions_cmd") {
      currentHits = [hit(42)]
      return { scanned: 5, created: 0, updated: 1, unchanged: 2, skipped: 1, failed: 1 }
    }
    return null
  })

  const { onSwitchSession } = renderSidebar()
  fireEvent.change(screen.getByRole("searchbox", { name: "chat.searchPlaceholder" }), {
    target: { value: "matching" },
  })
  fireEvent.click(await screen.findByRole("button", { name: /matching original text/ }))
  expect(onSwitchSession.mock.lastCall?.[1]).toMatchObject({ targetMessageId: 10 })

  fireEvent.click(screen.getByRole("button", { name: "chat.codexImportAction" }))
  fireEvent.click(await screen.findByRole("button", { name: /matching rewritten text/ }))
  expect(onSwitchSession.mock.lastCall?.[1]).toMatchObject({ targetMessageId: 42 })
  expect(mocks.t).toHaveBeenCalledWith("chat.codexImportSummary", {
    created: 0,
    updated: 1,
    skipped: 4,
  })
  expect(mocks.call.mock.calls.filter(([command]) => command === "search_sessions_cmd")).toHaveLength(2)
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

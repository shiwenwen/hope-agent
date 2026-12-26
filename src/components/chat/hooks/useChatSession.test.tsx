// @vitest-environment jsdom

import { act, cleanup, renderHook, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest"
import type { AvailableModel, ChatRuntimeDefaults, SessionMessage, SessionMeta } from "@/types/chat"
import { DEFAULT_AGENT_ID } from "@/types/tools"
import { useChatSession } from "./useChatSession"

const mocks = vi.hoisted(() => ({
  transport: { call: vi.fn(), listen: vi.fn(() => vi.fn()) },
  t: (key: string) => key,
}))

vi.mock("@/lib/transport-provider", () => ({ getTransport: () => mocks.transport }))
vi.mock("@/lib/logger", () => ({ logger: { error: vi.fn(), warn: vi.fn() } }))
vi.mock("@/lib/notifications", () => ({ notify: vi.fn() }))
vi.mock("react-i18next", async (importOriginal) => ({
  ...(await importOriginal<typeof import("react-i18next")>()),
  useTranslation: () => ({ t: mocks.t }),
}))

const enabledModel = { providerId: "enabled-provider", modelId: "enabled-model" }
const disabledModel = { providerId: "disabled-provider", modelId: "disabled-model" }
const runtimeDefaults: ChatRuntimeDefaults = {
  model: enabledModel,
  preferredModel: null,
  preferredModelAvailable: true,
  temperature: null,
  reasoningEffort: "medium",
}

function setup(overrides: Partial<Parameters<typeof useChatSession>[0]> = {}) {
  const setActiveModel = vi.fn()
  const applyModelForDisplay = vi.fn()
  const options = {
    availableModels: [
      {
        ...enabledModel,
        providerName: "Enabled provider",
        apiType: "openai_chat",
        modelName: "Enabled model",
        inputTypes: ["text"],
        contextWindow: 128_000,
        maxTokens: 8_192,
        reasoning: false,
      } satisfies AvailableModel,
    ],
    setActiveModel,
    applyModelForDisplay,
    globalActiveModelRef: { current: disabledModel },
    activeSessionReadable: false,
    activeSessionReadableRef: { current: false },
  }
  return {
    ...renderHook(() => useChatSession({ ...options, ...overrides })),
    setActiveModel,
    applyModelForDisplay,
  }
}

describe("new chat model selection", () => {
  beforeEach(() => {
    mocks.transport.call.mockReset()
    mocks.transport.call.mockImplementation(async (command: string) => {
      if (command === "list_sessions_cmd") return [[], 0]
      if (command === "regular_unread_total_cmd") return 0
      if (command === "list_agents") return [{ id: DEFAULT_AGENT_ID, name: "Main" }]
      if (command === "get_default_agent_id") return DEFAULT_AGENT_ID
      if (command === "get_agent_config") return { model: { primary: null } }
      if (command === "get_chat_runtime_defaults") return runtimeDefaults
      return null
    })
  })

  afterEach(() => {
    cleanup()
    vi.clearAllMocks()
  })

  test("repeated new chats use the resolved enabled model instead of the disabled global default", async () => {
    const { result, setActiveModel, applyModelForDisplay } = setup()
    await waitFor(() => expect(result.current.agents).toHaveLength(1))

    for (let i = 0; i < 2; i++) {
      await act(async () => result.current.handleNewChat(DEFAULT_AGENT_ID))
    }

    expect(applyModelForDisplay.mock.calls).toEqual([
      ["enabled-provider::enabled-model"],
      ["enabled-provider::enabled-model"],
    ])
    expect(setActiveModel).not.toHaveBeenCalledWith(disabledModel)
    expect(mocks.transport.call).toHaveBeenCalledWith("get_chat_runtime_defaults", {
      agentId: DEFAULT_AGENT_ID,
    })
  })

  test("clears the previous selection when no model is available", async () => {
    const { result, setActiveModel, applyModelForDisplay } = setup()
    await waitFor(() => expect(result.current.agents).toHaveLength(1))
    const original = mocks.transport.call.getMockImplementation()!
    mocks.transport.call.mockImplementation(async (command: string) =>
      command === "get_chat_runtime_defaults"
        ? { ...runtimeDefaults, model: null }
        : original(command),
    )

    await act(async () => result.current.handleNewChat(DEFAULT_AGENT_ID))

    expect(setActiveModel).toHaveBeenLastCalledWith(null)
    expect(applyModelForDisplay).not.toHaveBeenCalled()
  })

  test("ignores a delayed model result from a previous new chat", async () => {
    const { result, applyModelForDisplay } = setup()
    await waitFor(() => expect(result.current.agents).toHaveLength(1))
    let resolvePrevious!: (defaults: ChatRuntimeDefaults) => void
    const previous = new Promise<ChatRuntimeDefaults>((resolve) => {
      resolvePrevious = resolve
    })
    const original = mocks.transport.call.getMockImplementation()!
    mocks.transport.call.mockImplementation(
      async (command: string, args?: { agentId?: string }) => {
        if (command === "get_chat_runtime_defaults" && args?.agentId === "previous-agent") {
          return previous
        }
        return original(command)
      },
    )

    let previousChat!: Promise<void>
    await act(async () => {
      previousChat = result.current.handleNewChat("previous-agent")
    })
    await act(async () => result.current.handleNewChat(DEFAULT_AGENT_ID))
    await act(async () => {
      resolvePrevious({ ...runtimeDefaults, model: disabledModel })
      await previousChat
    })

    expect(applyModelForDisplay.mock.calls).toEqual([["enabled-provider::enabled-model"]])
  })
})

describe("personal assistant read receipts", () => {
  afterEach(() => {
    cleanup()
    vi.clearAllMocks()
  })

  test("an unseen remote reply waits for the visible tail and a successful receipt", async () => {
    const home = { id: "home", kind: "personal_assistant", agentId: DEFAULT_AGENT_ID }
    const row = (id: number) => ({
      id,
      sessionId: home.id,
      role: "assistant",
      content: `Message ${id}`,
      timestamp: "2026-01-01T00:00:00Z",
    })
    let rows = [row(1)]
    const receipts: number[] = []
    let acknowledge!: () => void
    mocks.transport.call
      .mockReset()
      .mockImplementation(async (command: string, args?: { throughMessageId: number }) => {
        if (command === "list_sessions_cmd") return [[home], 1]
        if (command === "get_session_cmd") return home
        if (command === "regular_unread_total_cmd") return 0
        if (command === "list_agents") return [{ id: DEFAULT_AGENT_ID, name: "Main" }]
        if (command === "load_session_messages_latest_cmd") return [rows, rows.length, false]
        if (command === "get_agent_config") return { model: { primary: null } }
        if (command === "mark_session_read_cmd") {
          receipts.push(args!.throughMessageId)
          return new Promise<void>((done) => {
            acknowledge = done
          })
        }
        return null
      })
    const options = {
      activeSessionReadable: false,
      activeSessionReadableRef: { current: false },
      assistantLatestUnreadId: 1,
      onAssistantRead: vi.fn(),
    }
    const { result, rerender } = setup(options)
    await waitFor(() => expect(result.current.sessions).toHaveLength(1))
    await act(async () => {
      await result.current.handleSwitchSession(home.id)
    })
    rows = [row(1), row(2)]
    options.assistantLatestUnreadId = 2
    rerender()
    expect(result.current.messages.map((msg) => msg.dbId)).toEqual([1])
    expect(receipts).toEqual([])
    options.activeSessionReadable = true
    options.activeSessionReadableRef.current = true
    rerender()
    await waitFor(() => expect(result.current.messages.map((msg) => msg.dbId)).toEqual([1, 2]))
    await waitFor(() => expect(receipts).toContain(2))
    expect(options.onAssistantRead).not.toHaveBeenCalled()
    rows.push(row(3))
    await act(async () => acknowledge())
    expect(options.onAssistantRead).toHaveBeenCalledTimes(1)
    expect(receipts).not.toContain(3)
  })
})

describe("imported conversation refresh", () => {
  afterEach(() => {
    cleanup()
    vi.clearAllMocks()
  })

  test("replaces rewritten message IDs and resets pagination after re-import", async () => {
    const importedSession = {
      id: "codex-session",
      agentId: DEFAULT_AGENT_ID,
      title: "Codex history",
      origin: { kind: "codex", id: "codex-1", label: "Codex" },
      createdAt: "2026-01-01T00:00:00Z",
      updatedAt: "2026-01-01T00:00:00Z",
      messageCount: 1,
      unreadCount: 0,
      channelUnreadCount: 0,
      hasError: false,
      pendingInteractionCount: 0,
      isCron: false,
      incognito: false,
    } as SessionMeta
    const otherSession = {
      ...importedSession,
      id: "ordinary-session",
      origin: null,
    }
    let rows: SessionMessage[] = [
      {
        id: 1,
        sessionId: importedSession.id,
        role: "user",
        content: "Old text",
        timestamp: "2026-01-01T00:00:00Z",
      },
    ]
    let hasMore = true
    let sessionPage = [importedSession, otherSession]
    mocks.transport.call.mockReset()
    mocks.transport.call.mockImplementation(
      async (command: string, args?: { sessionId?: string }) => {
        if (command === "list_sessions_cmd") return [sessionPage, 2]
        if (command === "get_session_cmd") return importedSession
        if (command === "regular_unread_total_cmd") return 0
        if (command === "list_agents") return [{ id: DEFAULT_AGENT_ID, name: "Main" }]
        if (command === "load_session_messages_latest_cmd") {
          return args?.sessionId === importedSession.id
            ? [rows, rows.length, hasMore]
            : [[], 0, false]
        }
        if (command === "get_agent_config") return { model: { primary: null } }
        return null
      },
    )
    const { result } = setup()
    await waitFor(() => expect(result.current.sessions).toHaveLength(2))
    await act(async () => {
      expect(await result.current.handleSwitchSession(importedSession.id)).toBe(true)
    })
    expect(result.current.messages.map((message) => message.content)).toEqual(["Old text"])
    expect(result.current.hasMore).toBe(true)

    rows = [
      {
        id: 42,
        sessionId: importedSession.id,
        role: "user",
        content: "New text",
        timestamp: "2026-01-02T00:00:00Z",
      },
    ]
    hasMore = false
    await act(async () => result.current.refreshImportedSessions())

    expect(result.current.messages.map((message) => message.content)).toEqual(["New text"])
    expect(
      result.current.sessionCacheRef.current
        .get(importedSession.id)
        ?.map((message) => message.dbId),
    ).toEqual([42])
    expect(result.current.hasMoreRef.current.get(importedSession.id)).toBe(false)
    expect(result.current.oldestDbIdRef.current.get(importedSession.id)).toBe(42)

    await act(async () => {
      await result.current.handleSwitchSession(otherSession.id)
      await result.current.handleSwitchSession(importedSession.id)
    })
    expect(result.current.messages.map((message) => message.dbId)).toEqual([42])

    await act(async () => result.current.handleSwitchSession(otherSession.id))
    sessionPage = [otherSession]
    await act(async () => result.current.reloadSessions())
    expect(result.current.sessions.map((session) => session.id)).toEqual([otherSession.id])
    expect(result.current.sessionCacheRef.current.has(importedSession.id)).toBe(true)

    rows = [
      {
        id: 84,
        sessionId: importedSession.id,
        role: "user",
        content: "Newest text",
        timestamp: "2026-01-03T00:00:00Z",
      },
    ]
    await act(async () => result.current.refreshImportedSessions())
    expect(result.current.sessionCacheRef.current.has(importedSession.id)).toBe(false)
    await act(async () => {
      expect(await result.current.handleSwitchSession(importedSession.id)).toBe(true)
    })
    expect(result.current.messages.map((message) => message.dbId)).toEqual([84])
  })
})

describe("removing a conversation from the active view", () => {
  afterEach(() => {
    cleanup()
    vi.clearAllMocks()
  })

  test("drops the active transcript and ignores older messages that arrive after deletion", async () => {
    const removedSession: SessionMeta = {
      id: "removed-session",
      title: "Disposable chat",
      agentId: DEFAULT_AGENT_ID,
      createdAt: "2026-12-10T00:00:00Z",
      updatedAt: "2026-12-10T00:00:00Z",
      messageCount: 2,
      unreadCount: 0,
      channelUnreadCount: 0,
      hasError: false,
      pendingInteractionCount: 0,
      isCron: false,
      incognito: false,
    }
    const keepSession = { ...removedSession, id: "keep-session", title: "Keep this chat" }
    const message: SessionMessage = {
      id: 2,
      sessionId: removedSession.id,
      role: "user",
      content: "Latest message",
      timestamp: removedSession.updatedAt,
    }
    let deleted = false
    let resolveOlder!: (page: [SessionMessage[], boolean]) => void
    const olderPage = new Promise<[SessionMessage[], boolean]>((resolve) => {
      resolveOlder = resolve
    })
    mocks.transport.call.mockReset().mockImplementation(async (command: string) => {
      if (command === "list_sessions_cmd") {
        return deleted ? [[keepSession], 1] : [[removedSession, keepSession], 2]
      }
      if (command === "load_session_messages_latest_cmd") return [[message], 1, true]
      if (command === "load_session_messages_before_cmd") return olderPage
      if (command === "regular_unread_total_cmd") return 0
      if (command === "list_agents") return [{ id: DEFAULT_AGENT_ID, name: "Main" }]
      if (command === "get_agent_config") return { model: { primary: null } }
      return null
    })

    const { result } = setup()
    await waitFor(() => expect(result.current.sessions).toHaveLength(2))
    await act(async () => result.current.handleSwitchSession(removedSession.id))
    expect(result.current.messages.map((item) => item.content)).toEqual([message.content])
    let paginating!: Promise<void>
    act(() => {
      paginating = result.current.handleLoadMore()
    })
    expect(result.current.loadingMore).toBe(true)

    deleted = true
    await act(async () => result.current.removeSessionFromView(removedSession.id))
    await act(async () => {
      resolveOlder([[{ ...message, id: 1, content: "Stale history" }], false])
      await paginating
    })

    expect(result.current.currentSessionId).toBeNull()
    expect(result.current.currentSessionIdRef.current).toBeNull()
    expect(result.current.messages).toEqual([])
    expect(result.current.sessionCacheRef.current.has(removedSession.id)).toBe(false)
    expect(result.current.hasMore).toBe(false)
    expect(result.current.sessions.map((session) => session.id)).toEqual([keepSession.id])
  })
})

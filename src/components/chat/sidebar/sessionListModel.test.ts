import { describe, expect, it } from "vitest"

import type { SessionMeta, SessionSearchResult } from "@/types/chat"
import {
  filterGlobalSessionSearchResults,
  filterSessionsForSidebarTab,
  GLOBAL_SESSION_SEARCH_TYPES,
  recentSearchSessions,
  sidebarSessionPageArgs,
} from "./sessionListModel"

function session(id: string, patch: Partial<SessionMeta> = {}): SessionMeta {
  return {
    id,
    title: id,
    agentId: "agent-a",
    createdAt: "2026-07-12T00:00:00Z",
    updatedAt: "2026-07-12T00:00:00Z",
    messageCount: 1,
    unreadCount: 0,
    channelUnreadCount: 0,
    hasError: false,
    pendingInteractionCount: 0,
    isCron: false,
    incognito: false,
    ...patch,
  }
}

function searchResult(
  sessionId: string,
  patch: Partial<SessionSearchResult> = {},
): SessionSearchResult {
  return {
    messageId: 1,
    sessionId,
    sessionTitle: sessionId,
    agentId: "agent-a",
    messageRole: "assistant",
    contentSnippet: sessionId,
    timestamp: "2026-07-12T00:00:00Z",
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

describe("sidebar session list model", () => {
  it("limits recent suggestions to searchable history and applies scope before the cutoff", () => {
    const sessions = [
      session("private", { incognito: true }),
      session("archived", { archivedAt: "2026-07-10" }),
      session("task", { isCron: true }),
      session("side", { kind: "side" }),
      session("assistant", { kind: "personal_assistant" }),
      session("knowledge", { kind: "knowledge" }),
      session("project", { projectId: "a" }),
      session("child", { parentSessionId: "parent" }),
      session("im", {
        channelInfo: { channelId: "telegram", accountId: "a", chatId: "b", chatType: "dm" },
        updatedAt: "2026-07-13T00:00:00Z",
      }),
    ]
    expect(recentSearchSessions(sessions, "all").map((s) => s.id)).toEqual([
      "im",
      "project",
      "child",
    ])
    expect(recentSearchSessions(sessions, "regular").map((s) => s.id)).toEqual(["project"])
    expect(recentSearchSessions(sessions, "channel").map((s) => s.id)).toEqual(["im"])
    const many = [...Array.from({ length: 12 }, (_, i) => session(String(i))), ...sessions]
    expect(recentSearchSessions(many, "all")).toHaveLength(10)
    expect(recentSearchSessions(many, "subagent").map((s) => s.id)).toEqual(["child"])
  })

  const sessions = [
    session("regular"),
    session("channel", {
      channelInfo: {
        channelId: "telegram",
        accountId: "account",
        chatId: "chat",
        chatType: "direct",
      },
    }),
    session("project", { projectId: "project-a" }),
    session("subagent", { parentSessionId: "parent" }),
    session("project-subagent", { projectId: "project-a", parentSessionId: "parent" }),
    session("pinned", { pinnedAt: "2026-07-12T01:00:00Z" }),
    session("cron", { isCron: true }),
    session("other-agent", { agentId: "agent-b" }),
  ]

  it("keeps the conversation tab limited to unassigned user and channel chats", () => {
    expect(filterSessionsForSidebarTab(sessions, "session").map((item) => item.id)).toEqual([
      "regular",
      "channel",
      "other-agent",
    ])
  })

  it("keeps the subagent tab limited to unassigned subagent chats", () => {
    expect(filterSessionsForSidebarTab(sessions, "subagent").map((item) => item.id)).toEqual([
      "subagent",
    ])
  })

  it("applies the agent filter to the same rows used by rendering and unread counts", () => {
    expect(
      filterSessionsForSidebarTab(sessions, "session", "agent-b").map((item) => item.id),
    ).toEqual(["other-agent"])
  })

  it("pushes project, parent, and agent filters into the paginated query", () => {
    expect(sidebarSessionPageArgs("session", "agent-b", 50, 50, "active")).toEqual({
      unassigned: true,
      parentSession: false,
      agentId: "agent-b",
      limit: 50,
      offset: 50,
      activeSessionId: "active",
      pinned: false,
    })
    expect(sidebarSessionPageArgs("subagent", null, 0, 50)).toEqual({
      unassigned: true,
      parentSession: true,
      agentId: undefined,
      limit: 50,
      offset: 0,
      activeSessionId: undefined,
      pinned: false,
    })
  })

  it("keeps global search broad across project, channel, and subagent results", () => {
    const results = [
      searchResult("regular"),
      searchResult("project", { projectId: "project-a" }),
      searchResult("channel", { channelType: "telegram" }),
      searchResult("subagent", { parentSessionId: "parent" }),
      searchResult("cron", { isCron: true }),
    ]

    expect(filterGlobalSessionSearchResults(results).map((item) => item.sessionId)).toEqual([
      "regular",
      "project",
      "channel",
      "subagent",
    ])
    expect(GLOBAL_SESSION_SEARCH_TYPES).toEqual(["regular", "subagent", "channel"])
  })
})

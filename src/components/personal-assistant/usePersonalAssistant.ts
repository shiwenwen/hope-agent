import { useCallback, useEffect, useRef, useState } from "react"
import { getTransportRevision, useTransport, useTransportRevision } from "@/lib/transport-provider"
import { TRANSPORT_EVENT_RESYNC_REQUIRED } from "@/lib/transport"
import type { AskUserQuestionGroup } from "@/components/chat/ask-user/AskUserQuestionBlock"
import type { SessionMeta } from "@/types/chat"

export interface AssistantProfile {
  name: string
  avatar: string | null
}

export interface AssistantRequest {
  id: string
  sourceTurnId: string
  sourceMessageId: number
  itemKey: string
  targetSessionId: string
  targetTitle?: string | null
  pendingInteractionCount?: number | null
  instruction: string
  status:
    | "queued"
    | "running"
    | "cancellation_requested"
    | "completed"
    | "interrupted"
    | "cancelled"
    | "failed"
  turnId?: string | null
  resultMessageId?: number | null
  resultPreview?: string | null
  error?: string | null
  createdAt: string
  updatedAt: string
}

export interface AssistantItem {
  id: string
  requestId: string
  targetSessionId: string
  instruction: string
  state: "open" | "waiting" | "done" | "stopped"
  reason: string | null
  revision: number
  turnsUsed: number
  toolsUsed: number
  activeSeconds: number
  turnLimit: number
  toolLimit: number
  activeSecondsLimit: number
  updatedAt: string
  expiresAt: number
  completionCriteria?: string
  waitingFor?: string
  nextCheck?: {
    dueAt: number
    instruction: string
    checkVersion?: string
    sourceOptions?: AssistantCheckSource[]
    linkedSourceId?: string
  }
  lastCheck?: { queuedAt: number; trigger?: "scheduled" | "manual" | "fileChange" }
  pendingQuestion?: AskUserQuestionGroup
  reportStyle?: { defaultStyle: AssistantReportStyle; overrideStyle: AssistantReportStyle }
}

export type AssistantReportStyle = "default" | "concise" | "detailed"

export interface AssistantItemReportStyleChange {
  itemRevision: number
  expectedOverride: AssistantReportStyle
  overrideStyle: AssistantReportStyle
}

export interface AssistantCheckSource {
  id: string
  revision: number
  relativePath: string
}

export type AssistantCheckTime =
  | { kind: "now" }
  | { kind: "at"; dueAt: number }
  | { kind: "onSourceChange"; sourceId: string; sourceRevision: number }
  | { kind: "clearSource" }

export interface AssistantCheckChange {
  itemRevision: number
  checkVersion: string
  when: AssistantCheckTime
}

export interface AssistantUpdate {
  id: string
  itemId: string
  targetSessionId?: string
  kind: string
  summary: string
  summaryCode?: string | null
  resultMessageId: number | null
  createdAt: string
  viewedAt: string | null
}

export interface AssistantWatch {
  sessionId: string
  goalId: string
  objective: string
  state: string
  needsAttention: boolean
  reason?: "blocked" | "awaiting_acceptance" | null
  eventId?: number | null
}

export function requestNeedsResponse(request: AssistantRequest): boolean {
  return (
    (request.status === "running" || request.status === "cancellation_requested") &&
    (request.pendingInteractionCount ?? 0) > 0
  )
}

export function itemNeedsResponse(item: AssistantItem) {
  return (
    item.state === "waiting" &&
    item.reason !== "external_dependency" &&
    item.reason !== "background_work"
  )
}

// A question remains actionable after its originating execution ends. The
// request, item and unread notice can all refer to that same decision.
export function assistantAttentionCounts({
  items,
  requests,
  watches,
  updates,
}: Pick<PersonalAssistantState, "items" | "requests" | "watches" | "updates">) {
  const pending = new Set(requests.filter(requestNeedsResponse).map((request) => request.id))
  const represented = new Set<string>()
  for (const item of items) {
    if (itemNeedsResponse(item)) pending.add(item.requestId)
    if (pending.has(item.requestId)) represented.add(item.id)
  }
  const actionable = pending.size + watches.filter((watch) => watch.needsAttention).length
  const unread = updates.filter((update) => !update.viewedAt && !represented.has(update.itemId))
  return { actionable, total: actionable + unread.length }
}

const emptyData = {
  requests: [] as AssistantRequest[],
  watches: [] as AssistantWatch[],
  items: [] as AssistantItem[],
  updates: [] as AssistantUpdate[],
  profile: null as AssistantProfile | null,
}

export function usePersonalAssistant() {
  const transport = useTransport()
  const revision = useTransportRevision()
  const [data, setData] = useState({ ...emptyData, revision, authorized: false })
  const [error, setError] = useState<string | null>(null)
  const [loading, setLoading] = useState(false)
  const requestVersion = useRef(0)
  const enabled = useRef(true)
  const failed = useRef(false)
  const runningTargets = useRef(new Set<string>())
  const watchedGoals = useRef<Map<string, string> | null>(null)

  const refresh = useCallback(async () => {
    const version = ++requestVersion.current
    enabled.current = true
    setLoading(true)
    const current = () => version === requestVersion.current && revision === getTransportRevision()
    try {
      const [requests, watches, profile, items, updates] = await Promise.all([
        transport.call<AssistantRequest[]>("list_personal_assistant_requests"),
        transport.call<AssistantWatch[]>("personal_assistant_inbox"),
        transport.call<AssistantProfile>("get_personal_assistant_profile"),
        transport.call<AssistantItem[]>("list_personal_assistant_items"),
        transport.call<AssistantUpdate[]>("list_personal_assistant_updates"),
      ])
      if (!current()) return
      failed.current = false
      runningTargets.current = new Set(
        requests
          .filter(
            (request) =>
              request.status === "running" || request.status === "cancellation_requested",
          )
          .map((request) => request.targetSessionId),
      )
      watchedGoals.current = new Map(watches.map((watch) => [watch.goalId, watch.sessionId]))
      setData({ requests, watches, profile, items, updates, revision, authorized: true })
      setError(null)
    } catch (cause) {
      if (!current()) return
      failed.current = true
      runningTargets.current.clear()
      watchedGoals.current = null
      setData({ ...emptyData, revision, authorized: false })
      setError(String(cause))
    } finally {
      if (current()) setLoading(false)
    }
  }, [transport, revision])

  useEffect(() => {
    requestVersion.current++
    setData({ ...emptyData, revision, authorized: false })
    setError(null)
    setLoading(false)
    failed.current = false
    runningTargets.current.clear()
    watchedGoals.current = null
    let eventTimer: ReturnType<typeof setTimeout> | undefined
    const onChange = () => {
      if (enabled.current && !failed.current && document.visibilityState === "visible")
        void refresh()
    }
    const onVerify = () => {
      if (enabled.current && document.visibilityState === "visible") void refresh()
    }
    const scheduleRefresh = () => {
      if (eventTimer !== undefined) return
      eventTimer = setTimeout(() => {
        eventTimer = undefined
        onChange()
      }, 200)
    }
    const onGoalChange = (payload: unknown) => {
      // Goal mutations update the inbox projection in SQL. Their own events
      // invalidate it even when no assistant request is currently running.
      const goal = payload as { id?: unknown; goalId?: unknown; sessionId?: unknown } | null
      const goalId = goal?.goalId ?? goal?.id
      const watched = watchedGoals.current
      if (
        watched &&
        !(typeof goalId === "string" && watched.has(goalId)) &&
        !(typeof goal?.sessionId === "string" && [...watched.values()].includes(goal.sessionId))
      )
        return
      scheduleRefresh()
    }
    const offChange = transport.listen("personal_assistant:changed", onChange)
    const offSourceChange = transport.listen("personal_assistant:research_changed", scheduleRefresh)
    const offResync = transport.listen(TRANSPORT_EVENT_RESYNC_REQUIRED, onVerify)
    const offGoalUpdated = transport.listen("goal:updated", onGoalChange)
    const offGoalEvent = transport.listen("goal:event", onGoalChange)
    const offGoalCreated = transport.listen("goal:created", onGoalChange)
    const offInteraction = transport.listen("session_pending_interactions_changed", (payload) => {
      const sessionId = (payload as { sessionId?: string } | null)?.sessionId
      if (
        runningTargets.current.size === 0 ||
        (sessionId && !runningTargets.current.has(sessionId))
      )
        return
      scheduleRefresh()
    })
    document.addEventListener("visibilitychange", onVerify)
    if (enabled.current) void refresh()
    return () => {
      // This is a request generation, deliberately advanced at teardown.
      // eslint-disable-next-line react-hooks/exhaustive-deps
      requestVersion.current++
      offChange()
      offSourceChange()
      offResync()
      offGoalUpdated()
      offGoalEvent()
      offGoalCreated()
      offInteraction()
      clearTimeout(eventTimer)
      document.removeEventListener("visibilitychange", onVerify)
    }
  }, [transport, revision, refresh])

  const open = useCallback(async () => {
    const home = await transport.call<SessionMeta>("ensure_personal_assistant_home")
    if (revision !== getTransportRevision()) return null
    if (home.kind !== "personal_assistant") throw new Error("Invalid personal assistant session")
    void refresh()
    return home
  }, [transport, revision, refresh])

  const watchGoal = useCallback(
    async (sessionId: string, goalId: string, watching: boolean) => {
      await transport.call(watching ? "unwatch_personal_goal" : "watch_personal_goal", {
        sessionId,
        goalId,
      })
      if (revision === getTransportRevision()) await refresh()
    },
    [transport, revision, refresh],
  )

  const cancel = useCallback(
    async (id: string) => {
      await transport.call<AssistantRequest>("cancel_personal_assistant_request", { id })
      if (revision === getTransportRevision()) await refresh()
    },
    [transport, revision, refresh],
  )

  const itemAction = useCallback(
    async (action: "stop" | "continue" | "view", id: string) => {
      if (revision !== getTransportRevision()) throw new Error("Assistant connection changed")
      const command =
        action === "view"
          ? "view_personal_assistant_update"
          : action === "stop"
            ? "stop_personal_assistant_item"
            : "continue_personal_assistant_item"
      await transport.call(command, { id })
      if (revision === getTransportRevision()) await refresh()
    },
    [transport, revision, refresh],
  )

  const rescheduleCheck = useCallback(
    async (id: string, change: AssistantCheckChange) => {
      if (revision !== getTransportRevision()) throw new Error("Assistant connection changed")
      try {
        await transport.call("reschedule_personal_assistant_check", { id, change })
      } finally {
        // A second client or the coordinator may have got here first. Never retry a stale edit.
        if (revision === getTransportRevision()) await refresh()
      }
      if (revision !== getTransportRevision()) throw new Error("Assistant connection changed")
    },
    [transport, revision, refresh],
  )

  const saveItemReportStyle = useCallback(
    async (id: string, change: AssistantItemReportStyleChange) => {
      if (revision !== getTransportRevision()) throw new Error("Assistant connection changed")
      try {
        await transport.call("update_personal_assistant_item_report_style", { id, change })
      } finally {
        if (revision === getTransportRevision()) await refresh()
      }
      if (revision !== getTransportRevision()) throw new Error("Assistant connection changed")
    },
    [transport, revision, refresh],
  )

  const getResultLocation = useCallback(
    async (id: string) => {
      if (revision !== getTransportRevision()) return null
      const updates = await transport.call<AssistantUpdate[]>("list_personal_assistant_updates")
      if (revision !== getTransportRevision()) return null
      const result = updates.find((update) => update.id === id)
      if (result?.kind !== "result" || !result.targetSessionId || result.resultMessageId == null)
        return null
      return { sessionId: result.targetSessionId, messageId: result.resultMessageId }
    },
    [transport, revision],
  )

  const saveProfile = useCallback(
    async (profile: AssistantProfile) => {
      if (revision !== getTransportRevision()) throw new Error("Assistant connection changed")
      const saved = await transport.call<AssistantProfile>("update_personal_assistant_profile", {
        profile,
      })
      if (revision !== getTransportRevision()) return null
      await refresh()
      return saved
    },
    [transport, revision, refresh],
  )

  return {
    ...(data.revision === revision ? data : { ...emptyData, authorized: false }),
    error,
    loading,
    refresh,
    open,
    watchGoal,
    cancel,
    saveProfile,
    itemAction,
    rescheduleCheck,
    saveItemReportStyle,
    getResultLocation,
  }
}

export type PersonalAssistantState = ReturnType<typeof usePersonalAssistant>

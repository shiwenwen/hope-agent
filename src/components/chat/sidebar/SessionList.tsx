import { useMemo } from "react"
import { getTransport } from "@/lib/transport-provider"
import { logger } from "@/lib/logger"
import { useTranslation } from "react-i18next"
import { cn } from "@/lib/utils"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuTrigger,
} from "@/components/ui/context-menu"
import { MessageSquare, Loader2 } from "lucide-react"
import type { SessionMeta, AgentSummaryForSidebar, UnreadSessionTarget } from "@/types/chat"
import type { ProjectMeta } from "@/types/project"
import type { SessionFilterType, SidebarDisplayMode } from "./types"
import SessionItem from "./SessionItem"

interface SessionListProps {
  sessions: SessionMeta[]
  sessionsByFilter: Record<SessionFilterType, SessionMeta[]>
  filteredSessions: SessionMeta[]
  sessionFilter: SessionFilterType
  setSessionFilter: (filter: SessionFilterType) => void
  selectedAgentId: string | null
  currentSessionId: string | null
  readableSessionId: string | null
  loadingSessionIds: Set<string>
  sessionsLoading?: boolean
  totalUnreadCount: number
  loadingMoreSessions?: boolean
  onSwitchSession: (
    sessionId: string,
    opts?: { targetMessageId?: number; highlightTerms?: string[] },
  ) => void
  onArchiveClick: (sessionId: string, e: React.MouseEvent) => void
  onRequestDelete: (session: SessionMeta) => void
  onMarkAllRead?: () => void
  // Rename props
  renamingSessionId: string | null
  renameValue: string
  renameInputRef: React.RefObject<HTMLInputElement | null>
  onStartRename: (sessionId: string, currentTitle: string) => void
  onRenameValueChange: (value: string) => void
  onCommitRename: () => void
  onCancelRename: () => void
  // Helpers
  getAgentInfo: (agentId: string) => AgentSummaryForSidebar | undefined
  formatRelativeTime: (dateStr: string) => string
  // Projects — drives the per-session "Move to project" submenu
  projects?: ProjectMeta[]
  onMoveToProject?: (sessionId: string, projectId: string | null) => void
  onToggleSessionPinned?: (session: SessionMeta, pinned: boolean) => void
  displayMode: SidebarDisplayMode
  /** Number of visible 32px sticky section headers above the filter tabs. */
  stickyHeaderCount?: number
  unreadFocusTarget?: (UnreadSessionTarget & { signal: number }) | null
}

export default function SessionList({
  sessions,
  sessionsByFilter,
  filteredSessions,
  sessionFilter,
  setSessionFilter,
  selectedAgentId,
  currentSessionId,
  readableSessionId,
  loadingSessionIds,
  sessionsLoading = false,
  totalUnreadCount,
  loadingMoreSessions,
  onSwitchSession,
  onArchiveClick,
  onRequestDelete,
  onMarkAllRead,
  renamingSessionId,
  renameValue,
  renameInputRef,
  onStartRename,
  onRenameValueChange,
  onCommitRename,
  onCancelRename,
  getAgentInfo,
  formatRelativeTime,
  projects = [],
  onMoveToProject,
  onToggleSessionPinned,
  displayMode,
  stickyHeaderCount = 0,
  unreadFocusTarget,
}: SessionListProps) {
  const { t } = useTranslation()

  const showInitialSessionLoading =
    sessionsLoading && sessions.length === 0 && filteredSessions.length === 0
  const sessionContext = useMemo(() => {
    const byId = new Map(sessions.map((session) => [session.id, session]))
    for (const session of [...sessionsByFilter.session, ...sessionsByFilter.subagent]) {
      byId.set(session.id, session)
    }
    return [...byId.values()]
  }, [sessions, sessionsByFilter])

  return (
    <>
      <div
        className={cn(
          "sticky z-20 flex items-center gap-0.5 px-3 py-1.5 border-b border-border/40 bg-surface-panel overflow-x-auto scrollbar-none",
          stickyHeaderCount === 0
            ? "top-0"
            : stickyHeaderCount === 1
              ? "top-8"
              : stickyHeaderCount === 2
                ? "top-16"
                : "top-24",
        )}
      >
        {(["session", "subagent"] as const).map((filter) => {
          const label = {
            session: t("chat.filterSessions"),
            subagent: t("chat.filterSubagent"),
          }[filter]

          const isActive = sessionFilter === filter
          const handleMarkAllRead = async () => {
            if (filter !== "session") return
            try {
              await getTransport().call("mark_all_sessions_read_cmd")
              onMarkAllRead?.()
            } catch (err) {
              logger.error(
                "chat",
                "ChatSidebar::markSessionsRead",
                "Failed to mark all regular sessions as read",
                err,
              )
            }
          }

          return (
            <ContextMenu key={filter}>
              <ContextMenuTrigger asChild>
                <button
                  className={cn(
                    "relative px-2 py-1 text-[11px] rounded-md whitespace-nowrap",
                    isActive
                      ? "text-foreground font-semibold"
                      : "text-muted-foreground hover:text-foreground/70",
                  )}
                  onClick={() => setSessionFilter(filter)}
                >
                  {label}
                  {isActive && (
                    <span className="absolute bottom-0 left-1/2 -translate-x-1/2 w-3/5 h-[2px] rounded-full bg-primary" />
                  )}
                </button>
              </ContextMenuTrigger>
              <ContextMenuContent variant="floating">
                <ContextMenuItem
                  onClick={handleMarkAllRead}
                  disabled={filter !== "session" || totalUnreadCount === 0}
                >
                  {t("chat.markAllRead")}
                </ContextMenuItem>
              </ContextMenuContent>
            </ContextMenu>
          )
        })}
      </div>

      <div
        key={`sessions-${sessionFilter}-${selectedAgentId ?? "all"}`}
        className={cn("p-2", displayMode === "compact" ? "space-y-1" : "space-y-0.5")}
      >
        {showInitialSessionLoading ? (
          <div className="flex justify-center py-8">
            <Loader2 className="h-4 w-4 animate-spin text-muted-foreground" />
          </div>
        ) : filteredSessions.length === 0 ? (
          <div className="text-center py-8">
            <MessageSquare className="h-8 w-8 text-muted-foreground/20 mx-auto mb-2" />
            <p className="text-xs text-muted-foreground/60">
              {selectedAgentId !== null
                ? t("chat.noMatchingSessions")
                : t("chat.startConversation")}
            </p>
          </div>
        ) : (
          filteredSessions.map((session) => {
            const agent = getAgentInfo(session.agentId)
            const isActive = session.id === currentSessionId
            const isLoading = loadingSessionIds.has(session.id)
            return (
              <SessionItem
                key={session.id}
                session={session}
                sessions={sessionContext}
                agent={agent}
                showSubagentBadge={sessionFilter !== "subagent"}
                projects={projects}
                isActive={isActive}
                isReadable={session.id === readableSessionId}
                isLoading={isLoading}
                renamingSessionId={renamingSessionId}
                renameValue={renameValue}
                renameInputRef={renameInputRef}
                onSwitchSession={onSwitchSession}
                onArchiveClick={onArchiveClick}
                onRequestDelete={onRequestDelete}
                onStartRename={onStartRename}
                onRenameValueChange={onRenameValueChange}
                onCommitRename={onCommitRename}
                onCancelRename={onCancelRename}
                onMarkAllRead={onMarkAllRead}
                onMoveToProject={onMoveToProject}
                onTogglePinned={onToggleSessionPinned}
                getAgentInfo={getAgentInfo}
                formatRelativeTime={formatRelativeTime}
                displayMode={displayMode}
                revealSignal={
                  unreadFocusTarget?.sessionId === session.id ? unreadFocusTarget.signal : undefined
                }
              />
            )
          })
        )}
        {loadingMoreSessions && (
          <div className="flex justify-center py-3">
            <Loader2 className="h-4 w-4 animate-spin text-muted-foreground" />
          </div>
        )}
      </div>
    </>
  )
}

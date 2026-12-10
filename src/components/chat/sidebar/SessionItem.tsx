import { useCallback, useEffect, useRef, useState } from "react"
import { getTransport } from "@/lib/transport-provider"
import { logger } from "@/lib/logger"
import { useTranslation } from "react-i18next"
import { cn } from "@/lib/utils"
import { desktopUnreadCount, channelUnreadCount } from "@/lib/unread"
import { IconTip, Tooltip, TooltipTrigger } from "@/components/ui/tooltip"
import { Input } from "@/components/ui/input"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger,
} from "@/components/ui/context-menu"
import {
  Bot,
  Archive,
  Loader2,
  Timer,
  Pencil,
  Network,
  CheckCheck,
  BellRing,
  FolderInput,
  FolderMinus,
  Check,
  Ghost,
  CircleAlert,
  Download,
  FileDown,
  Pin,
  PinOff,
  Trash2,
} from "lucide-react"
import { ExportSessionDialog } from "@/components/chat/export/ExportSessionDialog"
import type { SessionMeta, AgentSummaryForSidebar } from "@/types/chat"
import type { ProjectMeta } from "@/types/project"
import ChannelIcon from "@/components/common/ChannelIcon"
import { INCOGNITO_BADGE_ICON_CLASSES } from "@/components/chat/input/incognitoStyles"
import PendingCountdownRing from "./PendingCountdownRing"
import SessionHoverCard from "./SessionHoverCard"
import { useSessionHoverCard } from "./useSessionHoverCard"
import type { SidebarDisplayMode } from "./types"

interface SessionItemProps {
  session: SessionMeta
  sessions: SessionMeta[]
  agent: AgentSummaryForSidebar | undefined
  /** Hide the redundant child-session type badge in the dedicated sub-agent tab. */
  showSubagentBadge?: boolean
  /** Projects visible in the sidebar — used by the "Move to project" submenu. */
  projects?: ProjectMeta[]
  isActive: boolean
  isReadable: boolean
  isLoading: boolean
  renamingSessionId: string | null
  renameValue: string
  renameInputRef: React.RefObject<HTMLInputElement | null>
  onSwitchSession: (sessionId: string, opts?: { targetMessageId?: number }) => void
  onArchiveClick: (sessionId: string, e: React.MouseEvent) => void
  onRequestDelete: (session: SessionMeta) => void
  onStartRename: (sessionId: string, currentTitle: string) => void
  onRenameValueChange: (value: string) => void
  onCommitRename: () => void
  onCancelRename: () => void
  onMarkAllRead?: () => void
  onTogglePinned?: (session: SessionMeta, pinned: boolean) => void
  /**
   * Move this session to a project (or remove from current project when
   * `projectId` is `null`). Only rendered when this callback is provided.
   */
  onMoveToProject?: (sessionId: string, projectId: string | null) => void
  getAgentInfo: (agentId: string) => AgentSummaryForSidebar | undefined
  formatRelativeTime: (dateStr: string) => string
  displayMode: SidebarDisplayMode
  /** Monotonic signal that reveals and briefly highlights this row. */
  revealSignal?: number
}

export default function SessionItem({
  session,
  sessions,
  agent,
  showSubagentBadge = true,
  projects = [],
  isActive,
  isReadable,
  isLoading,
  renamingSessionId,
  renameValue,
  renameInputRef,
  onSwitchSession,
  onArchiveClick,
  onRequestDelete,
  onStartRename,
  onRenameValueChange,
  onCommitRename,
  onCancelRename,
  onMarkAllRead,
  onTogglePinned,
  onMoveToProject,
  getAgentInfo,
  formatRelativeTime,
  displayMode,
  revealSignal,
}: SessionItemProps) {
  const { t } = useTranslation()
  const [exportOpen, setExportOpen] = useState(false)
  const [revealHighlight, setRevealHighlight] = useState(false)
  const rowRef = useRef<HTMLDivElement>(null)
  // The rename input and delete dialog set their own initial focus. Keep the
  // closing menu from taking it back when either opens.
  const skipMenuFocusRestoreRef = useRef(false)
  const isCompact = displayMode === "compact"
  const isScheduledSession = session.isCron || session.origin?.kind === "cron"
  const scheduledSessionLabel = session.origin
    ? t("chat.scheduledOrigin", { name: session.origin.label })
    : t("chat.cronTrigger")

  const pendingInteractionCount = session.pendingInteractionCount ?? 0
  const hasPending = !isActive && !session.channelInfo && pendingInteractionCount > 0
  // Countdown ring next to the badge — only when a pending interaction has a
  // timeout configured; timeout-free pendings keep the plain badge.
  const pendingCountdown = hasPending ? (session.pendingCountdown ?? null) : null
  // Both counts share the single-source rules in `@/lib/unread`. Passing the
  // session's own id as the active id when `isActive` makes them read as 0 for
  // the open session (so the badges and the "mark as read" menu agree without a
  // separate `!isActive` gate). They're mutually exclusive — a session is
  // either channel-attached (sky IM badge) or not (red desktop badge).
  const activeId = isReadable ? session.id : null
  const displayUnreadCount = desktopUnreadCount(session, activeId)
  const displayChannelUnreadCount = channelUnreadCount(session, activeId)
  const channelLabel = session.channelInfo
    ? `${session.channelInfo.channelId} · ${session.channelInfo.senderName || session.channelInfo.chatId}`
    : null
  const hoverCard = useSessionHoverCard(renamingSessionId !== session.id)
  const project = hoverCard.open
    ? projects.find((candidate) => candidate.id === session.projectId)
    : undefined
  const parentSession = hoverCard.open
    ? sessions.find((candidate) => candidate.id === session.parentSessionId)
    : undefined
  const parentAgent = parentSession ? getAgentInfo(parentSession.agentId) : undefined

  useEffect(() => {
    if (!revealSignal) return
    const frame = window.requestAnimationFrame(() => {
      rowRef.current?.scrollIntoView({
        block: "center",
        behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth",
      })
      setRevealHighlight(true)
    })
    const timer = window.setTimeout(() => setRevealHighlight(false), 1600)
    return () => {
      window.cancelAnimationFrame(frame)
      window.clearTimeout(timer)
    }
  }, [revealSignal])

  const handleMarkAsRead = useCallback(async () => {
    if (displayUnreadCount === 0 && displayChannelUnreadCount === 0) return
    try {
      await getTransport().call("mark_session_read_cmd", {
        sessionId: session.id,
      })
      if (onMarkAllRead) onMarkAllRead()
    } catch (err) {
      logger.error("chat", "ChatSidebar::markSessionRead", "Failed to mark session as read", err)
    }
  }, [session.id, displayUnreadCount, displayChannelUnreadCount, onMarkAllRead])

  return (
    <ContextMenu
      onOpenChange={(open) => {
        if (open) hoverCard.close()
      }}
    >
      <Tooltip
        open={hoverCard.open}
        onOpenChange={(open) => {
          if (!open) hoverCard.close()
        }}
      >
        <ContextMenuTrigger asChild>
          <TooltipTrigger asChild>
            <div
          {...hoverCard.triggerProps}
          ref={rowRef}
          data-session-id={session.id}
          role="button"
          tabIndex={0}
          className={cn(
            "relative flex items-center gap-2.5 w-full px-2.5 py-2 rounded-lg text-left group cursor-pointer",
            isCompact && "gap-1.5 px-2 py-[7px] rounded-md",
            revealHighlight && "bg-destructive/10",
            isActive
              ? "bg-secondary"
              : hasPending
                ? "bg-amber-500/10 hover:bg-amber-500/15 border-l-2 border-l-amber-500 pl-[8px]"
                : "hover:bg-secondary/40",
          )}
          onClick={() => {
            hoverCard.close()
            onSwitchSession(session.id)
          }}
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              hoverCard.close()
              return
            }
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault()
              hoverCard.close()
              onSwitchSession(session.id)
            }
          }}
        >
          {/* Agent avatar (small) — with loading spinner overlay + unread dot */}
          {!isCompact && (
            <div className="relative shrink-0">
              <div className="w-7 h-7 rounded-full bg-primary/10 flex items-center justify-center text-primary text-[10px] overflow-hidden">
                {isLoading ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin text-primary" />
                ) : agent?.avatar ? (
                  <img
                    src={getTransport().resolveAssetUrl(agent.avatar) ?? agent.avatar}
                    className="w-full h-full object-cover"
                    alt=""
                  />
                ) : agent?.emoji ? (
                  <span>{agent.emoji}</span>
                ) : (
                  <Bot className="h-3.5 w-3.5" />
                )}
              </div>
              {displayUnreadCount > 0 && (
                <span
                  aria-hidden="true"
                  className="absolute -right-0.5 -top-0.5 z-10 h-2 w-2 rounded-full border border-background bg-destructive pointer-events-none"
                />
              )}
              {displayChannelUnreadCount > 0 && (
                <span
                  aria-hidden="true"
                  className="absolute -right-0.5 -top-0.5 z-10 h-2 w-2 rounded-full border border-background bg-sky-500 pointer-events-none"
                />
              )}
              {hasPending && (
                <IconTip label={t("chat.pendingInteractionHint")}>
                  <span
                    className="absolute -bottom-1 -left-1.5 z-10 min-w-[16px] h-[16px] px-0.5 rounded-full text-white text-[9px] font-bold flex items-center justify-center border border-background leading-none animate-pulse cursor-pointer"
                    style={{
                      background: "linear-gradient(135deg, #fbbf24 0%, #f59e0b 50%, #d97706 100%)",
                      boxShadow:
                        "0 2px 6px rgba(217, 119, 6, 0.5), inset 0 1px 1px rgba(255, 255, 255, 0.3)",
                    }}
                  >
                    {pendingInteractionCount > 99 ? "99+" : pendingInteractionCount}
                  </span>
                </IconTip>
              )}
            </div>
          )}

          {/* Title + meta */}
          <div
            className={cn(
              "flex-1 min-w-0",
              !isCompact &&
                (onTogglePinned && !session.incognito
                  ? "group-hover:pr-10"
                  : !session.incognito
                    ? "group-hover:pr-5"
                    : undefined),
            )}
          >
            <div
              className={cn(
                "text-[13px] font-medium text-foreground truncate flex items-center gap-1",
                isCompact && "text-[12.5px] leading-5",
              )}
            >
              {isCompact && isLoading && (
                <Loader2 className="h-3 w-3 shrink-0 animate-spin text-primary" />
              )}
              {showSubagentBadge &&
                session.parentSessionId &&
                (() => {
                  const parentSession = sessions.find((s) => s.id === session.parentSessionId)
                  const parentAgent = parentSession
                    ? getAgentInfo(parentSession.agentId)
                    : undefined
                  return (
                    <IconTip
                      label={t("chat.subagentFrom", {
                        agent: parentAgent?.name || parentSession?.agentId || "unknown",
                      })}
                    >
                      <span className="inline-flex items-center justify-center shrink-0 w-4 h-4 rounded bg-purple-500/15 text-purple-500">
                        <Network className="w-2.5 h-2.5" />
                      </span>
                    </IconTip>
                  )
                })()}
              {!isCompact && session.channelInfo && channelLabel && (
                <IconTip label={channelLabel}>
                  <span className="inline-flex items-center justify-center shrink-0 w-4 h-4 rounded bg-blue-500/15 text-blue-500">
                    <ChannelIcon
                      channelId={session.channelInfo.channelId}
                      className="w-2.5 h-2.5"
                    />
                  </span>
                </IconTip>
              )}
              {session.incognito && (
                <IconTip label={t("chat.incognito")}>
                  <span className={INCOGNITO_BADGE_ICON_CLASSES}>
                    <Ghost className="w-2.5 h-2.5" strokeWidth={1.75} />
                  </span>
                </IconTip>
              )}
              {session.origin?.kind === "codex" && (
                <IconTip label="Codex">
                  <span className="inline-flex h-4 w-4 shrink-0 items-center justify-center rounded bg-primary/10 text-primary">
                    <FileDown className="h-2.5 w-2.5" />
                  </span>
                </IconTip>
              )}
              {!isActive && session.hasError && (
                <IconTip label={t("chat.sessionFailed")}>
                  <span className="inline-flex items-center justify-center shrink-0 w-4 h-4 rounded bg-red-500/15 text-red-500">
                    <CircleAlert className="w-2.5 h-2.5" />
                  </span>
                </IconTip>
              )}
              {session.pinnedAt && (
                <IconTip label={t("chat.pinSession")}>
                  <span className="inline-flex items-center justify-center shrink-0 w-4 h-4 rounded bg-primary/10 text-primary">
                    <Pin className="w-2.5 h-2.5" />
                  </span>
                </IconTip>
              )}
              {renamingSessionId === session.id ? (
                <Input
                  ref={renameInputRef}
                  surface="embedded"
                  className="h-auto w-auto min-w-0 flex-1 border-b border-primary px-0 py-0 text-[13px] font-medium"
                  value={renameValue}
                  onChange={(e) => onRenameValueChange(e.target.value)}
                  onBlur={onCommitRename}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault()
                      onCommitRename()
                    } else if (e.key === "Escape") {
                      e.preventDefault()
                      onCancelRename()
                    }
                  }}
                  onClick={(e) => e.stopPropagation()}
                  placeholder={t("chat.renameSessionPlaceholder")}
                />
              ) : (
                <span className={cn("truncate", isCompact && "min-w-0 flex-1")}>
                  {session.title || t("chat.newChat")}
                </span>
              )}
              {isCompact && renamingSessionId !== session.id && (
                <span
                  className={cn(
                    "ml-auto flex shrink-0 items-center justify-end gap-1 pl-2",
                    onTogglePinned && !session.incognito
                      ? "group-hover:pr-10"
                      : "group-hover:pr-5",
                  )}
                >
                  {displayUnreadCount > 0 && (
                    <span
                      aria-hidden="true"
                      className="inline-flex h-2 w-2 rounded-full bg-destructive"
                    />
                  )}
                  {displayChannelUnreadCount > 0 && (
                    <span
                      aria-hidden="true"
                      className="inline-flex h-2 w-2 rounded-full bg-sky-500"
                    />
                  )}
                  {pendingCountdown && (
                    <PendingCountdownRing
                      key={`${pendingCountdown.deadlineAtMs}:${pendingCountdown.serverNowMs}`}
                      countdown={pendingCountdown}
                    />
                  )}
                  {hasPending && (
                    <IconTip
                      label={t("chat.pendingInteractionInline", {
                        count: pendingInteractionCount,
                      })}
                    >
                      <span className="inline-flex h-[15px] min-w-[15px] items-center justify-center rounded-full bg-amber-500 px-1 text-[9px] font-bold leading-none text-white tabular-nums animate-pulse">
                        {pendingInteractionCount > 99 ? "99+" : pendingInteractionCount}
                      </span>
                    </IconTip>
                  )}
                  {!isLoading && !hasPending && (
                    <>
                      {session.channelInfo && channelLabel && (
                        <IconTip label={channelLabel}>
                          <span className="inline-flex h-3 w-3 shrink-0 items-center justify-center text-blue-500/70 group-hover:hidden">
                            <ChannelIcon
                              channelId={session.channelInfo.channelId}
                              className="h-2.5 w-2.5"
                            />
                          </span>
                        </IconTip>
                      )}
                      <span className="text-right text-[10px] font-normal text-muted-foreground/60 group-hover:hidden">
                        {formatRelativeTime(session.updatedAt)}
                      </span>
                    </>
                  )}
                  {isScheduledSession && (
                    <IconTip label={scheduledSessionLabel}>
                      <span className="inline-flex h-3 w-3 shrink-0 items-center justify-center text-orange-500/80 group-hover:hidden">
                        <Timer className="h-2.5 w-2.5" />
                      </span>
                    </IconTip>
                  )}
                </span>
              )}
              {displayUnreadCount > 0 && <span className="sr-only">{t("chat.unreadStatus")}</span>}
              {displayChannelUnreadCount > 0 && (
                <span className="sr-only">{t("chat.channelUnreadStatus")}</span>
              )}
            </div>
            {!isCompact && (
              <div className="flex min-w-0 items-center gap-1 text-[11px] text-muted-foreground">
                <span className="min-w-0 truncate">
                  {isLoading ? (
                    <>
                      {agent?.name || session.agentId}
                      <span className="mx-1">·</span>
                      <span className="animate-pulse text-primary">{t("chat.thinking")}</span>
                    </>
                  ) : hasPending ? (
                    <span className="flex items-center gap-1 font-medium text-amber-500">
                      {pendingCountdown ? (
                        <PendingCountdownRing
                          key={`${pendingCountdown.deadlineAtMs}:${pendingCountdown.serverNowMs}`}
                          countdown={pendingCountdown}
                        />
                      ) : (
                        <BellRing className="h-3 w-3 shrink-0" />
                      )}
                      <span className="truncate">
                        {t("chat.pendingInteractionInline", {
                          count: pendingInteractionCount,
                        })}
                      </span>
                    </span>
                  ) : (
                    <>
                      {agent?.name || session.agentId}
                      <span className="mx-1">·</span>
                      {formatRelativeTime(session.updatedAt)}
                    </>
                  )}
                </span>
                {isScheduledSession && (
                  <IconTip label={scheduledSessionLabel}>
                    <span className="inline-flex h-3 w-3 shrink-0 items-center justify-center text-orange-500/80">
                      <Timer className="h-2.5 w-2.5" />
                    </span>
                  </IconTip>
                )}
              </div>
            )}
          </div>

          {onTogglePinned && !session.incognito && (
            <IconTip label={session.pinnedAt ? t("chat.unpinSession") : t("chat.pinSession")}>
              <button
                className={cn(
                  "absolute right-7 top-1/2 hidden shrink-0 -translate-y-1/2 p-0.5 transition-colors group-hover:block",
                  isCompact
                    ? "text-muted-foreground/50 hover:!text-foreground"
                    : "text-muted-foreground/40 hover:!text-foreground",
                )}
                onClick={(e) => {
                  e.stopPropagation()
                  hoverCard.close()
                  onTogglePinned(session, !session.pinnedAt)
                }}
                aria-label={session.pinnedAt ? t("chat.unpinSession") : t("chat.pinSession")}
              >
                {session.pinnedAt ? (
                  <PinOff className="h-3.5 w-3.5" />
                ) : (
                  <Pin className="h-3.5 w-3.5" />
                )}
              </button>
            </IconTip>
          )}

          {/* Incognito conversations intentionally cannot be retained. */}
          {!session.incognito && (
            <IconTip label={t("chat.archiveSession")}>
              <button
                className={cn(
                  "absolute right-2 top-1/2 hidden shrink-0 -translate-y-1/2 p-0.5 transition-colors group-hover:block",
                  isCompact
                    ? "text-muted-foreground/50 hover:!text-foreground"
                    : "text-muted-foreground/40 hover:!text-foreground",
                )}
                onClick={(e) => onArchiveClick(session.id, e)}
                aria-label={t("chat.archiveSession")}
              >
                <Archive className="h-3.5 w-3.5" />
              </button>
            </IconTip>
          )}
            </div>
          </TooltipTrigger>
        </ContextMenuTrigger>
        {hoverCard.open && (
          <SessionHoverCard
            session={session}
            agent={agent}
            parentSession={parentSession}
            parentAgent={parentAgent}
            project={project}
            formatRelativeTime={formatRelativeTime}
          />
        )}
      </Tooltip>
      <ContextMenuContent
        variant="floating"
        onCloseAutoFocus={(e) => {
          if (skipMenuFocusRestoreRef.current) {
            e.preventDefault()
            skipMenuFocusRestoreRef.current = false
          }
        }}
      >
        {onTogglePinned && (
          <ContextMenuItem onClick={() => onTogglePinned(session, !session.pinnedAt)}>
            {session.pinnedAt ? (
              <PinOff className="h-4 w-4 mr-2" />
            ) : (
              <Pin className="h-4 w-4 mr-2" />
            )}
            {session.pinnedAt ? t("chat.unpinSession") : t("chat.pinSession")}
          </ContextMenuItem>
        )}
        <ContextMenuItem
          onClick={() => {
            skipMenuFocusRestoreRef.current = true
            onStartRename(session.id, session.title || t("chat.newChat") || "New Chat")
          }}
        >
          <Pencil className="h-4 w-4 mr-2" />
          {t("chat.renameSession")}
        </ContextMenuItem>
        <ContextMenuItem
          onClick={handleMarkAsRead}
          disabled={displayUnreadCount === 0 && displayChannelUnreadCount === 0}
        >
          <CheckCheck className="h-4 w-4 mr-2" />
          {t("chat.markAsRead")}
        </ContextMenuItem>
        <ContextMenuItem onClick={() => setExportOpen(true)}>
          <Download className="h-4 w-4 mr-2" />
          {t("chat.exportSession.menuItem")}
        </ContextMenuItem>
        {/* Project binding — only when a mover is wired AND this session is
            a regular chat (not a sub-agent / cron / channel session, which
            shouldn't be arbitrarily relocated). Channel sessions are filtered
            here because their lifecycle is tied to the IM conversation. */}
        {onMoveToProject &&
          session.origin?.kind !== "codex" &&
          !session.channelInfo &&
          !session.parentSessionId &&
          !session.isCron && (
            <>
              <ContextMenuSeparator />
              <ContextMenuSub>
                <ContextMenuSubTrigger>
                  <FolderInput className="h-4 w-4 mr-2" />
                  {t("project.moveToProject")}
                </ContextMenuSubTrigger>
                <ContextMenuSubContent>
                  {projects.filter((p) => !p.archived).length === 0 ? (
                  <ContextMenuItem disabled>{t("project.noProjects")}</ContextMenuItem>
                  ) : (
                    projects
                      .filter((p) => !p.archived)
                      .map((p) => (
                        <ContextMenuItem
                          key={p.id}
                          disabled={session.projectId === p.id}
                          onClick={() => onMoveToProject(session.id, p.id)}
                        >
                          {session.projectId === p.id ? (
                            <Check className="h-3.5 w-3.5 mr-2 text-primary" />
                          ) : null}
                          <span className="truncate">{p.name}</span>
                        </ContextMenuItem>
                      ))
                  )}
                  {session.projectId && (
                    <>
                      <ContextMenuSeparator />
                    <ContextMenuItem onClick={() => onMoveToProject(session.id, null)}>
                        <FolderMinus className="h-4 w-4 mr-2" />
                        {t("project.removeFromProject")}
                      </ContextMenuItem>
                    </>
                  )}
                </ContextMenuSubContent>
              </ContextMenuSub>
            </>
          )}
        {!session.incognito && (
          <>
            <ContextMenuSeparator />
            <ContextMenuItem onClick={(e) => onArchiveClick(session.id, e)}>
              <Archive className="h-4 w-4 mr-2" />
              {t("chat.archiveSession")}
            </ContextMenuItem>
            <ContextMenuItem
              className="text-destructive focus:text-destructive"
              onSelect={() => {
                skipMenuFocusRestoreRef.current = true
                onRequestDelete(session)
              }}
            >
              <Trash2 className="h-4 w-4 mr-2" />
              {t("settings.conversationArchive.deletePermanently")}
            </ContextMenuItem>
          </>
        )}
      </ContextMenuContent>
      {exportOpen && (
        <ExportSessionDialog
          open={exportOpen}
          onOpenChange={setExportOpen}
          sessionId={session.id}
          sessionTitle={session.title ?? null}
        />
      )}
    </ContextMenu>
  )
}

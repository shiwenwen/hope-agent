import { useState, useRef, useEffect, useCallback } from "react"
import { flushSync } from "react-dom"
import { useTranslation } from "react-i18next"
import { toast } from "sonner"
import { DeleteConversationDialog } from "@/components/chat/DeleteConversationDialog"
import { IconTip } from "@/components/ui/tooltip"
import { FloatingMenu } from "@/components/ui/floating-menu"
import { ResizeHandleGlow } from "@/components/ui/resize-handle-glow"
import { SearchInput } from "@/components/ui/search-input"
import { cn } from "@/lib/utils"
import {
  Bot,
  FileDown,
  ListCollapse,
  Loader2,
  MessageSquarePlus,
  PanelLeft,
  Rows3,
  Search,
  X,
} from "lucide-react"
import { getTransport } from "@/lib/transport-provider"
import { logger } from "@/lib/logger"
import type {
  CodexImportReport,
  SessionMeta,
  SessionSearchResult,
  UnreadSessionTarget,
} from "@/types/chat"
import {
  CHAT_SIDEBAR_MAX_WIDTH,
  CHAT_SIDEBAR_MIN_WIDTH,
  DEFAULT_SIDEBAR_DISPLAY_MODE,
  type ChatSidebarProps,
  type SidebarDisplayMode,
  type SessionFilterType,
  normalizeSidebarDisplayMode,
} from "./types"
import { sortSessionSearchResults } from "../chatUtils"
import { SEARCH_LIMIT } from "../hooks/constants"
import AgentSection from "./AgentSection"
import SessionList from "./SessionList"
import PinnedSection from "./PinnedSection"
import ProjectSection from "../project/ProjectSection"
import { GLOBAL_SESSION_SEARCH_TYPES } from "./sessionListModel"
import { useSidebarSessionPagination } from "./useSidebarSessionPagination"

const AGENTS_EXPANDED_STORAGE_KEY = "hope.chatSidebarAgentsExpanded"
const PROJECTS_EXPANDED_STORAGE_KEY = "hope.chatSidebarProjectsExpanded"

function readStoredBoolean(key: string, fallback: boolean): boolean {
  try {
    if (typeof window === "undefined") return fallback
    const raw = window.localStorage.getItem(key)
    if (raw === null) return fallback
    return raw === "true"
  } catch {
    return fallback
  }
}

function writeStoredBoolean(key: string, value: boolean) {
  try {
    window.localStorage.setItem(key, String(value))
  } catch {
    // localStorage may be unavailable in restricted browser modes.
  }
}

export default function ChatSidebar({
  sessions,
  agents,
  projects = [],
  projectsLoading = false,
  currentSessionId,
  readableSessionId,
  loadingSessionIds,
  sessionsLoading = false,
  totalUnreadCount,
  panelWidth,
  renderedWidth,
  sidebarCollapsed,
  onPanelWidthChange,
  onSidebarCollapsedChange,
  onSwitchSession,
  onNewChat,
  onImportComplete,
  onArchiveSession,
  onSessionDeleted,
  onEditAgent,
  onToggleSessionPinned,
  onReorderAgents,
  onReorderProjects,
  onMarkAllRead,
  onRenameSession,
  onOpenProjectSettings,
  onAddProject,
  onNewChatInProject,
  onArchiveProject,
  onMoveSessionToProject,
  searchFocusSignal,
  unreadFocusSignal,
}: ChatSidebarProps) {
  const { t } = useTranslation()
  const [agentsExpanded, setAgentsExpandedState] = useState(() =>
    readStoredBoolean(AGENTS_EXPANDED_STORAGE_KEY, false),
  )
  const [projectsExpanded, setProjectsExpandedState] = useState(() =>
    readStoredBoolean(PROJECTS_EXPANDED_STORAGE_KEY, true),
  )
  const layoutWidth = renderedWidth ?? panelWidth
  const [showNewChatMenu, setShowNewChatMenu] = useState(false)
  const [importingCodex, setImportingCodex] = useState(false)
  const newChatMenuRef = useRef<HTMLDivElement>(null)
  const [sidebarDisplayMode, setSidebarDisplayMode] = useState<SidebarDisplayMode>(
    DEFAULT_SIDEBAR_DISPLAY_MODE,
  )
  const [sidebarDisplayModeReady, setSidebarDisplayModeReady] = useState(false)

  const setAgentsExpanded = useCallback((expanded: boolean) => {
    setAgentsExpandedState(expanded)
    writeStoredBoolean(AGENTS_EXPANDED_STORAGE_KEY, expanded)
  }, [])

  const setProjectsExpanded = useCallback((expanded: boolean) => {
    setProjectsExpandedState(expanded)
    writeStoredBoolean(PROJECTS_EXPANDED_STORAGE_KEY, expanded)
  }, [])

  // Inline rename state
  const [renamingSessionId, setRenamingSessionId] = useState<string | null>(null)
  const [renameValue, setRenameValue] = useState("")
  const renameInputRef = useRef<HTMLInputElement>(null)
  const [deleteTarget, setDeleteTarget] = useState<SessionMeta | null>(null)

  const startRename = useCallback((sessionId: string, currentTitle: string) => {
    setRenamingSessionId(sessionId)
    setRenameValue(currentTitle)
    // Focus input after render
    setTimeout(() => renameInputRef.current?.focus(), 0)
  }, [])

  const commitRename = useCallback(() => {
    if (renamingSessionId && renameValue.trim() && onRenameSession) {
      onRenameSession(renamingSessionId, renameValue.trim())
    }
    setRenamingSessionId(null)
    setRenameValue("")
  }, [renamingSessionId, renameValue, onRenameSession])

  const cancelRename = useCallback(() => {
    setRenamingSessionId(null)
    setRenameValue("")
  }, [])

  // Session type filter
  const [sessionFilter, setSessionFilter] = useState<SessionFilterType>("session")

  // Agent filter state (single-select)
  const [selectedAgentId, setSelectedAgentId] = useState<string | null>(null)

  // ── History search ─────────────────────────────────────────────
  const [searchQuery, setSearchQuery] = useState("")
  const [searchResults, setSearchResults] = useState<SessionSearchResult[] | null>(null)
  const [searchRevision, setSearchRevision] = useState(0)
  const [searching, setSearching] = useState(false)
  const [unreadRevealTarget, setUnreadRevealTarget] = useState<
    (UnreadSessionTarget & { signal: number }) | null
  >(null)
  const searchInputRef = useRef<HTMLInputElement>(null)
  const searchTruncated = (searchResults?.length ?? 0) >= SEARCH_LIMIT
  const isHistorySearching = searchQuery.trim().length > 0

  useEffect(() => {
    if (searchFocusSignal === undefined || searchFocusSignal === 0) return
    onSidebarCollapsedChange(false)
  }, [searchFocusSignal, onSidebarCollapsedChange])

  useEffect(() => {
    if (searchFocusSignal === undefined || searchFocusSignal === 0 || sidebarCollapsed) return
    const frame = window.requestAnimationFrame(() => {
      const input = searchInputRef.current
      if (!input) return
      input.focus({ preventScroll: true })
      input.select()
    })
    return () => window.cancelAnimationFrame(frame)
  }, [searchFocusSignal, sidebarCollapsed])

  useEffect(() => {
    if (unreadFocusSignal === undefined || unreadFocusSignal === 0) return
    let cancelled = false

    onSidebarCollapsedChange(false)
    setSearchQuery("")
    setSessionFilter("session")
    setSelectedAgentId(null)

    void getTransport()
      .call<UnreadSessionTarget | null>("next_unread_session_cmd", {
        activeSessionId: readableSessionId ?? undefined,
      })
      .then((target) => {
        if (cancelled) return
        if (!target) {
          setUnreadRevealTarget(null)
          return
        }
        if (target.projectId && !target.pinned) setProjectsExpanded(true)
        setUnreadRevealTarget({ ...target, signal: unreadFocusSignal })
      })
      .catch((error) => {
        logger.warn("chat", "ChatSidebar::revealUnread", "Failed to locate unread session", error)
      })

    return () => {
      cancelled = true
    }
  }, [onSidebarCollapsedChange, readableSessionId, setProjectsExpanded, unreadFocusSignal])

  // The target only exists to drive one reveal. Dropping it after the row has
  // had time to load/scroll prevents unrelated realtime refreshes from paging
  // deeply through history again.
  useEffect(() => {
    if (!unreadRevealTarget) return
    const signal = unreadRevealTarget.signal
    const timer = window.setTimeout(() => {
      setUnreadRevealTarget((current) => (current?.signal === signal ? null : current))
    }, 10_000)
    return () => window.clearTimeout(timer)
  }, [unreadRevealTarget])

  useEffect(() => {
    let cancelled = false
    getTransport()
      .call<string>("get_sidebar_display_mode")
      .then((mode) => {
        if (!cancelled) {
          setSidebarDisplayMode(normalizeSidebarDisplayMode(mode))
          setSidebarDisplayModeReady(true)
        }
      })
      .catch((err) => {
        logger.error("chat", "ChatSidebar::loadDisplayMode", "failed to load sidebar mode", err)
        if (!cancelled) setSidebarDisplayModeReady(true)
      })

    const handleModeChanged = (event: Event) => {
      const detail = (event as CustomEvent<{ mode?: unknown }>).detail
      setSidebarDisplayMode(normalizeSidebarDisplayMode(detail?.mode))
      setSidebarDisplayModeReady(true)
    }
    window.addEventListener("sidebar-display-mode-changed", handleModeChanged)
    return () => {
      cancelled = true
      window.removeEventListener("sidebar-display-mode-changed", handleModeChanged)
    }
  }, [])

  const toggleSidebarDisplayMode = useCallback(async () => {
    const next: SidebarDisplayMode = sidebarDisplayMode === "compact" ? "detailed" : "compact"
    const previous = sidebarDisplayMode
    setSidebarDisplayMode(next)
    window.dispatchEvent(
      new CustomEvent("sidebar-display-mode-changed", { detail: { mode: next } }),
    )
    try {
      await getTransport().call("set_sidebar_display_mode", { mode: next })
    } catch (err) {
      setSidebarDisplayMode(previous)
      window.dispatchEvent(
        new CustomEvent("sidebar-display-mode-changed", { detail: { mode: previous } }),
      )
      logger.error("chat", "ChatSidebar::toggleDisplayMode", "failed to save sidebar mode", err)
    }
  }, [sidebarDisplayMode])

  useEffect(() => {
    let cancelled = false
    const q = searchQuery.trim()
    if (!q) {
      setSearchResults(null)
      setSearching(false)
      return
    }
    setSearching(true)
    const timer = setTimeout(async () => {
      try {
        const results = await getTransport().call<SessionSearchResult[]>("search_sessions_cmd", {
          query: q,
          limit: SEARCH_LIMIT,
          // Exclude cron at the backend so the fixed SEARCH_LIMIT isn't consumed
          // by hidden cron hits (they live in the cron panel's history view, not
          // the sidebar) — otherwise a regular match ranked just below a burst of
          // cron matches could fall outside the limit and never render.
          types: GLOBAL_SESSION_SEARCH_TYPES,
        })
        if (!cancelled) setSearchResults(sortSessionSearchResults(results ?? []))
      } catch (err) {
        logger.error("chat", "ChatSidebar::search", "search failed", err)
        if (!cancelled) setSearchResults([])
      } finally {
        if (!cancelled) setSearching(false)
      }
    }, 300)
    return () => {
      cancelled = true
      clearTimeout(timer)
    }
  }, [searchQuery, searchRevision])

  // Browsing pages must apply their ownership/type filters before LIMIT/OFFSET.
  // The global recent page remains a project-tree change signal and search
  // metadata cache; it is deliberately not the flat list's rendering source.
  const {
    sessionsByFilter,
    pinnedSessions,
    loading: sidebarSessionsLoading,
    loadingMoreByFilter,
    hasMoreByFilter,
    loadMore: loadMoreSidebarSessions,
    reload: reloadSidebarSessions,
  } = useSidebarSessionPagination({
    selectedAgentId,
    currentSessionId,
    enabled: !sessionsLoading,
    refreshSignal: sessions,
    ensureSessionId:
      unreadRevealTarget?.pinned || unreadRevealTarget?.projectId
        ? null
        : (unreadRevealTarget?.sessionId ?? null),
    ensureSessionOffset:
      unreadRevealTarget?.pinned || unreadRevealTarget?.projectId
        ? null
        : (unreadRevealTarget?.listOffset ?? null),
  })
  const filteredSessions = sessionsByFilter[sessionFilter]

  const toggleAgentFilter = useCallback(
    (agentId: string) => {
      setSelectedAgentId((prev) => {
        if (prev === agentId) {
          return null
        }
        return agentId
      })
      // Move parent callbacks outside the state updater to avoid
      // updating ChatScreen state during ChatSidebar render
      if (selectedAgentId !== agentId) {
        const firstSession = sessions.find((s) => s.agentId === agentId)
        if (firstSession) {
          onSwitchSession(firstSession.id)
        } else {
          onNewChat(agentId)
        }
      }
    },
    [selectedAgentId, sessions, onSwitchSession, onNewChat],
  )

  // Drag handler for resizable panel
  const isDragging = useRef(false)
  const [isResizing, setIsResizing] = useState(false)
  const handleDragStart = (e: React.MouseEvent) => {
    e.preventDefault()
    isDragging.current = true
    setIsResizing(true)
    const startX = e.clientX
    // Drag from the stored preference, not from a responsively squeezed
    // render width — otherwise every nudge in a narrow window rewrites the
    // preference to whatever the squeeze happened to allow.
    const startWidth = panelWidth

    const onMouseMove = (ev: MouseEvent) => {
      if (!isDragging.current) return
      const delta = ev.clientX - startX
      const newWidth = Math.min(
        CHAT_SIDEBAR_MAX_WIDTH,
        Math.max(CHAT_SIDEBAR_MIN_WIDTH, startWidth + delta),
      )
      onPanelWidthChange(newWidth)
    }

    const onMouseUp = () => {
      isDragging.current = false
      setIsResizing(false)
      document.removeEventListener("mousemove", onMouseMove)
      document.removeEventListener("mouseup", onMouseUp)
      document.body.style.cursor = ""
      document.body.style.userSelect = ""
    }

    document.addEventListener("mousemove", onMouseMove)
    document.addEventListener("mouseup", onMouseUp)
    document.body.style.cursor = "col-resize"
    document.body.style.userSelect = "none"
  }

  // Close new-chat menu on outside click
  useEffect(() => {
    function handleClickOutside(e: MouseEvent) {
      if (newChatMenuRef.current && !newChatMenuRef.current.contains(e.target as Node)) {
        setShowNewChatMenu(false)
      }
    }
    if (showNewChatMenu) {
      document.addEventListener("mousedown", handleClickOutside)
      return () => document.removeEventListener("mousedown", handleClickOutside)
    }
  }, [showNewChatMenu])

  useEffect(() => {
    if (agents.length <= 1 && showNewChatMenu) {
      setShowNewChatMenu(false)
    }
  }, [agents.length, showNewChatMenu])

  const getAgentInfo = useCallback(
    (agentId: string) => {
      return agents.find((a) => a.id === agentId)
    },
    [agents],
  )

  const formatRelativeTime = useCallback(
    (dateStr: string) => {
      const date = new Date(dateStr)
      if (isNaN(date.getTime())) return ""
      const now = new Date()
      const diff = now.getTime() - date.getTime()
      const minutes = Math.floor(diff / 60000)
      if (minutes < 1) return t("chat.justNow")
      if (minutes < 60) return t("chat.minutesAgo", { count: minutes })
      const hours = Math.floor(minutes / 60)
      if (hours < 24) return t("chat.hoursAgo", { count: hours })
      const days = Math.floor(hours / 24)
      if (days < 7) return t("chat.daysAgo", { count: days })
      const weeks = Math.floor(days / 7)
      if (days < 30) return t("chat.weeksAgo", { count: weeks })
      return date.toLocaleDateString()
    },
    [t],
  )

  function handleArchiveClick(sessionId: string, e: React.MouseEvent) {
    e.stopPropagation()
    void Promise.resolve(onArchiveSession(sessionId)).finally(() => reloadSidebarSessions())
  }

  function handleSessionDeleted(sessionId: string) {
    onSessionDeleted(sessionId)
    setUnreadRevealTarget((target) => (target?.sessionId === sessionId ? null : target))
    setSearchResults((results) =>
      results?.filter((result) => result.sessionId !== sessionId) ?? null,
    )
    setSearchRevision((revision) => revision + 1)
    void reloadSidebarSessions()
  }

  const handleSidebarUnreadChanged = useCallback(() => {
    onMarkAllRead?.()
    void reloadSidebarSessions()
  }, [onMarkAllRead, reloadSidebarSessions])

  const handleSidebarMoveSession = useCallback(
    (sessionId: string, projectId: string | null) => {
      if (!onMoveSessionToProject) return
      void Promise.resolve(onMoveSessionToProject(sessionId, projectId)).finally(() =>
        reloadSidebarSessions(),
      )
    },
    [onMoveSessionToProject, reloadSidebarSessions],
  )

  const focusSearchInput = useCallback(() => {
    searchInputRef.current?.focus({ preventScroll: true })
  }, [])

  const sidebarContentReady = sidebarDisplayModeReady && !sessionsLoading && !projectsLoading
  const [sidebarMotionEnabled, setSidebarMotionEnabled] = useState(false)

  useEffect(() => {
    if (!sidebarContentReady) {
      setSidebarMotionEnabled(false)
    }
  }, [sidebarContentReady])

  const enableSidebarMotion = useCallback(() => {
    if (!sidebarContentReady || sidebarMotionEnabled) return
    flushSync(() => setSidebarMotionEnabled(true))
  }, [sidebarContentReady, sidebarMotionEnabled])

  const sidebarMotionDisabled = !sidebarMotionEnabled

  const handleSearchSurfaceMouseDown = useCallback(
    (e: React.MouseEvent<HTMLDivElement>) => {
      const target = e.target as HTMLElement | null
      if (target?.closest("button")) return
      if (target !== searchInputRef.current) {
        e.preventDefault()
      }
      focusSearchInput()
    },
    [focusSearchInput],
  )

  const handleSearchKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLInputElement>) => {
      if (e.key !== "Escape") return
      e.preventDefault()
      if (searchQuery.length > 0) {
        setSearchQuery("")
      } else {
        searchInputRef.current?.blur()
      }
    },
    [searchQuery],
  )

  const showAgentSection = agents.length > 1
  const showProjectSection = projects.length > 0 || !!onAddProject
  const showPinnedSection = pinnedSessions.length > 0
  const stickySidebarHeaderCount =
    Number(showPinnedSection) + Number(showAgentSection) + Number(showProjectSection)

  const sessionListNode = (
    <SessionList
      sessions={sessions}
      sessionsByFilter={sessionsByFilter}
      filteredSessions={filteredSessions}
      sessionFilter={sessionFilter}
      setSessionFilter={setSessionFilter}
      selectedAgentId={selectedAgentId}
      currentSessionId={currentSessionId}
      readableSessionId={readableSessionId}
      loadingSessionIds={loadingSessionIds}
      sessionsLoading={sessionsLoading || sidebarSessionsLoading}
      totalUnreadCount={totalUnreadCount}
      loadingMoreSessions={loadingMoreByFilter[sessionFilter]}
      onSwitchSession={onSwitchSession}
      onArchiveClick={handleArchiveClick}
      onRequestDelete={setDeleteTarget}
      onMarkAllRead={handleSidebarUnreadChanged}
      renamingSessionId={renamingSessionId}
      renameValue={renameValue}
      renameInputRef={renameInputRef}
      onStartRename={startRename}
      onRenameValueChange={setRenameValue}
      onCommitRename={commitRename}
      onCancelRename={cancelRename}
      getAgentInfo={getAgentInfo}
      formatRelativeTime={formatRelativeTime}
      searchQuery={searchQuery}
      searchResults={searchResults}
      searchTruncated={searchTruncated}
      searching={searching}
      agents={agents}
      projects={projects}
      onMoveToProject={handleSidebarMoveSession}
      onToggleSessionPinned={onToggleSessionPinned}
      displayMode={sidebarDisplayMode}
      stickyHeaderCount={stickySidebarHeaderCount}
      unreadFocusTarget={unreadRevealTarget}
    />
  )

  return (
    <>
      <div
        style={{ width: sidebarCollapsed ? 0 : layoutWidth }}
        className={cn(
          "relative h-full shrink-0",
          !isResizing &&
            !sidebarMotionDisabled &&
            "transition-[width] duration-[250ms] ease-[cubic-bezier(0.22,1,0.36,1)] will-change-[width] motion-reduce:transition-none",
        )}
      >
        <div className="h-full overflow-hidden">
          <div
            style={{ width: layoutWidth }}
            aria-hidden={sidebarCollapsed}
            inert={sidebarCollapsed ? true : undefined}
            onPointerDownCapture={enableSidebarMotion}
            onKeyDownCapture={enableSidebarMotion}
            className={cn(
              "h-full border-r border-r-border-soft bg-surface-panel shadow-panel flex flex-col [contain:layout_paint]",
              !sidebarMotionDisabled &&
                "transition-[opacity,transform,border-color] duration-300 ease-[cubic-bezier(0.22,1,0.36,1)] will-change-[opacity,transform] motion-reduce:transition-none",
              sidebarCollapsed
                ? "pointer-events-none -translate-x-4 opacity-0"
                : "translate-x-0 opacity-100",
            )}
          >
            {/* Title bar */}
            {/* Both sides are h-7 boxes so the title centers on the icon row. */}
            <div className="h-12 flex items-end px-3.5 pb-2 shrink-0" data-tauri-drag-region>
              <h2 className="flex h-7 items-center text-sm font-semibold text-foreground">
                {t("chat.conversations")}
              </h2>
              <div className="ml-auto flex h-7 items-center gap-1">
                <IconTip label={t("chat.codexImportAction")}>
                  <button
                    className="flex h-7 w-7 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-surface-subtle hover:text-foreground disabled:opacity-50"
                    aria-label={t("chat.codexImportAction")}
                    disabled={importingCodex}
                    onClick={async () => {
                      setImportingCodex(true)
                      try {
                        const result = await getTransport().call<CodexImportReport>(
                          "import_local_codex_sessions_cmd",
                        )
                        const summary = t("chat.codexImportSummary", {
                          created: result.created,
                          updated: result.updated,
                          skipped: result.unchanged + result.skipped + result.failed,
                        })
                        if (result.failed > 0) toast.warning(summary)
                        else toast.success(summary)
                        // Re-import replaces message rows and their IDs, so
                        // existing search hits cannot remain clickable.
                        setSearchResults(null)
                        setSearchRevision((revision) => revision + 1)
                        await reloadSidebarSessions().catch((error) => {
                          logger.warn(
                            "chat",
                            "ChatSidebar::reloadAfterCodexImport",
                            "Sidebar reload failed",
                            error,
                          )
                        })
                        await Promise.resolve(onImportComplete?.()).catch((error) => {
                          logger.warn(
                            "chat",
                            "ChatSidebar::refreshAfterCodexImport",
                            "Imported conversation refresh failed",
                            error,
                          )
                        })
                      } catch (error) {
                        logger.error(
                          "chat",
                          "ChatSidebar::importCodex",
                          "Codex import failed",
                          error,
                        )
                        toast.error(t("chat.codexImportFailed"))
                      } finally {
                        setImportingCodex(false)
                      }
                    }}
                  >
                    {importingCodex ? (
                      <Loader2 className="h-4 w-4 animate-spin" />
                    ) : (
                      <FileDown className="h-4 w-4" />
                    )}
                  </button>
                </IconTip>
                <IconTip label={t("chat.collapseSidebar")}>
                  <button
                    className="flex h-7 w-7 items-center justify-center rounded-md text-foreground transition-colors hover:bg-surface-subtle"
                    aria-label={t("chat.collapseSidebar")}
                    onClick={(e) => {
                      e.currentTarget.blur()
                      onSidebarCollapsedChange(true)
                    }}
                  >
                    <PanelLeft className="h-4 w-4" />
                  </button>
                </IconTip>
                <IconTip
                  label={
                    sidebarDisplayMode === "compact"
                      ? t("chat.sidebarDetailedMode", "切换到普通模式")
                      : t("chat.sidebarCompactMode", "切换到简约模式")
                  }
                >
                  <button
                    className="flex h-7 w-7 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-surface-subtle hover:text-foreground"
                    aria-label={
                      sidebarDisplayMode === "compact"
                        ? t("chat.sidebarDetailedMode", "切换到普通模式")
                        : t("chat.sidebarCompactMode", "切换到简约模式")
                    }
                    onClick={(e) => {
                      e.currentTarget.blur()
                      void toggleSidebarDisplayMode()
                    }}
                  >
                    {sidebarDisplayMode === "compact" ? (
                      <Rows3 className="h-4 w-4" />
                    ) : (
                      <ListCollapse className="h-4 w-4" />
                    )}
                  </button>
                </IconTip>
                {/* New Chat button */}
                <div className="relative" ref={newChatMenuRef}>
                  <IconTip label={t("chat.newChat")}>
                    <button
                      className="flex h-7 w-7 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-surface-subtle hover:text-foreground"
                      onClick={() => {
                        if (agents.length === 1) {
                          onNewChat(agents[0].id)
                        } else if (agents.length > 1) {
                          setShowNewChatMenu(!showNewChatMenu)
                        }
                      }}
                    >
                      <MessageSquarePlus className="h-4 w-4" />
                    </button>
                  </IconTip>
                  {/* Agent selector popup */}
                  <FloatingMenu
                    open={showNewChatMenu && agents.length > 1}
                    positionClassName="right-0 top-full mt-1"
                    originClassName="origin-top-right"
                    className="ha-menu-from-top min-w-[180px] p-1.5"
                    onEscapeKeyDown={() => setShowNewChatMenu(false)}
                  >
                    {agents.map((agent) => (
                      <button
                        key={agent.id}
                        className="flex items-center gap-2 w-full px-2.5 py-1.5 text-[13px] rounded-md text-foreground/80 hover:bg-surface-subtle hover:text-foreground transition-colors"
                        onClick={() => {
                          onNewChat(agent.id)
                          setShowNewChatMenu(false)
                        }}
                      >
                        {sidebarDisplayMode === "detailed" && (
                          <div className="w-5 h-5 rounded-full bg-primary/15 flex items-center justify-center text-primary shrink-0 text-[10px] overflow-hidden">
                            {agent.avatar ? (
                              <img
                                src={getTransport().resolveAssetUrl(agent.avatar) ?? agent.avatar}
                                className="w-full h-full object-cover"
                                alt=""
                              />
                            ) : agent.emoji ? (
                              <span>{agent.emoji}</span>
                            ) : (
                              <Bot className="h-3 w-3" />
                            )}
                          </div>
                        )}
                        <span className="truncate">{agent.name}</span>
                      </button>
                    ))}
                  </FloatingMenu>
                </div>
              </div>
            </div>

            <div className="shrink-0 border-b border-border/40 px-3 pb-2 pt-1">
              <div className="relative" onMouseDown={handleSearchSurfaceMouseDown}>
                <Search className="absolute left-2 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted-foreground/60 pointer-events-none" />
                <SearchInput
                  ref={searchInputRef}
                  aria-label={t("chat.searchPlaceholder") || ""}
                  value={searchQuery}
                  onChange={(e) => setSearchQuery(e.target.value)}
                  onKeyDown={handleSearchKeyDown}
                  placeholder={t("chat.searchPlaceholder")}
                  className="h-7 pl-7 pr-7 text-xs focus-visible:bg-muted/80 placeholder:text-muted-foreground/50"
                />
                {searchQuery && (
                  <button
                    onClick={() => setSearchQuery("")}
                    className="absolute right-2 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground"
                    aria-label={t("common.clear")}
                  >
                    <X className="h-3 w-3" />
                  </button>
                )}
              </div>
            </div>

            <div
              className={cn(
                "flex-1 overflow-y-auto overflow-x-hidden [overscroll-behavior-y:none]",
                // Suppress layout/hover transitions until the sidebar has
                // finished hydrating, but keep semantic activity animations
                // (loading spinners and pending indicators) alive. Disabling
                // every descendant animation froze a running session's
                // Loader2 until the user first interacted with the sidebar.
                sidebarMotionDisabled && "[&_*]:!transition-none",
              )}
              onScroll={(e) => {
                if (isHistorySearching) return
                if (!hasMoreByFilter[sessionFilter] || loadingMoreByFilter[sessionFilter]) {
                  return
                }
                const el = e.currentTarget
                // Trigger when scrolled within 100px of the bottom
                if (el.scrollHeight - el.scrollTop - el.clientHeight < 100) {
                  void loadMoreSidebarSessions(sessionFilter)
                }
              }}
            >
              {!sidebarContentReady ? (
                <div className="flex justify-center py-8">
                  <Loader2 className="h-4 w-4 animate-spin text-muted-foreground" />
                </div>
              ) : isHistorySearching ? (
                sessionListNode
              ) : (
                <>
                  {showPinnedSection && (
                    <PinnedSection
                      pinnedSessions={pinnedSessions}
                      sessions={sessions}
                      projects={projects}
                      currentSessionId={currentSessionId}
                      readableSessionId={readableSessionId}
                      loadingSessionIds={loadingSessionIds}
                      onSwitchSession={onSwitchSession}
                      onArchiveClick={handleArchiveClick}
                      onRequestDelete={setDeleteTarget}
                      onMarkAllRead={handleSidebarUnreadChanged}
                      renamingSessionId={renamingSessionId}
                      renameValue={renameValue}
                      renameInputRef={renameInputRef}
                      onStartRename={startRename}
                      onRenameValueChange={setRenameValue}
                      onCommitRename={commitRename}
                      onCancelRename={cancelRename}
                      onMoveToProject={handleSidebarMoveSession}
                      onToggleSessionPinned={onToggleSessionPinned}
                      getAgentInfo={getAgentInfo}
                      formatRelativeTime={formatRelativeTime}
                      displayMode={sidebarDisplayMode}
                      motionDisabled={sidebarMotionDisabled}
                      unreadFocusTarget={unreadRevealTarget}
                    />
                  )}

                  {/* Collapsible Agents section */}
                  {showAgentSection && (
                    <AgentSection
                      agents={agents}
                      agentsExpanded={agentsExpanded}
                      setAgentsExpanded={setAgentsExpanded}
                      selectedAgentId={selectedAgentId}
                      toggleAgentFilter={toggleAgentFilter}
                      onNewChat={onNewChat}
                      onEditAgent={onEditAgent}
                      onReorderAgents={onReorderAgents}
                      panelWidth={layoutWidth}
                      displayMode={sidebarDisplayMode}
                      motionDisabled={sidebarMotionDisabled}
                      stickyHeaderCount={Number(showPinnedSection)}
                    />
                  )}

                  {/* Projects section — shown below agents. Falls back silently
                      when no handler is wired (backwards-compat). */}
                  {showProjectSection && (
                    <ProjectSection
                      projects={projects}
                      sessions={sessions}
                      agents={agents}
                      currentSessionId={currentSessionId}
                      readableSessionId={readableSessionId}
                      loadingSessionIds={loadingSessionIds}
                      expanded={projectsExpanded}
                      setExpanded={setProjectsExpanded}
                      onAddProject={() => onAddProject?.()}
                      onOpenProjectSettings={(p) => onOpenProjectSettings?.(p)}
                      onNewChatInProject={(pid, opts) => onNewChatInProject?.(pid, opts)}
                      onArchiveProject={(pid, archived) => onArchiveProject?.(pid, archived)}
                      onReorderProjects={onReorderProjects}
                      onSwitchSession={onSwitchSession}
                      onArchiveSession={handleArchiveClick}
                      onRequestDelete={setDeleteTarget}
                      onMarkAllRead={onMarkAllRead}
                      renamingSessionId={renamingSessionId}
                      renameValue={renameValue}
                      renameInputRef={renameInputRef}
                      onStartRename={startRename}
                      onRenameValueChange={setRenameValue}
                      onCommitRename={commitRename}
                      onCancelRename={cancelRename}
                      onMoveSessionToProject={onMoveSessionToProject}
                      onToggleSessionPinned={onToggleSessionPinned}
                      getAgentInfo={getAgentInfo}
                      formatRelativeTime={formatRelativeTime}
                      displayMode={sidebarDisplayMode}
                      motionDisabled={sidebarMotionDisabled}
                      stickyHeaderCount={Number(showPinnedSection) + Number(showAgentSection)}
                      unreadFocusTarget={unreadRevealTarget}
                    />
                  )}

                  {/* Session filter tabs + session list */}
                  {sessionListNode}
                </>
              )}
            </div>
          </div>
        </div>
        {/* Keep the transparent resize hit area outside the scrollable sidebar
            so native non-overlay scrollbars remain fully interactive. The
            existing border provides the visual hover/drag affordance. */}
        <div
          className={cn(
            "group absolute inset-y-0 right-0 z-20 translate-x-full cursor-col-resize",
            !sidebarMotionDisabled && "transition-[width,opacity] duration-200 ease-out",
            sidebarCollapsed ? "w-0 pointer-events-none opacity-0" : "w-3 opacity-100",
          )}
          onMouseDown={handleDragStart}
        >
          <ResizeHandleGlow active={isResizing} className="inset-y-0 left-0 w-px" />
        </div>
      </div>
      <DeleteConversationDialog
        target={deleteTarget}
        onClose={() => setDeleteTarget(null)}
        onDeleted={handleSessionDeleted}
        onCloseAutoFocus={(event) => {
          event.preventDefault()
          focusSearchInput()
        }}
      />
    </>
  )
}

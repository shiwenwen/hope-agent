import { useState, useRef, useEffect, useCallback } from "react"
import { useTranslation } from "react-i18next"
import { cn } from "@/lib/utils"
import { useAppVersion } from "@/lib/appMeta"
import { basename } from "@/lib/path"
import { IconTip } from "@/components/ui/tooltip"
import { Input } from "@/components/ui/input"
import { FloatingMenu } from "@/components/ui/floating-menu"
import {
  Copy,
  BarChart3,
  Pencil,
  Check,
  X,
  FileText,
  Folder,
  FolderCheck,
  Loader2,
  RefreshCw,
  Search,
  Send,
  Ghost,
  Share2,
  PanelLeftClose,
  PanelLeftOpen,
  SquareTerminal,
  Timer,
  LayoutDashboard,
} from "lucide-react"
import { ExportSessionDialog } from "@/components/chat/export/ExportSessionDialog"
import ChannelIcon from "@/components/common/ChannelIcon"
import { formatCacheUsageDisplay, formatCompactTokenCount } from "./cacheUsageDisplay"
import {
  computeContextUsage,
  contextUsageBarClass,
  formatMessageTime,
  type ContextUsageInfo,
} from "./chatUtils"
import {
  type CompactResult,
  compactResultMessage,
  computeCacheStats,
  resolveCurrentModel,
  runViewContext,
} from "./sessionStatus"
import { INCOGNITO_BADGE_LABEL_CLASSES } from "./input/incognitoStyles"
import { TITLE_BAR_ICON_BUTTON, TITLE_BAR_ICON_BUTTON_ACTIVE } from "./titleBarStyles"
import IncognitoToggle, { type IncognitoDisabledReason } from "./input/IncognitoToggle"
import { logger } from "@/lib/logger"
import { getTransport } from "@/lib/transport-provider"
import AgentSwitcher from "./AgentSwitcher"
import { PROJECT_TEXT_COLOR_MAP } from "./project/colors"
import {
  DEFAULT_SIDEBAR_DISPLAY_MODE,
  normalizeSidebarDisplayMode,
  type SidebarDisplayMode,
} from "./sidebar/types"
import type {
  Message,
  AvailableModel,
  ActiveModel,
  SessionMeta,
  AgentSummaryForSidebar,
} from "@/types/chat"
import type { ProjectMeta } from "@/types/project"
import { requestCronTaskFocus } from "@/components/cron/cronNavigation"
import { WorkbenchHeader, WorkbenchOpenButton } from "./workbench/WorkbenchHeader"
import type { WorkbenchLayoutMode, WorkbenchPanelId, WorkbenchTabItem } from "./workbench/types"

type SessionMemoryPolicyValue = "inherit" | "allow" | "deny"

interface SessionMemoryPolicy {
  useMemories: SessionMemoryPolicyValue
  contributeToMemories: SessionMemoryPolicyValue
}

interface ChatTitleBarProps {
  agentName: string
  currentAgentId: string
  currentSessionId: string | null
  sessions: SessionMeta[]
  messages: Message[]
  contextUsageOverride?: ContextUsageInfo | null
  activeModel: ActiveModel | null
  availableModels: AvailableModel[]
  reasoningEffort: string
  loading: boolean
  compacting: boolean
  onCompactContext?: () => Promise<CompactResult | null>
  onRenameSession?: (sessionId: string, title: string) => void
  onViewSystemPrompt?: () => void
  systemPromptLoading?: boolean
  /**
   * Dispatches a slash command action back to ChatScreen's handler.
   * Used by the "View context" popover button to trigger `/context`
   * without going through the text input.
   */
  onCommandAction?: (result: import("@/components/chat/slash-commands/types").CommandResult) => void
  /** Opens or refocuses the in-session "find in page" search bar. */
  onOpenSearch?: () => void
  /** Opens a locked Scheduled form targeting this ordinary session. */
  onScheduleSession?: (sessionId: string) => void
  /** Whether the in-session search bar is currently open (controls active styling). */
  searchOpen?: boolean
  /**
   * Currently effective working directory for this session — session-level
   * value if set, otherwise the parent project's default. `null` when neither
   * is set, in which case the chip is hidden.
   */
  effectiveWorkingDir?: string | null
  /** Source of the effective path; only read when `effectiveWorkingDir` is set. */
  workingDirSource?: "session" | "project"
  /** Project this session belongs to. Surface a chip linking to its settings. */
  project?: ProjectMeta | null
  /** Triggered by the project chip click — opens the settings sheet. */
  onOpenProjectSettings?: (project: ProjectMeta) => void
  /** Opens the GUI handover dialog for the current session. */
  onOpenHandover?: (sessionId: string) => void
  /** Available agents for the title-bar agent switcher. */
  agents?: AgentSummaryForSidebar[]
  /**
   * Triggered when the user picks a different agent from the title-bar
   * dropdown. Only invoked while `messages.length === 0` — once messages
   * exist, the dropdown is hidden.
   */
  onChangeAgent?: (agentId: string) => void
  /** Whether the session sidebar is currently collapsed. */
  sidebarCollapsed?: boolean
  /** Toggles the session sidebar from the title bar. */
  onToggleSidebar?: () => void
  /** Draft/new-session incognito toggle, surfaced in the title bar. */
  incognitoEnabled?: boolean
  incognitoSaving?: boolean
  incognitoDisabledReason?: IncognitoDisabledReason
  onIncognitoChange?: (enabled: boolean) => void
  workbenchWidth?: number
  workbenchLayoutMode?: WorkbenchLayoutMode
  workbenchTabs?: WorkbenchTabItem[]
  workbenchLaunchItems?: WorkbenchTabItem[]
  activeWorkbenchTabId?: string | null
  workbenchCollapsed?: boolean
  workbenchResizing?: boolean
  workbenchMaximized?: boolean
  onSelectWorkbenchTab?: (tabId: string) => void
  onOpenWorkbenchPanel?: (panelId: WorkbenchPanelId) => void
  onCloseWorkbenchTab?: (tabId: string) => void
  onReorderWorkbenchTabs?: (source: string, target: string) => void
  onToggleWorkbenchTabWindow?: (tabId: string) => void
  onToggleWorkbenchMaximize?: () => void
  onCollapseWorkbench?: () => void
  onExpandWorkbench?: () => void
  onStatusOpenChange?: (open: boolean) => void
  /** No room left for the session-status card; close it. */
  /** A docked panel is actually open — the tab strip has a body under it. */
  workbenchDocked?: boolean
  /** Opens the complete Workspace from the compact environment projection. */
  onOpenWorkspace?: () => void
  /** Bottom embedded terminal state and toggle. */
  terminalOpen?: boolean
  onToggleTerminal?: () => void
}

export default function ChatTitleBar({
  agentName,
  currentAgentId,
  currentSessionId,
  sessions,
  messages,
  contextUsageOverride,
  activeModel,
  availableModels,
  reasoningEffort,
  loading,
  compacting,
  onCompactContext,
  onRenameSession,
  onViewSystemPrompt,
  systemPromptLoading,
  onCommandAction,
  onOpenSearch,
  onScheduleSession,
  searchOpen,
  effectiveWorkingDir,
  workingDirSource,
  project,
  onOpenProjectSettings,
  onOpenHandover,
  agents = [],
  onChangeAgent,
  sidebarCollapsed,
  onToggleSidebar,
  incognitoEnabled = false,
  incognitoSaving = false,
  incognitoDisabledReason,
  onIncognitoChange,
  workbenchWidth = 0,
  workbenchLayoutMode = "docked",
  workbenchTabs = [],
  workbenchLaunchItems = [],
  activeWorkbenchTabId,
  workbenchCollapsed = false,
  workbenchResizing = false,
  workbenchMaximized = false,
  onSelectWorkbenchTab,
  onOpenWorkbenchPanel,
  onCloseWorkbenchTab,
  onReorderWorkbenchTabs,
  onToggleWorkbenchTabWindow,
  onToggleWorkbenchMaximize,
  onCollapseWorkbench,
  onExpandWorkbench,
  onStatusOpenChange,
  workbenchDocked = false,
  onOpenWorkspace,
  terminalOpen = false,
  onToggleTerminal,
}: ChatTitleBarProps) {
  const { t } = useTranslation()
  const appVersion = useAppVersion()
  // The status card is pinned by its button, not dismissed by clicking away.
  // A narrow window only drops its reserved lane (see `environmentInsetWidth`);
  // the card still opens and overlaps the transcript, because a toggle that
  // silently does nothing is worse than an overlap.
  const [statusPinned, setStatusPinned] = useState(false)
  const showStatus = statusPinned
  const [memoryPolicy, setMemoryPolicy] = useState<SessionMemoryPolicy | null>(null)
  const [memoryPolicySaving, setMemoryPolicySaving] = useState(false)
  const [coreMemoryReloading, setCoreMemoryReloading] = useState(false)
  const activeMemoryPolicySession = useRef(currentSessionId)
  activeMemoryPolicySession.current = currentSessionId

  useEffect(() => {
    let cancelled = false
    if (!currentSessionId) {
      setMemoryPolicy(null)
      return
    }
    setMemoryPolicy(null)
    getTransport()
      .call<SessionMemoryPolicy>("get_session_memory_policy_cmd", {
        sessionId: currentSessionId,
      })
      .then((policy) => {
        if (!cancelled) setMemoryPolicy(policy)
      })
      .catch((error) => {
        logger.warn("ui", "ChatTitleBar::memoryPolicy", "Failed to load", error)
      })
    return () => {
      cancelled = true
    }
  }, [currentSessionId])

  useEffect(() => {
    if (!currentSessionId) return
    return getTransport().listen("memory:session_policy_changed", (raw) => {
      const event = raw as { sessionId?: string; policy?: SessionMemoryPolicy }
      if (event.sessionId === currentSessionId && event.policy) {
        setMemoryPolicy(event.policy)
      }
    })
  }, [currentSessionId])

  const updateMemoryPolicy = useCallback(
    async (patch: Partial<SessionMemoryPolicy>) => {
      if (!currentSessionId || !memoryPolicy || memoryPolicySaving) return
      const targetSessionId = currentSessionId
      const previous = memoryPolicy
      const next = { ...memoryPolicy, ...patch }
      setMemoryPolicy(next)
      setMemoryPolicySaving(true)
      try {
        const saved = await getTransport().call<SessionMemoryPolicy>(
          "set_session_memory_policy_cmd",
          { sessionId: targetSessionId, policy: next },
        )
        if (activeMemoryPolicySession.current === targetSessionId) {
          setMemoryPolicy(saved)
        }
      } catch (error) {
        if (activeMemoryPolicySession.current === targetSessionId) {
          setMemoryPolicy(previous)
        }
        logger.error("ui", "ChatTitleBar::memoryPolicy", "Failed to save", error)
      } finally {
        setMemoryPolicySaving(false)
      }
    },
    [currentSessionId, memoryPolicy, memoryPolicySaving],
  )

  const reloadCoreMemory = useCallback(async () => {
    if (!currentSessionId || coreMemoryReloading) return
    setCoreMemoryReloading(true)
    try {
      await getTransport().call("core_memory_reload_session_cmd", {
        sessionId: currentSessionId,
      })
    } catch (error) {
      logger.error("ui", "ChatTitleBar::coreMemoryReload", "Failed to reload", error)
    } finally {
      setCoreMemoryReloading(false)
    }
  }, [coreMemoryReloading, currentSessionId])

  // Compact result toast
  const [compactToast, setCompactToast] = useState<{ success: boolean; message: string } | null>(
    null,
  )
  const compactToastTimer = useRef<ReturnType<typeof setTimeout> | null>(null)

  // Session ID copy feedback
  const [sessionIdCopied, setSessionIdCopied] = useState(false)
  const sessionIdCopiedTimer = useRef<ReturnType<typeof setTimeout> | null>(null)

  // Inline title editing
  const [editingTitle, setEditingTitle] = useState(false)
  const [titleValue, setTitleValue] = useState("")
  const [exportOpen, setExportOpen] = useState(false)
  const [sidebarDisplayMode, setSidebarDisplayMode] = useState<SidebarDisplayMode>(
    DEFAULT_SIDEBAR_DISPLAY_MODE,
  )
  const titleInputRef = useRef<HTMLInputElement>(null)

  const currentSession = currentSessionId ? sessions.find((s) => s.id === currentSessionId) : null
  const sessionTitle = currentSession?.title || ""
  const compactTitleAgent = sidebarDisplayMode === "compact"
  const projectFolderColorClass =
    (project?.color && PROJECT_TEXT_COLOR_MAP[project.color]) || "text-muted-foreground/70"

  const startEditTitle = useCallback(() => {
    setTitleValue(sessionTitle || t("chat.newChat") || "")
    setEditingTitle(true)
    setTimeout(() => {
      titleInputRef.current?.focus()
      titleInputRef.current?.select()
    }, 0)
  }, [sessionTitle, t])

  const commitTitle = useCallback(() => {
    if (currentSessionId && titleValue.trim() && onRenameSession) {
      onRenameSession(currentSessionId, titleValue.trim())
    }
    setEditingTitle(false)
  }, [currentSessionId, titleValue, onRenameSession])

  const cancelEditTitle = useCallback(() => {
    setEditingTitle(false)
  }, [])

  useEffect(() => {
    onStatusOpenChange?.(showStatus)
  }, [onStatusOpenChange, showStatus])

  useEffect(() => {
    return () => {
      if (sessionIdCopiedTimer.current) clearTimeout(sessionIdCopiedTimer.current)
    }
  }, [])

  useEffect(() => {
    let cancelled = false
    getTransport()
      .call<string>("get_sidebar_display_mode")
      .then((mode) => {
        if (!cancelled) setSidebarDisplayMode(normalizeSidebarDisplayMode(mode))
      })
      .catch((err) => {
        logger.error(
          "ui",
          "ChatTitleBar::loadSidebarDisplayMode",
          "Failed to load sidebar display mode",
          err,
        )
      })

    const handleModeChanged = (event: Event) => {
      const detail = (event as CustomEvent<{ mode?: unknown }>).detail
      setSidebarDisplayMode(normalizeSidebarDisplayMode(detail?.mode))
    }
    window.addEventListener("sidebar-display-mode-changed", handleModeChanged)
    return () => {
      cancelled = true
      window.removeEventListener("sidebar-display-mode-changed", handleModeChanged)
    }
  }, [])

  const handleCopySessionId = useCallback(async () => {
    if (!currentSessionId) return
    try {
      await navigator.clipboard.writeText(currentSessionId)
    } catch (e) {
      logger.error("ui", "ChatTitleBar::copySessionId", "Copy failed", e)
      return
    }
    setSessionIdCopied(true)
    if (sessionIdCopiedTimer.current) clearTimeout(sessionIdCopiedTimer.current)
    sessionIdCopiedTimer.current = setTimeout(() => setSessionIdCopied(false), 1500)
  }, [currentSessionId])

  const currentModel = resolveCurrentModel(activeModel, availableModels)
  const showIncognitoToggle =
    !currentSessionId && onIncognitoChange && incognitoDisabledReason !== "project"
  const workingDirChip = effectiveWorkingDir ? (
    <IconTip
      label={
        workingDirSource === "project"
          ? `${t("chat.workingDir.titleBarInherited")}: ${effectiveWorkingDir}`
          : `${t("chat.workingDir.titleBarSession")}: ${effectiveWorkingDir}`
      }
    >
      <span
        className={cn(
          "inline-flex items-center gap-1 shrink-0 text-[11px] px-1.5 py-0.5 rounded font-mono max-w-[260px]",
          workingDirSource === "project"
            ? "text-muted-foreground bg-muted/60"
            : "text-primary bg-primary/10",
        )}
      >
        <FolderCheck className="h-3 w-3 shrink-0" />
        <span className="truncate">{basename(effectiveWorkingDir)}</span>
      </span>
    </IconTip>
  ) : null
  const shouldShowWorkingDirChip = !project || workingDirSource === "session"
  const hasWorkbench = workbenchDocked && workbenchTabs.length > 0
  const workbenchHeaderVisible = hasWorkbench && !workbenchCollapsed && !!onCollapseWorkbench
  const sidebarToggleLabel = t(sidebarCollapsed ? "chat.expandSidebar" : "chat.collapseSidebar")
  const sidebarToggle = onToggleSidebar && !workbenchMaximized && (
    <IconTip label={sidebarToggleLabel} side="bottom">
      <button
        type="button"
        className={TITLE_BAR_ICON_BUTTON}
        aria-label={sidebarToggleLabel}
        aria-expanded={!sidebarCollapsed}
        onClick={onToggleSidebar}
      >
        {sidebarCollapsed ? (
          <PanelLeftOpen className="h-4 w-4" />
        ) : (
          <PanelLeftClose className="h-4 w-4" />
        )}
      </button>
    </IconTip>
  )

  return (
    // No `overflow-hidden` here or on the wrapper: the drop-downs below open
    // outside this 40px row and would be clipped away.
    <div
      className="conversation-toolbar-clearance flex h-10 shrink-0 bg-surface-sidebar"
      data-tauri-drag-region
    >
      <div
        className={cn(
          "min-w-0 flex-1 items-center justify-between gap-2 px-3 [container-type:inline-size]",
          workbenchLayoutMode === "stage" && workbenchHeaderVisible ? "hidden" : "flex",
        )}
        // Tauri only drags from the element under the cursor, so this wrapper
        // needs its own region.
        data-tauri-drag-region
      >
        <div className="flex min-w-0 items-center gap-2" data-tauri-drag-region>
          {project && (
            <>
              <div className="inline-flex items-center gap-1 shrink-0 min-w-0">
                <button
                  onClick={() => onOpenProjectSettings?.(project)}
                  className="inline-flex items-center gap-1 shrink-0 text-[12px] px-1.5 py-0.5 rounded hover:bg-accent/40 transition-colors"
                  data-ha-title-tip={project.description ?? project.name}
                >
                  <Folder className={cn("h-3.5 w-3.5 shrink-0", projectFolderColorClass)} />
                  <span className="truncate max-w-[140px] text-foreground/80">{project.name}</span>
                </button>
              </div>
              <span className="text-muted-foreground/40 text-sm shrink-0">/</span>
            </>
          )}
          <AgentSwitcher
            agents={agents}
            currentAgentId={currentAgentId}
            agentName={agentName || t("chat.mainAgent")}
            compactLabel={compactTitleAgent}
            // Allow switching only before any messages exist — system prompt
            // and history are pinned to the agent once a message is sent.
            disabled={messages.length > 0 || !onChangeAgent}
            onSelect={(agentId) => onChangeAgent?.(agentId)}
          />
          {currentSessionId && (
            <>
              <span className="text-muted-foreground/40 text-sm shrink-0">/</span>
              {editingTitle ? (
                <div className="flex items-center gap-1 min-w-0">
                  <Input
                    ref={titleInputRef}
                    surface="embedded"
                    className="h-auto w-auto min-w-[80px] max-w-[300px] border-b border-primary px-0 py-0 text-sm text-foreground/80"
                    value={titleValue}
                    onChange={(e) => setTitleValue(e.target.value)}
                    onBlur={commitTitle}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.preventDefault()
                        commitTitle()
                      } else if (e.key === "Escape") {
                        e.preventDefault()
                        cancelEditTitle()
                      }
                    }}
                    placeholder={t("chat.renameSessionPlaceholder")}
                  />
                </div>
              ) : (
                <button
                  className="group flex items-center gap-1 min-w-0 text-sm text-foreground/60 hover:text-foreground transition-colors truncate"
                  onClick={startEditTitle}
                >
                  <span className="truncate max-w-[300px]">
                    {sessionTitle || t("chat.newChat")}
                  </span>
                  <Pencil className="h-3 w-3 shrink-0 opacity-0 group-hover:opacity-60 transition-opacity" />
                </button>
              )}
              {currentSession?.channelInfo && (
                <span className="inline-flex items-center gap-1 shrink-0 text-[11px] text-blue-500 bg-blue-500/10 px-1.5 py-0.5 rounded">
                  <ChannelIcon channelId={currentSession.channelInfo.channelId} />
                  {currentSession.channelInfo.channelId}
                  {currentSession.channelInfo.senderName && (
                    <span className="text-blue-400">· {currentSession.channelInfo.senderName}</span>
                  )}
                </span>
              )}
              {currentSession?.origin?.kind === "cron" && (
              <IconTip label={t("chat.scheduledOrigin", { name: currentSession.origin.label })}>
                <button
                  type="button"
                  className="inline-flex max-w-[180px] shrink-0 items-center gap-1 rounded bg-amber-500/10 px-1.5 py-0.5 text-[11px] text-amber-600 transition-colors hover:bg-amber-500/20 dark:text-amber-400"
                  onClick={() => requestCronTaskFocus(currentSession.origin!.id)}
                >
                  <Timer className="h-3 w-3 shrink-0" />
                  <span className="truncate">{currentSession.origin.label}</span>
                </button>
              </IconTip>
            )}
            {currentSession?.incognito && (
                <span className={INCOGNITO_BADGE_LABEL_CLASSES}>
                  <Ghost className="h-3 w-3" strokeWidth={1.75} />
                  {t("chat.incognito")}
                </span>
              )}
              {shouldShowWorkingDirChip && workingDirChip}
            </>
          )}
        </div>
        {/* Anchors the drop-downs to the group's right edge, matching the lane
            the conversation reserves for them. */}
        <div className="relative flex shrink-0 items-center gap-1" data-tauri-drag-region>
          {showIncognitoToggle && (
            <IncognitoToggle
              sessionId={null}
              enabled={incognitoEnabled}
              saving={incognitoSaving}
              disabledReason={incognitoDisabledReason}
              variant="titlebar"
              showLabel={false}
              onChange={onIncognitoChange}
            />
          )}
          {currentSessionId && onScheduleSession && (
            <IconTip label={t("cron.scheduleSession")}>
              <button
                type="button"
                aria-label={t("cron.scheduleSession")}
                className={TITLE_BAR_ICON_BUTTON}
                onClick={() => onScheduleSession(currentSessionId)}
              >
                <Timer className="h-4 w-4" />
              </button>
            </IconTip>
          )}
          {/* In-session Search Button */}
          {currentSessionId && onOpenSearch && (
            <IconTip label={t("chat.sessionSearch")}>
              <button
                type="button"
                aria-label={t("chat.sessionSearch")}
                className={cn(TITLE_BAR_ICON_BUTTON, searchOpen && TITLE_BAR_ICON_BUTTON_ACTIVE)}
                onClick={onOpenSearch}
              >
                <Search className="h-4 w-4" />
              </button>
            </IconTip>
          )}
          {/* Export Button — open the export-conversation dialog. */}
          {currentSessionId && (
            <IconTip label={t("chat.exportSession.menuItem")}>
              <button
                type="button"
                aria-label={t("chat.exportSession.menuItem")}
                className={TITLE_BAR_ICON_BUTTON}
                onClick={() => setExportOpen(true)}
              >
                <Share2 className="h-4 w-4" />
              </button>
            </IconTip>
          )}
          {/* Handover Button — push the current session to an IM chat. */}
          {onOpenHandover && currentSessionId && (
            <IconTip label={t("chat.handover.button")}>
              <button
                type="button"
                aria-label={t("chat.handover.button")}
                className={TITLE_BAR_ICON_BUTTON}
                onClick={() => onOpenHandover(currentSessionId)}
              >
                <Send className="h-4 w-4" />
              </button>
            </IconTip>
          )}
          {/* Not `relative` — the menus position against the action group. */}
          <div>
            <IconTip label={t("chat.sessionStatus")}>
              <button
                type="button"
                aria-label={t("chat.sessionStatus")}
                aria-pressed={showStatus}
                className={cn(TITLE_BAR_ICON_BUTTON, showStatus && TITLE_BAR_ICON_BUTTON_ACTIVE)}
                onClick={() => setStatusPinned((v) => !v)}
              >
                <BarChart3 className="h-4 w-4" />
              </button>
            </IconTip>
            <FloatingMenu
              open={showStatus}
              positionClassName="top-full right-0 mt-1.5"
              originClassName="origin-top-right"
              className="ha-menu-from-top w-[316px] max-w-[calc(100cqw-24px)] max-h-[calc(100vh-72px)] overflow-y-auto p-3.5"
              onEscapeKeyDown={() => setStatusPinned(false)}
              onClick={(e) => e.stopPropagation()}
            >
              <div className="space-y-2 text-xs">
                {/* App version */}
                <div className="flex items-center justify-between gap-2">
                  <span className="text-muted-foreground">🖥️ Hope Agent</span>
                  <span className="font-medium text-foreground tabular-nums">v{appVersion}</span>
                </div>
                <div className="border-t border-border" />
                {currentSessionId && memoryPolicy && (
                  <>
                    <div className="space-y-2">
                      <div className="flex items-center justify-between gap-2">
                        <span className="font-medium text-foreground">
                          🧠 {t("chat.memoryPolicy.title")}
                        </span>
                        {memoryPolicySaving && <Loader2 className="h-3 w-3 animate-spin" />}
                      </div>
                      <label className="flex items-center justify-between gap-3 text-[11px]">
                        <span className="text-muted-foreground">{t("chat.memoryPolicy.use")}</span>
                        <select
                          value={memoryPolicy.useMemories}
                          disabled={memoryPolicySaving || !!currentSession?.incognito}
                          onChange={(event) =>
                            void updateMemoryPolicy({
                              useMemories: event.target.value as SessionMemoryPolicyValue,
                            })
                          }
                          className="h-7 rounded border border-input bg-background px-1.5 text-[11px] text-foreground"
                        >
                          <option value="inherit">{t("chat.memoryPolicy.inherit")}</option>
                          <option value="allow">{t("chat.memoryPolicy.allow")}</option>
                          <option value="deny">{t("chat.memoryPolicy.deny")}</option>
                        </select>
                      </label>
                      <label className="flex items-center justify-between gap-3 text-[11px]">
                        <span className="text-muted-foreground">
                          {t("chat.memoryPolicy.contribute")}
                        </span>
                        <select
                          value={memoryPolicy.contributeToMemories}
                          disabled={memoryPolicySaving || !!currentSession?.incognito}
                          onChange={(event) =>
                            void updateMemoryPolicy({
                              contributeToMemories: event.target.value as SessionMemoryPolicyValue,
                            })
                          }
                          className="h-7 rounded border border-input bg-background px-1.5 text-[11px] text-foreground"
                        >
                          <option value="inherit">{t("chat.memoryPolicy.inherit")}</option>
                          <option value="allow">{t("chat.memoryPolicy.allow")}</option>
                          <option value="deny">{t("chat.memoryPolicy.deny")}</option>
                        </select>
                      </label>
                      <p className="text-[10px] leading-4 text-muted-foreground">
                        {currentSession?.incognito
                          ? t("chat.memoryPolicy.incognito")
                          : t("chat.memoryPolicy.desc")}
                      </p>
                      <button
                        type="button"
                        disabled={coreMemoryReloading || !!currentSession?.incognito}
                        onClick={() => void reloadCoreMemory()}
                        className="inline-flex h-7 w-full items-center justify-center gap-1.5 rounded border border-border bg-background px-2 text-[11px] text-muted-foreground transition-colors hover:text-foreground disabled:pointer-events-none disabled:opacity-50"
                      >
                        <RefreshCw
                          className={cn("h-3 w-3", coreMemoryReloading && "animate-spin")}
                        />
                        {t("chat.memoryPolicy.reloadCore")}
                      </button>
                    </div>
                    <div className="border-t border-border" />
                  </>
                )}
                {/* Model + Auth */}
                {(() => {
                  const modelLabel = currentModel
                    ? `${currentModel.providerName}/${currentModel.modelName || currentModel.modelId}`
                    : activeModel?.modelId || "—"
                  const apiType = currentModel?.apiType || "—"
                  const authLabel = apiType === "codex" ? "oauth" : "api-key"
                  return (
                    <>
                      <div className="flex items-start gap-2">
                        <span className="text-muted-foreground shrink-0">
                          🧠 {t("chat.statusModel")}
                        </span>
                        <span className="font-medium text-foreground text-right ml-auto">
                          {modelLabel}
                        </span>
                      </div>
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-muted-foreground">🔑 {t("chat.statusAuth")}</span>
                        <span className="font-medium text-foreground">{authLabel}</span>
                      </div>
                    </>
                  )
                })()}
                {/* Context window usage. See `getContextUsageTokens` for the
                 *  cumulative-vs-last-round rule. */}
                {(() => {
                  const usage =
                    contextUsageOverride ??
                    (currentModel
                      ? computeContextUsage(messages, currentModel.contextWindow)
                      : null)
                  if (!usage) return null
                  const { usedTokens, usedK, ctxK, pct } = usage
                  const barColor = contextUsageBarClass(pct)
                  return (
                    <div className="space-y-1.5">
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-muted-foreground">📚 {t("chat.statusContext")}</span>
                        <span className="font-medium text-foreground tabular-nums">
                          {usedK}k/{ctxK}k ({pct}%)
                        </span>
                      </div>
                      <div className="h-1.5 w-full bg-secondary rounded-full overflow-hidden">
                        <div
                          className={`h-full rounded-full transition-all duration-300 ${barColor}`}
                          style={{ width: `${Math.min(pct, 100)}%` }}
                        />
                      </div>
                      {currentSessionId && usedTokens > 0 && (
                        <button
                          className="w-full mt-1 px-2 py-1 text-[11px] rounded-md border border-border/50 text-muted-foreground hover:text-foreground hover:bg-secondary/60 transition-colors disabled:opacity-50"
                          disabled={compacting || loading}
                          onClick={async () => {
                            if (!currentSessionId) return
                            try {
                              const result = await onCompactContext?.()
                              if (!result) return
                              if (compactToastTimer.current) clearTimeout(compactToastTimer.current)
                              setCompactToast({
                                success: true,
                                message: compactResultMessage(t, result),
                              })
                              compactToastTimer.current = setTimeout(
                                () => setCompactToast(null),
                                3000,
                              )
                              if (result.messagesAffected > 0) {
                                setStatusPinned(false)
                              }
                            } catch (e) {
                              logger.error("ui", "ChatTitleBar::compact", "Compact failed", e)
                              if (compactToastTimer.current) clearTimeout(compactToastTimer.current)
                              setCompactToast({ success: false, message: t("chat.compactFailed") })
                              compactToastTimer.current = setTimeout(
                                () => setCompactToast(null),
                                3000,
                              )
                            }
                          }}
                        >
                          {compacting ? t("chat.compacting") : t("chat.compactNow")}
                        </button>
                      )}
                      {/* View context breakdown */}
                      <button
                        className="w-full mt-1 px-2 py-1 text-[11px] rounded-md border border-border/50 text-muted-foreground hover:text-foreground hover:bg-secondary/60 transition-colors flex items-center justify-center gap-1"
                        onClick={async () => {
                          if (!currentSessionId) return
                          try {
                            const result = await runViewContext(currentSessionId, currentAgentId)
                            setStatusPinned(false)
                            onCommandAction?.(result)
                          } catch (e) {
                            logger.error(
                              "ui",
                              "ChatTitleBar::viewContext",
                              "View context failed",
                              e,
                            )
                          }
                        }}
                      >
                        <BarChart3 className="h-3 w-3" />
                        {t("chat.viewContext", "View context")}
                      </button>
                    </div>
                  )
                })()}
                {/* Cache info (Anthropic) */}
                {(() => {
                  const cache = computeCacheStats(messages)
                  if (!cache) return null
                  const { created, read, lastInput } = cache
                  return (
                    <div className="space-y-1">
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-muted-foreground">
                          🗄️ {t("chat.statusCache")} · {t("chat.statusCumulative")}
                        </span>
                        <span className="font-medium text-foreground tabular-nums">
                          {formatCacheUsageDisplay({
                            created,
                            read,
                            writeLabel: t("chat.statusCacheWrite"),
                            hitLabel: t("chat.statusCacheHit"),
                          })}
                        </span>
                      </div>
                      {lastInput != null && (
                        <div className="flex items-center justify-between gap-2 text-[11px]">
                          <span className="text-muted-foreground">
                            {t("chat.lastRoundInputTokens")}
                          </span>
                          <span className="font-medium text-foreground tabular-nums">
                            {formatCompactTokenCount(lastInput)}
                          </span>
                        </div>
                      )}
                    </div>
                  )
                })()}
                <div className="border-t border-border" />
                {/* Agent */}
                <div className="flex items-center justify-between gap-2">
                  <span className="text-muted-foreground">🤖 {t("chat.statusAgent")}</span>
                  <span className="font-medium text-foreground">
                    {agentName || t("chat.mainAgent")}
                  </span>
                </div>
                {/* Session */}
                <div className="flex items-start gap-2">
                  <span className="text-muted-foreground shrink-0">
                    🧵 {t("chat.statusSession")}
                  </span>
                  <span className="font-medium text-foreground text-right ml-auto truncate max-w-[160px]">
                    {currentSessionId
                      ? (() => {
                          const sess = sessions.find((s) => s.id === currentSessionId)
                          return sess?.title || currentSessionId.slice(0, 8)
                        })()
                      : t("chat.statusNewSession")}
                  </span>
                </div>
                {/* Session ID */}
                {currentSessionId && (
                  <div className="flex items-center justify-between gap-2 overflow-hidden">
                    <span className="text-muted-foreground shrink-0">
                      🆔 {t("chat.statusSessionId")}
                    </span>
                    <IconTip label={sessionIdCopied ? t("chat.copied") : t("chat.copy")}>
                      <div
                        role="button"
                        tabIndex={0}
                        className={cn(
                          "flex items-center gap-1.5 ml-auto overflow-hidden cursor-pointer transition-colors group",
                          sessionIdCopied
                            ? "text-green-600 dark:text-green-500"
                            : "text-muted-foreground/80 hover:text-foreground",
                        )}
                        onClick={handleCopySessionId}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" || e.key === " ") {
                            e.preventDefault()
                            handleCopySessionId()
                          }
                        }}
                      >
                        <span className="font-mono text-[11px] truncate select-all">
                          {currentSessionId}
                        </span>
                        {sessionIdCopied ? (
                          <Check className="h-3.5 w-3.5 shrink-0" />
                        ) : (
                          <Copy className="h-3.5 w-3.5 shrink-0 opacity-70 group-hover:opacity-100 transition-opacity" />
                        )}
                      </div>
                    </IconTip>
                  </div>
                )}
                {/* Message count */}
                <div className="flex items-center justify-between gap-2">
                  <span className="text-muted-foreground">
                    📊 {t("chat.statusMessages", { count: messages.length })}
                  </span>
                </div>
                <div className="border-t border-border" />
                {/* Runtime: Thinking */}
                <div className="flex items-center justify-between gap-2">
                  <span className="text-muted-foreground">⚙️ {t("chat.statusThinking")}</span>
                  <span className="font-medium text-foreground">
                    {t(`effort.${reasoningEffort}`)}
                  </span>
                </div>
                {/* Updated */}
                {currentSessionId &&
                  (() => {
                    const sess = sessions.find((s) => s.id === currentSessionId)
                    if (!sess) return null
                    return (
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-muted-foreground">🕒 {t("chat.statusUpdated")}</span>
                        <span className="font-medium text-foreground tabular-nums">
                          {formatMessageTime(sess.updatedAt)}
                        </span>
                      </div>
                    )
                  })()}
                {/* View System Prompt */}
                {onViewSystemPrompt && (
                  <>
                    <div className="border-t border-border" />
                    <button
                      className="w-full px-2 py-1 text-[11px] rounded-md border border-border/50 text-muted-foreground hover:text-foreground hover:bg-secondary/60 transition-colors disabled:opacity-50 flex items-center justify-center gap-1.5"
                      disabled={systemPromptLoading}
                      onClick={() => {
                        onViewSystemPrompt()
                        setStatusPinned(false)
                      }}
                    >
                      {systemPromptLoading ? (
                        <Loader2 className="h-3 w-3 animate-spin" />
                      ) : (
                        <FileText className="h-3 w-3" />
                      )}
                      {t("chat.viewSystemPrompt")}
                    </button>
                  </>
                )}
                {onOpenWorkspace && (
                  <>
                    <div className="border-t border-border" />
                    <button
                      type="button"
                      className="flex h-8 w-full items-center justify-center gap-1.5 rounded-md bg-secondary/60 px-2 text-[11px] font-medium text-foreground transition-colors hover:bg-secondary"
                      onClick={() => {
                        onOpenWorkspace()
                        setStatusPinned(false)
                      }}
                    >
                      <LayoutDashboard className="h-3.5 w-3.5" />
                      {t("workspace.panelTitle")}
                    </button>
                  </>
                )}
              </div>
            </FloatingMenu>
            <FloatingMenu
              open={compactToast !== null}
              positionClassName="top-full right-0 mt-1.5"
              originClassName="origin-top-right"
              className={cn(
                "ha-menu-from-top whitespace-nowrap px-2.5 py-1.5 text-xs",
                compactToast?.success === false &&
                  "border-destructive/30 bg-destructive/10 text-destructive",
              )}
            >
              {compactToast ? (
                <div className="flex items-center gap-1.5">
                  {compactToast.success ? (
                    <Check className="h-3 w-3 text-green-500" />
                  ) : (
                    <X className="h-3 w-3" />
                  )}
                  {compactToast.message}
                </div>
              ) : null}
            </FloatingMenu>
          </div>
          {onToggleTerminal && (
            <IconTip
              label={`${terminalOpen ? t("terminal.hide", "隐藏终端") : t("terminal.show", "显示终端")} (⌘/Ctrl+J)`}
            >
              <button
                type="button"
                aria-label={`${terminalOpen ? t("terminal.hide", "隐藏终端") : t("terminal.show", "显示终端")} (⌘/Ctrl+J)`}
                aria-pressed={terminalOpen}
                className={cn(TITLE_BAR_ICON_BUTTON, terminalOpen && TITLE_BAR_ICON_BUTTON_ACTIVE)}
                onClick={onToggleTerminal}
              >
                <SquareTerminal className="h-4 w-4" />
              </button>
            </IconTip>
          )}
          {(workbenchCollapsed || !hasWorkbench) &&
            workbenchLaunchItems.length > 0 &&
            onExpandWorkbench && (
              <WorkbenchOpenButton
                tabs={workbenchTabs}
                launchItems={workbenchLaunchItems}
                onOpen={onExpandWorkbench}
                onOpenPanel={(panelId) => onOpenWorkbenchPanel?.(panelId)}
              />
            )}
          {!workbenchHeaderVisible && sidebarToggle}
        </div>
      </div>
      {/* Gated on a docked panel, not on tabs: a floating Browser / Mac mirror
          still lists a tab, and a strip with no surface under it is unusable. */}
      {hasWorkbench && onCollapseWorkbench && (
        <WorkbenchHeader
          width={workbenchWidth}
          layoutMode={workbenchLayoutMode}
          collapsed={workbenchCollapsed}
          resizing={workbenchResizing}
          maximized={workbenchMaximized}
          tabs={workbenchTabs}
          launchItems={workbenchLaunchItems}
          activeId={activeWorkbenchTabId ?? null}
          onSelect={(id) => onSelectWorkbenchTab?.(id)}
          onOpen={(id) => onOpenWorkbenchPanel?.(id)}
          onCloseTab={(id) => onCloseWorkbenchTab?.(id)}
          onReorder={(source, target) => onReorderWorkbenchTabs?.(source, target)}
          onToggleTabWindow={(id) => onToggleWorkbenchTabWindow?.(id)}
          onToggleMaximize={onToggleWorkbenchMaximize}
          onCloseWorkbench={onCollapseWorkbench}
          trailingAction={workbenchHeaderVisible && sidebarToggle}
        />
      )}
      {currentSessionId && exportOpen && (
        <ExportSessionDialog
          open={exportOpen}
          onOpenChange={setExportOpen}
          sessionId={currentSessionId}
          sessionTitle={sessions.find((s) => s.id === currentSessionId)?.title ?? null}
        />
      )}
    </div>
  )
}

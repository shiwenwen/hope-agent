import { Fragment, useEffect, useId, useMemo, useRef, useState } from "react"
import type { KeyboardEvent, ReactNode, RefObject } from "react"
import { useTranslation } from "react-i18next"
import { FolderPlus, Loader2, Search, SquarePen, X } from "lucide-react"
import { Dialog, DialogClose, DialogContent, DialogTitle } from "@/components/ui/dialog"
import { usePortalScope } from "@/components/ui/portal-scope-context"
import { RadioPills } from "@/components/ui/radio-pills"
import { SearchInput } from "@/components/ui/search-input"
import { IconTip } from "@/components/ui/tooltip"
import { parseHighlightTerms } from "@/lib/inlineHighlight"
import { isMacPlatform } from "@/lib/platform"
import { cn } from "@/lib/utils"
import type { ProjectMeta } from "@/types/project"
import { TITLE_BAR_ICON_BUTTON } from "../titleBarStyles"
import { recentSearchSessions, type SessionSearchScope } from "./sessionListModel"
import SearchResultItem from "./SearchResultItem"
import type { ChatSidebarProps, SidebarDisplayMode } from "./types"
import { useSessionSearch } from "./useSessionSearch"

interface SearchPanelProps extends Pick<
  ChatSidebarProps,
  "sessions" | "readableSessionId" | "agents" | "onSwitchSession" | "onAddProject"
> {
  projects: ProjectMeta[]
  displayMode: SidebarDisplayMode
  revision: number
  onNewChat?: () => void
  formatRelativeTime: (dateStr: string) => string
  onOpenChange: (open: boolean) => void
}

interface SessionSearchDialogProps extends SearchPanelProps {
  open: boolean
  triggerRef: RefObject<HTMLButtonElement | null>
}

export default function SessionSearchDialog({
  open,
  triggerRef,
  ...props
}: SessionSearchDialogProps) {
  const { t } = useTranslation()
  const active = usePortalScope()?.active ?? true
  const previousFocus = useRef<HTMLElement | null>(null)
  const { onOpenChange } = props

  useEffect(() => {
    if (!active && open) onOpenChange(false)
  }, [active, open, onOpenChange])

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        showCloseButton={false}
        aria-describedby={undefined}
        overlayClassName="bg-black/25 dark:bg-black/40"
        className="top-[46%] flex h-[min(460px,76dvh)] w-[calc(100vw-2rem)] max-w-[660px] flex-col gap-0 overflow-hidden rounded-2xl bg-surface-panel p-0 shadow-2xl duration-150 sm:rounded-2xl"
        onOpenAutoFocus={() => {
          previousFocus.current =
            document.activeElement instanceof HTMLElement ? document.activeElement : null
        }}
        onCloseAutoFocus={(event) => {
          event.preventDefault()
          const previous = previousFocus.current
          const target =
            previous?.isConnected && previous !== document.body ? previous : triggerRef.current
          target?.focus({ preventScroll: true })
        }}
        onEscapeKeyDown={(event) => {
          if (event.isComposing || event.keyCode === 229) event.preventDefault()
        }}
      >
        <DialogTitle className="sr-only">{t("chat.searchConversations")}</DialogTitle>
        <SearchPanel {...props} />
      </DialogContent>
    </Dialog>
  )
}

interface SearchOption {
  key: string
  group: string
  content: ReactNode
  run: () => void
}

// Mounted inside the portal so closing the dialog discards its query and pending requests.
function SearchPanel({
  sessions,
  readableSessionId,
  displayMode,
  agents,
  projects,
  revision,
  onNewChat,
  onAddProject,
  onSwitchSession,
  onOpenChange,
  formatRelativeTime,
}: SearchPanelProps) {
  const { t } = useTranslation()
  const listId = useId()
  const inputRef = useRef<HTMLInputElement>(null)
  const listRef = useRef<HTMLDivElement>(null)
  const [value, setValue] = useState("")
  const [scope, setScope] = useState<SessionSearchScope>("all")
  const [index, setIndex] = useState(0)
  const query = value.trim()
  const page = useSessionSearch(query, scope, revision)
  const searching = !!query && !page

  // Keep snippet rendering off the keyboard and pointer navigation path.
  const options = useMemo(() => {
    const items: SearchOption[] = []
    const projectsById = new Map(projects.map((project) => [project.id, project]))
    const agentsById =
      displayMode === "detailed" ? new Map(agents.map((agent) => [agent.id, agent])) : null
    if (query) {
      const sessionsById = new Map(sessions.map((session) => [session.id, session]))
      const highlightTerms = parseHighlightTerms(query)
      for (const result of page?.results ?? []) {
        const session = sessionsById.get(result.sessionId)
        const projectId = result.projectId ?? session?.projectId
        const isTitle = result.matchKind === "title"
        items.push({
          key: `${result.sessionId}-${result.matchKind}-${result.messageId}`,
          group: isTitle ? t("chat.searchTitles") : t("chat.searchMessages"),
          content: (
            <SearchResultItem
              result={result}
              session={session}
              project={projectId ? projectsById.get(projectId) : undefined}
              agent={agentsById?.get(result.agentId)}
              formatRelativeTime={formatRelativeTime}
            />
          ),
          run: () =>
            isTitle
              ? onSwitchSession(result.sessionId)
              : onSwitchSession(result.sessionId, {
                  targetMessageId: result.messageId,
                  highlightTerms,
                }),
        })
      }
      return items
    }

    if (scope === "all" && onNewChat && agents.length > 0) {
      items.push({
        key: "new-chat",
        group: t("chat.searchQuickActions"),
        content: (
          <>
            <SquarePen className="size-4 shrink-0" />
            <span className="flex-1 truncate">{t("chat.newChat")}</span>
            <kbd className="rounded-md bg-foreground/10 px-1.5 font-sans text-xs text-muted-foreground">
              {isMacPlatform() ? "⌘N" : "Ctrl+N"}
            </kbd>
          </>
        ),
        run: onNewChat,
      })
    }
    if (scope === "all" && onAddProject) {
      items.push({
        key: "new-project",
        group: t("chat.searchQuickActions"),
        content: (
          <>
            <FolderPlus className="size-4 shrink-0" />
            <span className="truncate">{t("project.newProject")}</span>
          </>
        ),
        run: onAddProject,
      })
    }
    for (const session of recentSearchSessions(sessions, scope)) {
      items.push({
        key: session.id,
        group: t("project.overview.recentSessions"),
        content: (
          <SearchResultItem
            session={session}
            readableSessionId={readableSessionId}
            project={session.projectId ? projectsById.get(session.projectId) : undefined}
            agent={agentsById?.get(session.agentId)}
            formatRelativeTime={formatRelativeTime}
          />
        ),
        run: () => onSwitchSession(session.id),
      })
    }
    return items
  }, [
    agents,
    displayMode,
    formatRelativeTime,
    onAddProject,
    onNewChat,
    onSwitchSession,
    page,
    projects,
    query,
    readableSessionId,
    scope,
    sessions,
    t,
  ])

  const selected = index < options.length ? index : 0

  function resetSelection() {
    setIndex(0)
    if (listRef.current) listRef.current.scrollTop = 0
  }

  function run(action: () => void) {
    onOpenChange(false)
    action()
  }

  function handleKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return
    if (event.metaKey || event.ctrlKey) {
      const key = event.key.toLowerCase()
      if (event.altKey || (key !== "f" && (key !== "n" || event.shiftKey))) return
      event.preventDefault()
      event.stopPropagation()
      if (key === "f") {
        inputRef.current?.focus()
        inputRef.current?.select()
      } else if (onNewChat && !event.repeat && agents.length > 0) {
        run(onNewChat)
      }
      return
    }
    if (event.target !== inputRef.current || !options.length) return
    if (event.key === "Enter") {
      event.preventDefault()
      run(options[selected].run)
    } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault()
      const step = event.key === "ArrowDown" ? 1 : -1
      const next = (selected + step + options.length) % options.length
      setIndex(next)
      document.getElementById(`${listId}-${next}`)?.scrollIntoView?.({ block: "nearest" })
    }
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col" onKeyDown={handleKeyDown}>
      <div className="flex h-14 shrink-0 items-center gap-3 border-b px-4">
        <Search className="size-[18px] shrink-0 text-muted-foreground" />
        <SearchInput
          ref={inputRef}
          role="combobox"
          aria-label={t("chat.searchConversations")}
          aria-expanded="true"
          aria-controls={listId}
          aria-autocomplete="list"
          aria-activedescendant={options.length ? `${listId}-${selected}` : undefined}
          placeholder={t("chat.searchPlaceholder")}
          className="h-full min-w-0 flex-1 bg-transparent px-0 text-base hover:bg-transparent"
          value={value}
          onChange={(event) => {
            setValue(event.target.value)
            resetSelection()
          }}
        />
        {value && (
          <IconTip label={t("common.clear")}>
            <button
              type="button"
              className={TITLE_BAR_ICON_BUTTON}
              aria-label={t("common.clear")}
              onClick={() => {
                setValue("")
                resetSelection()
                inputRef.current?.focus()
              }}
            >
              <X className="size-4" />
            </button>
          </IconTip>
        )}
        <DialogClose
          aria-label={t("common.close")}
          className="rounded-md bg-foreground/5 px-1.5 py-0.5 text-xs text-muted-foreground hover:bg-foreground/10"
        >
          Esc
        </DialogClose>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-1.5" ref={listRef}>
        {page?.truncated && (
          <p className="px-3 py-2 text-xs text-muted-foreground">
            {t("chat.searchTruncatedHint", { count: options.length })}
          </p>
        )}
        {!options.length && (
          <div
            role="status"
            className="flex h-full items-center justify-center gap-2 text-sm text-muted-foreground"
          >
            {searching && <Loader2 className="size-4 animate-spin" />}
            {searching
              ? t("chat.searching")
              : page?.results === null
                ? t("chat.searchFailed")
                : query
                  ? t("chat.noSearchResults")
                  : t("chat.noMatchingSessions")}
          </div>
        )}
        <div
          id={listId}
          role="listbox"
          aria-label={t("chat.searchConversations")}
          aria-busy={searching}
        >
          {options.map((option, i) => (
            <Fragment key={option.key}>
              {options[i - 1]?.group !== option.group && (
                <div
                  role="presentation"
                  className="px-3 pb-1 pt-2 text-xs font-medium text-muted-foreground"
                >
                  {option.group}
                </div>
              )}
              <div
                role="option"
                id={`${listId}-${i}`}
                aria-selected={selected === i}
                className={cn(
                  "flex min-h-9 cursor-pointer items-center gap-2.5 rounded-lg px-3 py-2 text-sm",
                  selected === i && "bg-foreground/10",
                )}
                onPointerMove={() => setIndex(i)}
                onMouseDown={(event) => event.preventDefault()}
                onClick={() => run(option.run)}
              >
                {option.content}
              </div>
            </Fragment>
          ))}
        </div>
      </div>
      <div className="shrink-0 border-t p-2">
        <RadioPills<SessionSearchScope>
          layout="wrap"
          className="flex-nowrap gap-1 overflow-x-auto scrollbar-none"
          itemClassName="shrink-0 rounded-lg px-3 text-[13px] aria-checked:bg-foreground/10 aria-[checked=false]:bg-transparent aria-[checked=false]:hover:bg-foreground/5"
          ariaLabel={t("chat.searchScope")}
          value={scope}
          options={[
            { value: "all", label: t("chat.filterAll") },
            { value: "regular", label: t("chat.filterSessions") },
            { value: "subagent", label: t("chat.filterSubagent") },
            { value: "channel", label: t("chat.filterChannel") },
          ]}
          onChange={(next) => {
            setScope(next)
            resetSelection()
            inputRef.current?.focus()
          }}
        />
      </div>
    </div>
  )
}

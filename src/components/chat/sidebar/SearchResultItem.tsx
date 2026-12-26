import { MessageCircle, Network } from "lucide-react"
import { useTranslation } from "react-i18next"
import { AgentAvatarBadge } from "@/components/common/AgentSelectDisplay"
import ChannelIcon from "@/components/common/ChannelIcon"
import { recenterHighlightedSnippet, renderHighlightedSnippet } from "@/lib/highlight"
import { channelUnreadCount, desktopUnreadCount } from "@/lib/unread"
import type { AgentSummaryForSidebar, SessionMeta, SessionSearchResult } from "@/types/chat"
import type { ProjectMeta } from "@/types/project"
import ProjectIcon from "../project/ProjectIcon"

interface SearchResultItemProps {
  session?: SessionMeta
  readableSessionId?: string | null
  result?: SessionSearchResult
  project?: ProjectMeta
  agent?: AgentSummaryForSidebar
  formatRelativeTime: (dateStr: string) => string
}

/** Recents and title hits share a single line. Body hits add the matching excerpt. */
export default function SearchResultItem({
  session,
  readableSessionId = null,
  result,
  project,
  agent,
  formatRelativeTime,
}: SearchResultItemProps) {
  const { t } = useTranslation()
  const channel = result?.channelType ?? session?.channelInfo?.channelId
  const parent = result?.parentSessionId ?? session?.parentSessionId
  const title = result?.sessionTitle?.trim() || session?.title?.trim() || t("chat.untitledSession")
  const timestamp = result?.timestamp ?? session?.updatedAt
  const unread =
    !result &&
    session &&
    (desktopUnreadCount(session, readableSessionId) ||
      channelUnreadCount(session, readableSessionId))
  const snippet = result?.contentSnippet
    ? renderHighlightedSnippet(recenterHighlightedSnippet(result.contentSnippet))
    : null

  return (
    <>
      <span className="flex size-4 shrink-0 items-center justify-center text-muted-foreground">
        {unread ? (
          <>
            <span
              className={
                channel ? "size-2 rounded-full bg-sky-500" : "size-2 rounded-full bg-destructive"
              }
            />
            <span className="sr-only">
              {t(channel ? "chat.channelUnreadStatus" : "chat.unreadStatus")}
            </span>
          </>
        ) : channel ? (
          <>
            <ChannelIcon channelId={channel} className="size-4" />
            <span className="sr-only">{channel}</span>
          </>
        ) : parent ? (
          <>
            <Network className="size-4" />
            <span className="sr-only">{t("chat.filterSubagent")}</span>
          </>
        ) : agent ? (
          <AgentAvatarBadge agent={agent} size="xs" />
        ) : (
          <MessageCircle className="size-4" />
        )}
      </span>
      <span className="min-w-0 flex-1">
        <span className="flex items-center gap-3">
          <span className="min-w-0 flex-1 truncate">
            {result?.matchKind === "title" && snippet ? snippet : title}
          </span>
          {(project || agent) && (
            <span className="flex max-w-[30%] items-center gap-1 truncate text-xs text-muted-foreground">
              {project?.logo && <ProjectIcon project={project} size="xs" />}
              <span className="truncate">{project?.name ?? agent?.name}</span>
            </span>
          )}
          {timestamp && (
            <time
              dateTime={timestamp}
              className="min-w-14 shrink-0 text-end text-xs text-muted-foreground"
            >
              {formatRelativeTime(timestamp)}
            </time>
          )}
        </span>
        {result?.matchKind === "message" && snippet && (
          <span className="mt-0.5 line-clamp-2 break-words text-xs leading-5 text-muted-foreground">
            {snippet}
          </span>
        )}
      </span>
    </>
  )
}

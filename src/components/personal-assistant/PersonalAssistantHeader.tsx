import type { ComponentProps } from "react"
import { ListTodo, MoreHorizontal, Search, Settings } from "lucide-react"
import { useTranslation } from "react-i18next"
import { WorkbenchHeader, WorkbenchOpenButton } from "@/components/chat/workbench/WorkbenchHeader"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { IconTip } from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"
import { PersonalAssistantAvatar } from "./PersonalAssistantAvatar"
import type { AssistantProfile } from "./usePersonalAssistant"

export function PersonalAssistantHeader({
  profile,
  attentionCount,
  itemsOpen,
  onOpenSettings,
  onToggleItems,
  onSearch,
  workbench,
}: {
  profile: AssistantProfile | null
  attentionCount: number
  itemsOpen: boolean
  onOpenSettings: () => void
  onToggleItems: () => void
  onSearch: () => void
  workbench: ComponentProps<typeof WorkbenchHeader> & {
    docked: boolean
    onExpand: () => void
  }
}) {
  const { t } = useTranslation()
  const { docked, onExpand, ...workbenchHeader } = workbench
  const hasWorkbench = docked && workbench.tabs.length > 0
  return (
    <div
      className="conversation-toolbar-clearance flex h-10 shrink-0 bg-surface-sidebar"
      data-tauri-drag-region
    >
      <header
        className={cn(
          "flex min-w-0 flex-1 items-center gap-2 px-3",
          hasWorkbench && !workbench.collapsed && workbench.layoutMode === "stage" && "hidden",
        )}
        data-tauri-drag-region
      >
        <Button
          variant="ghost"
          className="h-auto min-w-0 shrink justify-start gap-3 px-1 py-0.5"
          onClick={onOpenSettings}
          aria-label={t("personalAssistant.settings.title")}
        >
          <PersonalAssistantAvatar avatar={profile?.avatar} className="size-6" />
          <span className="truncate text-sm font-medium">{profile?.name || "Hope"}</span>
        </Button>
        <div className="ml-auto flex shrink-0 items-center gap-1">
          {attentionCount > 0 && (
            <Button
              variant="ghost"
              size="sm"
              aria-label={`${t("personalAssistant.items")} ${attentionCount}`}
              aria-expanded={itemsOpen}
              onClick={onToggleItems}
            >
              <ListTodo className="mr-1.5 h-4 w-4" />
              {t("personalAssistant.items")}
              <span className="ml-1.5 rounded-full bg-destructive px-1.5 text-xs text-white">
                {attentionCount}
              </span>
            </Button>
          )}
          <DropdownMenu>
            <IconTip label={t("chat.moreActions")}>
              <DropdownMenuTrigger asChild>
                <Button variant="ghost" size="icon" aria-label={t("chat.moreActions")}>
                  <MoreHorizontal className="h-4 w-4" />
                </Button>
              </DropdownMenuTrigger>
            </IconTip>
            <DropdownMenuContent variant="floating" align="end">
              <DropdownMenuItem onSelect={onSearch}>
                <Search className="mr-2 h-4 w-4" />
                {t("common.search")}
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={onToggleItems}>
                <ListTodo className="mr-2 h-4 w-4" />
                {t("personalAssistant.items")}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
          <IconTip label={t("personalAssistant.settings.title")}>
            <Button
              variant="ghost"
              size="icon"
              aria-label={t("personalAssistant.settings.title")}
              onClick={onOpenSettings}
            >
              <Settings className="h-4 w-4" />
            </Button>
          </IconTip>
          {(workbench.collapsed || !hasWorkbench) && workbench.launchItems.length > 0 && (
            <WorkbenchOpenButton
              tabs={workbench.tabs}
              launchItems={workbench.launchItems}
              onOpen={onExpand}
              onOpenPanel={workbench.onOpen}
            />
          )}
        </div>
      </header>
      {hasWorkbench && <WorkbenchHeader {...workbenchHeader} />}
    </div>
  )
}

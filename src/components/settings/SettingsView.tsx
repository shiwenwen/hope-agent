import { lazy, Suspense, useEffect, useState } from "react"
import { useTranslation } from "react-i18next"
import { cn } from "@/lib/utils"
import { Button } from "@/components/ui/button"
import { useDesktopUpdateStore } from "@/hooks/useDesktopUpdateStore"
import { useDraftSkillsStore } from "@/hooks/useDraftSkillsStore"
import {
  ArrowLeft,
  Bot,
  Brain,
  CircleHelp,
  Code,
  Compass,
  Library,
  Palette,
  Globe,
  Info,
  MessageSquare,
  Puzzle,
  HeartPulse,
  History,
  ScrollText,
  Server,
  Settings2,
  Shield,
  ShieldCheck,
  User,
  Wrench,
  Bell,
  Container,
  Cable,
  ClipboardList,
  MessageCircle,
  LineChart,
  Mic,
  Plug,
  Users2,
  Webhook,
  CalendarClock,
  Files,
  Archive,
  PawPrint,
} from "lucide-react"
import type { ProviderConfig } from "@/components/settings/ProviderSettings"
import ProviderSetup from "@/components/settings/ProviderSetup"
import ProviderEditPage from "@/components/settings/ProviderEditPage"
import GeneralPanel from "@/components/settings/general-panel"
import ModelConfigPanel from "@/components/settings/ModelConfigPanel"
import ToolSettingsPanel from "@/components/settings/ToolSettingsPanel"
import DesignSettingsPanel from "@/components/settings/DesignSettingsPanel"
import ChatSettingsPanel from "@/components/settings/ChatSettingsPanel"
import CronSettingsPanel from "@/components/settings/CronSettingsPanel"
import PlanSettingsPanel from "@/components/settings/PlanSettingsPanel"
import RecapSettingsPanel from "@/components/settings/RecapSettingsPanel"
import SkillsPanel from "@/components/settings/skills-panel"
import AgentPanel from "@/components/settings/AgentPanel"
import TeamsPanel from "@/components/settings/teams-panel"
import UserProfilePanel from "@/components/settings/profile-panel"
import AboutPanel from "@/components/settings/AboutPanel"
import LogPanel from "@/components/settings/log-panel"
import MemoryPanel from "@/components/settings/MemoryPanel"
import KnowledgePanel from "@/components/settings/KnowledgePanel"
import PermissionsPanel from "@/components/settings/PermissionsPanel"
import CrashHistoryPanel from "@/components/settings/CrashHistoryPanel"
import NotificationPanel from "@/components/settings/NotificationPanel"
import VoicePanel from "@/components/settings/voice-panel/VoicePanel"
import ArchivedConversationsPanel from "@/components/settings/ArchivedConversationsPanel"
import PetSettingsPanel from "@/components/settings/PetSettingsPanel"
// Developer-only panel (clears sessions / cron / memory / config). Lazy-loaded
// behind a `!import.meta.env.PROD` guard so Vite tree-shakes the whole module
// + its alert-dialog deps out of release bundles, and the entry never appears
// in the settings sidebar for end users (avoids accidental data wipe).
const DeveloperPanel = !import.meta.env.PROD
  ? lazy(() => import("@/components/settings/DeveloperPanel"))
  : null
const UpdateHistoryPanel = lazy(() => import("@/components/settings/UpdateHistoryPanel"))
import SandboxPanel from "@/components/settings/SandboxPanel"
import AcpControlPanel from "@/components/settings/AcpControlPanel"
import ChannelPanel from "@/components/settings/channel-panel"
import McpServersPanel from "@/components/settings/mcp-panel/McpServersPanel"
import ServerPanel from "@/components/settings/ServerPanel"
import SecurityPanel from "@/components/settings/SecurityPanel"
import ApprovalPanel from "@/components/settings/ApprovalPanel"
import HooksPanel from "@/components/settings/HooksPanel"
import BrowserPanel from "@/components/settings/BrowserPanel"
import FileSettingsPanel from "@/components/settings/FileSettingsPanel"
import SettingsResetControl from "@/components/settings/SettingsResetControl"
import { IconTip } from "@/components/ui/tooltip"
import { openHelpWindow } from "@/lib/manual/openHelpWindow"
import type { AgentTab } from "./agent-panel/types"
import type { SettingsSection, SettingsSectionItem } from "./types"

/** High-traffic panels deep-link into the matching user-guide chapter (the
 *  "?" in the content header). Chapter numbers are the language-independent
 *  join key — anchors differ per manual language, so v1 links chapters only.
 *  Source of the mapping: user-guide chapter 13.1 settings navigation map. */
const HELP_CHAPTER_BY_SECTION: Partial<Record<SettingsSection, number>> = {
  modelConfig: 2,
  memory: 4,
  knowledge: 5,
  design: 6,
  tools: 7,
  permissions: 7,
  approval: 7,
  sandbox: 7,
  browser: 7,
  cron: 9,
  channels: 10,
  mcp: 11,
  hooks: 11,
  skills: 11,
  recap: 12,
  security: 13,
}

const SECTIONS: SettingsSectionItem[] = [
  {
    id: "profile",
    icon: <User className="h-4 w-4" />,
    labelKey: "settings.profileSettings",
  },
  {
    id: "general",
    icon: <Settings2 className="h-4 w-4" />,
    labelKey: "settings.general",
  },
  {
    id: "pets",
    icon: <PawPrint className="h-4 w-4" />,
    labelKey: "pet.settings.nav",
  },
  {
    id: "modelConfig",
    icon: <Server className="h-4 w-4" />,
    labelKey: "settings.modelConfig",
  },
  {
    id: "agents",
    icon: <Bot className="h-4 w-4" />,
    labelKey: "settings.agents",
  },
  {
    id: "teams",
    icon: <Users2 className="h-4 w-4" />,
    labelKey: "settings.teams",
  },
  {
    id: "channels",
    icon: <MessageCircle className="h-4 w-4" />,
    labelKey: "settings.channels",
  },
  {
    id: "skills",
    icon: <Puzzle className="h-4 w-4" />,
    labelKey: "settings.skills",
  },
  {
    id: "tools",
    icon: <Wrench className="h-4 w-4" />,
    labelKey: "settings.tools",
  },
  {
    id: "mcp",
    icon: <Plug className="h-4 w-4" />,
    labelKey: "settings.mcp.tabTitle",
  },
  {
    id: "memory",
    icon: <Brain className="h-4 w-4" />,
    labelKey: "settings.memory",
  },
  {
    id: "knowledge",
    icon: <Library className="h-4 w-4" />,
    labelKey: "settings.knowledge.tab",
  },
  {
    id: "design",
    icon: <Palette className="h-4 w-4" />,
    labelKey: "design.title",
  },
  {
    id: "chat",
    icon: <MessageSquare className="h-4 w-4" />,
    labelKey: "settings.chat",
  },
  {
    id: "archives",
    icon: <Archive className="h-4 w-4" />,
    labelKey: "settings.conversationArchive.nav",
  },
  {
    id: "cron",
    icon: <CalendarClock className="h-4 w-4" />,
    labelKey: "settings.cron",
  },
  {
    id: "voice",
    icon: <Mic className="h-4 w-4" />,
    labelKey: "voice.settings.tab",
  },
  {
    id: "plan",
    icon: <ClipboardList className="h-4 w-4" />,
    labelKey: "settings.plan",
  },
  {
    id: "recap",
    icon: <LineChart className="h-4 w-4" />,
    labelKey: "settings.recap",
  },
  {
    id: "server",
    icon: <Globe className="h-4 w-4" />,
    labelKey: "settings.server",
  },
  {
    id: "files",
    icon: <Files className="h-4 w-4" />,
    labelKey: "settings.files.title",
  },
  {
    id: "sandbox",
    icon: <Container className="h-4 w-4" />,
    labelKey: "settings.sandbox",
  },
  {
    id: "browser",
    icon: <Compass className="h-4 w-4" />,
    labelKey: "settings.browser.title",
  },
  {
    id: "acp",
    icon: <Cable className="h-4 w-4" />,
    labelKey: "settings.acpControl",
  },
  {
    id: "notifications",
    icon: <Bell className="h-4 w-4" />,
    labelKey: "settings.notifications",
  },
  {
    id: "approval",
    icon: <ShieldCheck className="h-4 w-4" />,
    labelKey: "settings.approvalNav",
  },
  {
    id: "hooks",
    icon: <Webhook className="h-4 w-4" />,
    labelKey: "settings.hooks.nav",
  },
  {
    id: "permissions",
    icon: <Shield className="h-4 w-4" />,
    labelKey: "settings.permissions",
  },
  {
    id: "security",
    icon: <ShieldCheck className="h-4 w-4" />,
    labelKey: "settings.security",
  },
  {
    id: "health",
    icon: <HeartPulse className="h-4 w-4" />,
    labelKey: "settings.health",
  },
  {
    id: "logs",
    icon: <ScrollText className="h-4 w-4" />,
    labelKey: "settings.logs",
  },
  {
    id: "about",
    icon: <Info className="h-4 w-4" />,
    labelKey: "settings.about",
  },
  {
    id: "updates",
    icon: <History className="h-4 w-4" />,
    labelKey: "about.updateHistory",
  },
  // Developer entry only present in dev builds — see DeveloperPanel comment
  // above. The conditional spread + tree-shakeable `import.meta.env.PROD`
  // ensures the section vanishes from the sidebar in release.
  ...(!import.meta.env.PROD
    ? [
        {
          id: "developer" as const,
          icon: <Code className="h-4 w-4" />,
          labelKey: "settings.developer",
        },
      ]
    : []),
]

const DEFAULT_SECTION = SECTIONS[0].id

export default function SettingsView({
  onBack,
  onCodexAuth,
  onCodexReauth,
  initialSection,
  initialModelConfigTab,
  initialAgentId,
  initialAgentTab,
  initialChannelId,
  initialPetInstallLink,
  onPetInstallLinkConsumed,
  onProfileSaved,
}: {
  onBack: () => void
  onCodexAuth: () => Promise<void>
  onCodexReauth?: () => void
  initialSection?: SettingsSection
  /** When `initialSection === "modelConfig"`, pre-select this inner tab
   *  (e.g. "embeddingModels" / "mediaModels"). Deep links dispatched while
   *  SettingsView is unmounted lose the `settings:navigate` event, so App
   *  forwards the tab through this prop instead. */
  initialModelConfigTab?: string
  initialAgentId?: string
  initialAgentTab?: AgentTab
  /** When `initialSection === "channels"`, pre-open the Add dialog with
   *  this channel pre-selected. Used by the onboarding wizard. */
  initialChannelId?: string
  initialPetInstallLink?: string | null
  onPetInstallLinkConsumed?: () => void
  onProfileSaved?: () => void
}) {
  const { t } = useTranslation()
  const { pendingUpdate: globalPendingUpdate } = useDesktopUpdateStore()
  const { draftCount: skillDraftCount } = useDraftSkillsStore()
  const skillDraftBadgeLabel = skillDraftCount > 99 ? "99+" : String(skillDraftCount)
  const [activeSection, setActiveSection] = useState<SettingsSection>(() => {
    const initial = initialSection ?? DEFAULT_SECTION
    // Release builds don't ship the developer panel; fall back if anything
    // (initialSection prop, settings:navigate event, stale storage) tries
    // to land here so the user doesn't see an empty pane.
    if (initial === "developer" && import.meta.env.PROD) return "modelConfig"
    return initial
  })
  const focusVisionBridge = initialModelConfigTab === "visionBridge"
  const [modelConfigTab, setModelConfigTab] = useState(
    focusVisionBridge ? "models" : (initialModelConfigTab ?? "providers"),
  )
  const [addingProvider, setAddingProvider] = useState(false)
  const [editingProvider, setEditingProvider] = useState<ProviderConfig | null>(null)
  const [resetRevision, setResetRevision] = useState(0)
  const activeSectionLabel = t(
    SECTIONS.find((section) => section.id === activeSection)?.labelKey ?? "settings.title",
  )

  useEffect(() => {
    const handleNavigate = (event: Event) => {
      const detail = (event as CustomEvent<{ section?: SettingsSection; modelTab?: string }>).detail
      if (detail?.section) {
        // Same release-build guard as the initial state — refuse to land on
        // a section that isn't shipped.
        if (detail.section === "developer" && import.meta.env.PROD) {
          setActiveSection("modelConfig")
        } else {
          setActiveSection(detail.section)
        }
      }
      if (detail?.modelTab) setModelConfigTab(detail.modelTab)
    }
    window.addEventListener("settings:navigate", handleNavigate)
    return () => window.removeEventListener("settings:navigate", handleNavigate)
  }, [])

  return (
    <div className="flex flex-1 h-full overflow-hidden bg-surface-app">
      {/* Left Sidebar — Settings Navigation */}
      <div className="workspace-pane-divider relative flex w-[220px] shrink-0 flex-col bg-surface-sidebar">
        {/* Header with back button + drag region */}
        <div className="workspace-toolbar-start flex h-10 shrink-0 items-center" data-tauri-drag-region>
          <Button
            variant="ghost"
            size="sm"
            onClick={onBack}
            className="gap-1.5 text-muted-foreground hover:text-foreground"
          >
            <ArrowLeft className="h-4 w-4" />
            <span className="text-sm font-semibold text-foreground">{t("settings.title")}</span>
          </Button>
        </div>

        {/* Navigation Items */}
        <div className="flex-1 overflow-y-auto p-2 space-y-0.5">
          {SECTIONS.map((section) => (
            <Button
              key={section.id}
              variant="ghost"
              className={cn(
                "h-auto w-full justify-start gap-2.5 rounded-lg px-3 py-2 text-sm transition-colors duration-150",
                activeSection === section.id
                  ? "bg-secondary text-foreground font-medium hover:bg-secondary hover:text-foreground"
                  : "text-muted-foreground hover:bg-secondary/40 hover:text-foreground",
              )}
              onClick={() => setActiveSection(section.id)}
            >
              <span className={cn("shrink-0", "text-muted-foreground")}>{section.icon}</span>
              <span className="flex-1 truncate text-left">{t(section.labelKey)}</span>
              {section.id === "about" && globalPendingUpdate && (
                <span className="relative flex h-2.5 w-2.5 shrink-0">
                  <span className="absolute inline-flex h-full w-full animate-ping rounded-full bg-emerald-400 opacity-75" />
                  <span className="relative inline-flex h-2.5 w-2.5 rounded-full bg-emerald-500" />
                </span>
              )}
              {section.id === "skills" && skillDraftCount > 0 && (
                <span className="inline-flex h-[18px] min-w-[18px] shrink-0 items-center justify-center rounded-full bg-amber-500/15 px-1.5 text-[10px] font-semibold leading-none text-amber-600 tabular-nums dark:text-amber-400">
                  {skillDraftBadgeLabel}
                </span>
              )}
            </Button>
          ))}
        </div>
      </div>

      {/* Right Content Panel */}
      <div className="flex-1 flex flex-col min-w-0 overflow-hidden">
        {/* Content Header + drag region */}
        <div
          className="flex h-10 shrink-0 items-center justify-between gap-3 bg-surface-sidebar px-6"
          data-tauri-drag-region
        >
          <span className="text-sm font-semibold text-foreground">{activeSectionLabel}</span>
          <span className="flex items-center gap-1">
            {HELP_CHAPTER_BY_SECTION[activeSection] !== undefined && (
              <IconTip label={t("help.title")}>
                <Button
                  variant="ghost"
                  size="icon"
                  aria-label={t("help.title")}
                  className="h-7 w-7 text-muted-foreground hover:text-foreground"
                  onClick={() =>
                    void openHelpWindow({ chapter: HELP_CHAPTER_BY_SECTION[activeSection] })
                  }
                >
                  <CircleHelp className="h-4 w-4" />
                </Button>
              </IconTip>
            )}
            <SettingsResetControl
              section={activeSection}
              sectionLabel={activeSectionLabel}
              onReset={() => setResetRevision((value) => value + 1)}
            />
          </span>
        </div>

        {/* Content Area */}
        <div className="flex-1 flex flex-col min-h-0 overflow-hidden">
          <div
            key={`${activeSection}:${resetRevision}`}
            className="flex-1 flex flex-col min-h-0 overflow-hidden animate-in fade-in-0 slide-in-from-right-1 duration-150"
          >
            {activeSection === "general" && <GeneralPanel />}
            {activeSection === "pets" && (
              <PetSettingsPanel
                initialImportLink={initialPetInstallLink}
                onInitialImportLinkConsumed={onPetInstallLinkConsumed}
              />
            )}
            {activeSection === "modelConfig" &&
              (addingProvider ? (
                <ProviderSetup
                  onComplete={() => setAddingProvider(false)}
                  onCodexAuth={onCodexAuth}
                  onCancel={() => setAddingProvider(false)}
                />
              ) : editingProvider ? (
                <ProviderEditPage
                  provider={editingProvider}
                  onSave={() => setEditingProvider(null)}
                  onCancel={() => setEditingProvider(null)}
                  onCodexReauth={onCodexReauth}
                />
              ) : (
                <ModelConfigPanel
                  onAddProvider={() => setAddingProvider(true)}
                  onEditProvider={(p) => setEditingProvider(p)}
                  onCodexReauth={onCodexReauth}
                  tab={modelConfigTab}
                  onTabChange={setModelConfigTab}
                  focusVisionBridge={focusVisionBridge}
                />
              ))}
            {activeSection === "skills" && <SkillsPanel />}
            {activeSection === "agents" && (
              <AgentPanel initialAgentId={initialAgentId} initialAgentTab={initialAgentTab} />
            )}
            {activeSection === "teams" && <TeamsPanel />}
            {activeSection === "profile" && <UserProfilePanel onSaved={onProfileSaved} />}
            {activeSection === "memory" && <MemoryPanel />}
            {activeSection === "knowledge" && <KnowledgePanel />}
            {activeSection === "design" && <DesignSettingsPanel />}
            {activeSection === "notifications" && <NotificationPanel />}
            {activeSection === "tools" && <ToolSettingsPanel />}
            {activeSection === "mcp" && (
              <McpServersPanel onOpenToolSettings={() => setActiveSection("tools")} />
            )}
            {activeSection === "sandbox" && <SandboxPanel />}
            {activeSection === "browser" && <BrowserPanel />}
            {activeSection === "acp" && <AcpControlPanel />}
            {activeSection === "channels" && <ChannelPanel initialChannelId={initialChannelId} />}
            {activeSection === "approval" && <ApprovalPanel />}
            {activeSection === "hooks" && <HooksPanel />}
            {activeSection === "permissions" && <PermissionsPanel />}
            {activeSection === "security" && <SecurityPanel />}
            {activeSection === "chat" && <ChatSettingsPanel />}
            {activeSection === "archives" && <ArchivedConversationsPanel />}
            {activeSection === "cron" && <CronSettingsPanel />}
            {activeSection === "voice" && <VoicePanel />}
            {activeSection === "plan" && <PlanSettingsPanel />}
            {activeSection === "recap" && <RecapSettingsPanel />}
            {activeSection === "health" && <CrashHistoryPanel />}
            {activeSection === "logs" && <LogPanel />}
            {activeSection === "about" && (
              <AboutPanel onOpenUpdateHistory={() => setActiveSection("updates")} />
            )}
            {activeSection === "updates" && (
              <Suspense fallback={null}>
                <UpdateHistoryPanel />
              </Suspense>
            )}
            {activeSection === "server" && <ServerPanel />}
            {activeSection === "files" && <FileSettingsPanel />}
            {activeSection === "developer" && DeveloperPanel && (
              <Suspense fallback={null}>
                <DeveloperPanel />
              </Suspense>
            )}
          </div>
        </div>
      </div>
    </div>
  )
}

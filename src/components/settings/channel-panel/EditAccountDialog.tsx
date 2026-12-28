import { useState, useEffect } from "react"
import { useTranslation } from "react-i18next"
import { getTransport } from "@/lib/transport-provider"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogFooter,
} from "@/components/ui/dialog"
import { Switch } from "@/components/ui/switch"
import { Loader2 } from "lucide-react"
import { logger } from "@/lib/logger"
import ChannelIcon from "@/components/common/ChannelIcon"
import {
  AgentSelectDisplay,
  INHERIT_AGENT_SENTINEL,
  InheritAgentSelectDisplay,
} from "@/components/common/AgentSelectDisplay"
import AllowlistTagInput from "./AllowlistTagInput"
import WeChatConnectSection from "./WeChatConnectSection"
import TelegramGroupChannelConfig from "./TelegramGroupConfig"
import TelegramConnectionFields from "./TelegramConnectionFields"
import SaveErrorBanner from "./SaveErrorBanner"
import { WeComConnectionFields, WeComGroupFields } from "./WeComFields"
import {
  getWeChatConnectionFromAccount,
  readWeComGroups,
  readTaskManagerIds,
  taskManagerSettings,
  withWeComGroups,
  parseChannelSaveError,
  readTelegramApiRoot,
  withTelegramApiRoot,
} from "./utils"
import type {
  AgentInfo,
  ChannelAccountConfig,
  ChannelPluginInfo,
  ImReplyMode,
  TelegramGroupConfig,
  TelegramChannelConfig,
  WeChatConnection,
} from "./types"
import {
  IM_REPLY_MODE_DEFAULT,
  SHOW_THINKING_DEFAULT,
  channelSupportsStreamPreview,
  readDiscordChannelObfuscation,
  readDiscordFileRequests,
  readGoogleChatStandardMarkdown,
  readImReplyMode,
  readImsgProtocolV1,
  readNativeReply,
  readShowThinking,
} from "./types"

export default function EditAccountDialog({
  open,
  onOpenChange,
  account,
  plugins,
  agents,
  onSaved,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  account: ChannelAccountConfig | null
  plugins: ChannelPluginInfo[]
  agents: AgentInfo[]
  onSaved: () => void
}) {
  const { t } = useTranslation()
  const [label, setLabel] = useState("")
  const [formTransport, setFormTransport] = useState(getTransport)
  const [wecomBotId, setWeComBotId] = useState("")
  const [wecomSecret, setWeComSecret] = useState("")
  const [wecomGroupIds, setWeComGroupIds] = useState("")
  const [token, setToken] = useState("")
  const [telegramApiRoot, setTelegramApiRoot] = useState("")
  const [agentId, setAgentId] = useState("")
  const [dmPolicy, setDmPolicy] = useState("open")
  const [userAllowlist, setUserAllowlist] = useState<string[]>([])
  const [allowlistInput, setAllowlistInput] = useState("")
  const [taskManagerIds, setTaskManagerIds] = useState<string[]>([])
  const [managerInput, setManagerInput] = useState("")
  const supportsTaskManagers = !!account && ["telegram", "feishu", "wechat"].includes(account.channelId)
  const [groupPolicy, setGroupPolicy] = useState("open")
  const [autoApproveTools, setAutoApproveTools] = useState(false)
  const [notifySessionEviction, setNotifySessionEviction] = useState(true)
  const [notifyStartup, setNotifyStartup] = useState(true)
  const [imReplyMode, setImReplyMode] = useState<ImReplyMode>(IM_REPLY_MODE_DEFAULT)
  const [nativeReply, setNativeReply] = useState<boolean>(true)
  const [imsgProtocolV1, setImsgProtocolV1] = useState<boolean>(true)
  const [googleChatStandardMarkdown, setGoogleChatStandardMarkdown] = useState<boolean>(true)
  const [discordChannelObfuscation, setDiscordChannelObfuscation] = useState<boolean>(false)
  const [discordFileRequests, setDiscordFileRequests] = useState<boolean>(false)
  const [showThinking, setShowThinking] = useState<boolean>(SHOW_THINKING_DEFAULT)
  const [autoTranscribeVoice, setAutoTranscribeVoice] = useState<boolean>(false)
  // WS8: account-level opt-in to knowledge-base access from this IM channel.
  // Default off; group chats additionally need per-chat `/kb on` confirmation.
  const [kbAccessOptIn, setKbAccessOptIn] = useState<boolean>(false)
  const [groups, setGroups] = useState<Record<string, TelegramGroupConfig>>({})
  const [channels, setChannels] = useState<Record<string, TelegramChannelConfig>>({})
  const [saving, setSaving] = useState(false)
  const [saveError, setSaveError] = useState<string | null>(null)
  const [validating, setValidating] = useState(false)
  const [validationResult, setValidationResult] = useState<string | null>(null)
  const [validationError, setValidationError] = useState<string | null>(null)
  const [wechatConnection, setWeChatConnection] = useState<WeChatConnection | null>(null)
  const selectedAgent = agents.find((agent) => agent.id === agentId)
  const selectedPlugin = account
    ? plugins.find((p) => p.meta.id === account.channelId)
    : undefined
  const channelSupportsStreaming = channelSupportsStreamPreview(selectedPlugin)

  // Populate form when account changes
  useEffect(() => {
    if (account) {
      setFormTransport(getTransport())
      setLabel(account.label)
      setWeComBotId(String(account.credentials.botId ?? ""))
      setWeComSecret(String(account.credentials.secret ?? ""))
      setWeComGroupIds(readWeComGroups(account.security.groups ?? {}))
      setToken((account.credentials as Record<string, string>).token ?? "")
      setTelegramApiRoot(readTelegramApiRoot(account.settings))
      setAgentId(account.agentId ?? "")
      setDmPolicy(account.security.dmPolicy)
      setUserAllowlist([...account.security.userAllowlist])
      setAllowlistInput("")
      setTaskManagerIds(readTaskManagerIds(account.settings))
      setManagerInput("")
      setGroupPolicy(account.security.groupPolicy ?? "open")
      setGroups(account.security.groups ? { ...account.security.groups } : {})
      setChannels(account.security.channels ? { ...account.security.channels } : {})
      setAutoApproveTools(account.autoApproveTools ?? false)
      setNotifySessionEviction(account.notifySessionEviction ?? true)
      setNotifyStartup(account.notifyStartup ?? true)
      setImReplyMode(readImReplyMode(account))
      setNativeReply(readNativeReply(account))
      setImsgProtocolV1(readImsgProtocolV1(account))
      setGoogleChatStandardMarkdown(readGoogleChatStandardMarkdown(account))
      setDiscordChannelObfuscation(readDiscordChannelObfuscation(account))
      setDiscordFileRequests(readDiscordFileRequests(account))
      setShowThinking(readShowThinking(account))
      setAutoTranscribeVoice(
        Boolean(
          (account.settings as Record<string, unknown> | null | undefined)?.autoTranscribeVoice,
        ),
      )
      setKbAccessOptIn(
        Boolean((account.settings as Record<string, unknown> | null | undefined)?.kbAccessOptIn),
      )
      setValidationResult(null)
      setValidationError(null)
      setSaveError(null)
      setWeChatConnection(getWeChatConnectionFromAccount(account))
    }
  }, [account])

  const handleValidate = async () => {
    if (!token.trim() || !account) return
    setValidating(true)
    setValidationResult(null)
    setValidationError(null)
    try {
      const botName = await getTransport().call<string>("channel_validate_credentials", {
        channelId: account.channelId,
        credentials: { token: token.trim() },
        settings:
          account.channelId === "telegram"
            ? withTelegramApiRoot(account.settings, telegramApiRoot)
            : account.settings,
      })
      setValidationResult(botName)
    } catch (e) {
      setValidationError(String(e))
    } finally {
      setValidating(false)
    }
  }

  const handleSave = async () => {
    if (!account || !label.trim()) return
    if ((account.channelId === "wecom" || supportsTaskManagers) && getTransport() !== formTransport) {
      setSaveError(t("channels.wecomHostChanged"))
      return
    }
    setSaving(true)
    setSaveError(null)
    try {
      // autoTranscribeVoice is a pure behavior flag — routing it through the
      // dedicated mutate_config command avoids the listener restart that
      // channel_update_account performs. We strip it from `settingsBase`
      // and decide below whether the legacy update is needed at all.
      const originalAutoTranscribe = Boolean(
        (account.settings as Record<string, unknown> | null | undefined)
          ?.autoTranscribeVoice,
      )
      const autoTranscribeChanged = autoTranscribeVoice !== originalAutoTranscribe

      const managerPatch = supportsTaskManagers
        ? taskManagerSettings(account.settings, taskManagerIds)
        : {}
      const base = { ...account.settings }
      delete base.taskManagerIds
      delete base.expectedTaskManagerIds
      const commonSettings = {
        ...base,
        ...managerPatch,
        imReplyMode: account.channelId === "wecom" ? "final" : imReplyMode,
        ...(account.channelId === "telegram" || account.channelId === "slack"
          ? { nativeReply }
          : {}),
        ...(account.channelId === "imessage" ? { imsgProtocolV1 } : {}),
        ...(account.channelId === "googlechat" ? { googleChatStandardMarkdown } : {}),
        ...(account.channelId === "discord"
          ? { discordChannelObfuscation, discordFileRequests }
          : {}),
        showThinking,
        // WS8 account opt-in; the per-group confirmed-chat list (`kbAccessChats`)
        // is preserved by the spread above and only edited via the `/kb` command.
        kbAccessOptIn,
      }
      const settingsBase =
        account.channelId === "telegram"
          ? withTelegramApiRoot(commonSettings, telegramApiRoot)
          : commonSettings
      // Drop the key entirely so a saved snapshot of "untouched" account
      // doesn't reintroduce the flag through this path.
      delete (settingsBase as Record<string, unknown>).autoTranscribeVoice

      // Decide whether anything besides autoTranscribeVoice needs to flow
      // through channel_update_account (which restarts the listener).
      const originalToken = (account.credentials as Record<string, string>).token ?? ""
      const originalImReplyMode = readImReplyMode(account)
      const originalNativeReply = readNativeReply(account)
      const originalImsgProtocolV1 = readImsgProtocolV1(account)
      const originalGoogleChatStandardMarkdown = readGoogleChatStandardMarkdown(account)
      const originalDiscordChannelObfuscation = readDiscordChannelObfuscation(account)
      const originalDiscordFileRequests = readDiscordFileRequests(account)
      const originalShowThinking = readShowThinking(account)
      const originalKbAccessOptIn = Boolean(
        (account.settings as Record<string, unknown> | null | undefined)?.kbAccessOptIn,
      )
      const originalTelegramApiRoot = readTelegramApiRoot(account.settings)
      const telegramApiRootChanged =
        account.channelId === "telegram" && telegramApiRoot.trim() !== originalTelegramApiRoot
      const wechatChanged = account.channelId === "wechat" && wechatConnection !== null
      const groupsForSave =
        account.channelId === "wecom" ? withWeComGroups(groups, wecomGroupIds) : groups
      const wecomCredentialsChanged =
        account.channelId === "wecom" &&
        (wecomBotId.trim() !== String(account.credentials.botId ?? "") ||
          wecomSecret.trim() !== String(account.credentials.secret ?? ""))
      const otherFieldsChanged =
        label.trim() !== account.label ||
        (agentId || "") !== (account.agentId ?? "") ||
        autoApproveTools !== (account.autoApproveTools ?? false) ||
        notifySessionEviction !== (account.notifySessionEviction ?? true) ||
        notifyStartup !== (account.notifyStartup ?? true) ||
        token.trim() !== originalToken ||
        telegramApiRootChanged ||
        wechatChanged ||
        wecomCredentialsChanged ||
        imReplyMode !== originalImReplyMode ||
        ((account.channelId === "telegram" || account.channelId === "slack") &&
          nativeReply !== originalNativeReply) ||
        (account.channelId === "imessage" && imsgProtocolV1 !== originalImsgProtocolV1) ||
        (account.channelId === "googlechat" &&
          googleChatStandardMarkdown !== originalGoogleChatStandardMarkdown) ||
        (account.channelId === "discord" &&
          (discordChannelObfuscation !== originalDiscordChannelObfuscation ||
            discordFileRequests !== originalDiscordFileRequests)) ||
        showThinking !== originalShowThinking ||
        kbAccessOptIn !== originalKbAccessOptIn ||
        Object.keys(managerPatch).length > 0 ||
        JSON.stringify({
          dmPolicy,
          userAllowlist,
          groupPolicy,
          groups: groupsForSave,
          channels,
        }) !==
          JSON.stringify({
            dmPolicy: account.security.dmPolicy,
            userAllowlist: account.security.userAllowlist,
            groupPolicy: account.security.groupPolicy ?? "open",
            groups: account.security.groups ?? {},
            channels: account.security.channels ?? {},
          })

      if (otherFieldsChanged) {
        const params: Record<string, unknown> = {
          accountId: account.id,
          label: label.trim(),
          agentId: agentId || "",
          autoApproveTools,
          notifySessionEviction,
          notifyStartup,
          security: {
            dmPolicy,
            groupAllowlist: account.security.groupAllowlist,
            userAllowlist,
            adminIds: account.security.adminIds,
            groupPolicy,
            groups: groupsForSave,
            channels,
          },
        }
        if (account.channelId === "wechat") {
          if (wechatConnection) {
            params.credentials = {
              token: wechatConnection.botToken,
              remoteAccountId: wechatConnection.remoteAccountId ?? null,
              userId: wechatConnection.userId ?? null,
            }
            params.settings = {
              ...settingsBase,
              transport: "longpoll",
              baseUrl: wechatConnection.baseUrl,
            }
          } else {
            params.settings = settingsBase
          }
        } else if (account.channelId === "wecom") {
          if (wecomCredentialsChanged)
            params.credentials = {
              ...account.credentials,
              botId: wecomBotId.trim(),
              secret: wecomSecret.trim(),
            }
          params.settings = settingsBase
        } else {
          if (token.trim() !== originalToken) {
            params.credentials = { token: token.trim() }
          }
          params.settings = settingsBase
        }
        await getTransport().call("channel_update_account", params)
        if ((account.channelId === "wecom" || supportsTaskManagers) && getTransport() !== formTransport) {
          setSaveError(t("channels.wecomHostChanged"))
          return
        }
      }

      if (autoTranscribeChanged) {
        await getTransport().call("channel_set_auto_transcribe_voice", {
          accountId: account.id,
          enabled: autoTranscribeVoice,
        })
      }

      onSaved()
    } catch (e) {
      logger.error("channel", "ChannelPanel", "Failed to update channel account", e)
      setSaveError(parseChannelSaveError(e, t))
    } finally {
      setSaving(false)
    }
  }

  if (!account) return null

  return (
    <Dialog open={open} onOpenChange={(v) => {
      if (!v) setSaveError(null)
      onOpenChange(v)
    }}>
      <DialogContent className="max-w-2xl max-h-[85vh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{t("channels.editAccount")}</DialogTitle>
          <DialogDescription className="sr-only">{account.label}</DialogDescription>
        </DialogHeader>

        <div className="space-y-4">
          {/* Channel Type (read-only with logo) */}
          <div className="space-y-2">
            <Label>{t("channels.channelType")}</Label>
            <div className="flex items-center gap-2 h-9 px-3 rounded-md border border-input bg-muted text-sm">
              <ChannelIcon channelId={account.channelId} className="h-5 w-5" />
              <span>
                {t(
                  `channels.pluginName_${account.channelId}`,
                  plugins.find((p) => p.meta.id === account.channelId)?.meta.displayName ??
                    account.channelId,
                )}
              </span>
            </div>
          </div>

          {/* Telegram token + optional Bot API reverse proxy */}
          {account.channelId === "wecom" && (
            <WeComConnectionFields
              botId={wecomBotId}
              secret={wecomSecret}
              onBotIdChange={setWeComBotId}
              onSecretChange={setWeComSecret}
              sourceTransport={formTransport}
            />
          )}
          {account.channelId === "telegram" && (
            <TelegramConnectionFields
              token={token}
              apiRoot={telegramApiRoot}
              validating={validating}
              validationResult={validationResult}
              validationError={validationError}
              onTokenChange={(value) => {
                setToken(value)
                setValidationResult(null)
                setValidationError(null)
              }}
              onApiRootChange={(value) => {
                setTelegramApiRoot(value)
                setValidationResult(null)
                setValidationError(null)
              }}
              onValidate={handleValidate}
            />
          )}

          {account.channelId === "wechat" && (
            <WeChatConnectSection
              accountId={account.id}
              connection={wechatConnection}
              onConnectionChange={setWeChatConnection}
            />
          )}

          {/* Label */}
          <div className="space-y-2">
            <Label>{t("channels.accountLabel")}</Label>
            <Input
              placeholder={t("channels.accountLabelPlaceholder")}
              value={label}
              onChange={(e) => setLabel(e.target.value)}
            />
          </div>

          {/* Bound Agent */}
          <div className="space-y-2">
            <Label>{t("channels.boundAgent")}</Label>
            <Select
              value={agentId || INHERIT_AGENT_SENTINEL}
              onValueChange={(v) => setAgentId(v === INHERIT_AGENT_SENTINEL ? "" : v)}
            >
              <SelectTrigger>
                {selectedAgent ? (
                  <AgentSelectDisplay agent={selectedAgent} />
                ) : (
                  <InheritAgentSelectDisplay label={t("channels.boundAgentDefault")} />
                )}
              </SelectTrigger>
              <SelectContent>
                <SelectItem
                  value={INHERIT_AGENT_SENTINEL}
                  textValue={t("channels.boundAgentDefault")}
                >
                  {t("channels.boundAgentDefault")}
                </SelectItem>
                {agents.map((a) => (
                  <SelectItem key={a.id} value={a.id} textValue={a.name}>
                    <AgentSelectDisplay agent={a} />
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            <p className="text-xs text-muted-foreground">
              {t("channels.boundAgentHint")}
            </p>
          </div>

          {/* DM Policy */}
          <div className="space-y-2">
            <Label>{t("channels.dmPolicy")}</Label>
            <Select value={dmPolicy} onValueChange={setDmPolicy}>
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="open">{t("channels.dmPolicyOpen")}</SelectItem>
                <SelectItem value="allowlist">{t("channels.dmPolicyAllowlist")}</SelectItem>
              </SelectContent>
            </Select>
          </div>

          {/* User Allowlist */}
          {dmPolicy === "allowlist" && (
            <AllowlistTagInput
              tags={userAllowlist}
              onTagsChange={setUserAllowlist}
              inputValue={allowlistInput}
              onInputChange={setAllowlistInput}
            />
          )}

          {account.channelId === "wecom" && (
            <WeComGroupFields
              policy={groupPolicy}
              onPolicyChange={setGroupPolicy}
              ids={wecomGroupIds}
              onIdsChange={setWeComGroupIds}
            />
          )}
          {/* Telegram-specific: Group & Channel Config */}
          {account.channelId === "telegram" && (
            <TelegramGroupChannelConfig
              groupPolicy={groupPolicy}
              onGroupPolicyChange={setGroupPolicy}
              groups={groups}
              onGroupsChange={setGroups}
              channels={channels}
              onChannelsChange={setChannels}
              agents={agents}
              t={t}
            />
          )}

          {/* Auto Approve Tools */}
          <div className="flex items-center justify-between">
            <div className="space-y-0.5">
              <Label>{t("channels.autoApproveTools")}</Label>
              <p className="text-xs text-muted-foreground">
                {t("channels.autoApproveToolsHint")}
              </p>
            </div>
            <Switch
              checked={autoApproveTools}
              onCheckedChange={setAutoApproveTools}
            />
          </div>

          {/* Notify Primary Changes */}
          <div className="flex items-center justify-between">
            <div className="space-y-0.5">
              <Label>{t("channels.notifySessionEviction")}</Label>
              <p className="text-xs text-muted-foreground">
                {t("channels.notifySessionEvictionHint")}
              </p>
            </div>
            <Switch
              disabled={account.channelId === "wecom"}
              checked={notifySessionEviction}
              onCheckedChange={setNotifySessionEviction}
            />
          </div>

          {/* Startup back-online notice */}
          <div className="flex items-center justify-between">
            <div className="space-y-0.5">
              <Label>{t("channels.notifyStartup")}</Label>
              <p className="text-xs text-muted-foreground">
                {t("channels.notifyStartupHint")}
              </p>
            </div>
            <Switch
              disabled={account.channelId === "wecom"}
              checked={notifyStartup}
              onCheckedChange={setNotifyStartup}
            />
          </div>

          {/* Auto-transcribe inbound voice / audio messages via the STT
              subsystem. Cost opt-in — every voice consumes STT quota
              from `stt.imFallbackModel` (or `stt.activeModel`). */}
          <div className="flex items-center justify-between">
            <div className="space-y-0.5">
              <Label>{t("channels.autoTranscribeVoice")}</Label>
              <p className="text-xs text-muted-foreground">
                {t("channels.autoTranscribeVoiceHint")}
              </p>
            </div>
            <Switch
              disabled={account.channelId === "wecom"}
              checked={autoTranscribeVoice}
              onCheckedChange={setAutoTranscribeVoice}
            />
          </div>

          {supportsTaskManagers && (
            <AllowlistTagInput
              label={t("channels.taskManagers")}
              hint={t("channels.taskManagersHint")}
              tags={taskManagerIds}
              onTagsChange={setTaskManagerIds}
              inputValue={managerInput}
              onInputChange={setManagerInput}
            />
          )}

          {/* Knowledge-base access opt-in (WS8). Off by default — IM channels
              get zero KB access unless explicitly enabled here. Group chats
              additionally require per-chat `/kb on` confirmation. */}
          <div className="flex items-center justify-between">
            <div className="space-y-0.5">
              <Label>{t("channels.kbAccessOptIn", "Knowledge-base access")}</Label>
              <p className="text-xs text-muted-foreground">
                {t(
                  "channels.kbAccessOptInHint",
                  "Allow this channel to read/write attached knowledge spaces. Off by default. In group chats, also run /kb on in the chat to confirm it.",
                )}
              </p>
            </div>
            <Switch
              checked={kbAccessOptIn}
              onCheckedChange={setKbAccessOptIn}
            />
          </div>

          {/* IM Reply Mode — three modes, all channels honor the same
              setting. `preview` only has streaming-specific behavior on
              channels that advertise a preview transport; non-streaming
              channels silently degrade `preview` → `final`. */}
          <div className="space-y-2">
            <Label>{t("channels.imReplyMode")}</Label>
            {account.channelId === "wecom" && (
              <p className="text-xs text-muted-foreground">{t("channels.wecomReplyLimit")}</p>
            )}
            <Select
              disabled={account.channelId === "wecom"}
              value={account.channelId === "wecom" ? "final" : imReplyMode}
              onValueChange={(v) => setImReplyMode(v as ImReplyMode)}
            >
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="split">
                  {t("channels.imReplyModeSplit")}
                </SelectItem>
                <SelectItem value="final">
                  {t("channels.imReplyModeFinal")}
                </SelectItem>
                <SelectItem value="preview">
                  {t("channels.imReplyModePreview")}
                </SelectItem>
              </SelectContent>
            </Select>
            <p className="text-xs text-muted-foreground">
              {(() => {
                if (imReplyMode === "preview" && !channelSupportsStreaming) {
                  return t("channels.imReplyModePreviewDegrades")
                }
                switch (imReplyMode) {
                  case "split":
                    return t("channels.imReplyModeSplitHint")
                  case "final":
                    return t("channels.imReplyModeFinalHint")
                  case "preview":
                    return t("channels.imReplyModePreviewHint")
                }
              })()}
            </p>
          </div>

          {(account.channelId === "telegram" || account.channelId === "slack") && (
            <div className="flex items-center justify-between">
              <div className="space-y-0.5">
                <Label>{t("channels.nativeReply")}</Label>
                <p className="text-xs text-muted-foreground">
                  {t("channels.nativeReplyHint")}
                </p>
              </div>
              <Switch checked={nativeReply} onCheckedChange={setNativeReply} />
            </div>
          )}

          {account.channelId === "imessage" && (
            <div className="flex items-center justify-between">
              <div className="space-y-0.5">
                <Label>{t("channels.imsgProtocolV1")}</Label>
                <p className="text-xs text-muted-foreground">
                  {t("channels.imsgProtocolV1Hint")}
                </p>
              </div>
              <Switch checked={imsgProtocolV1} onCheckedChange={setImsgProtocolV1} />
            </div>
          )}

          {account.channelId === "googlechat" && (
            <div className="flex items-center justify-between">
              <div className="space-y-0.5">
                <Label>{t("channels.googleChatStandardMarkdown")}</Label>
                <p className="text-xs text-muted-foreground">
                  {t("channels.googleChatStandardMarkdownHint")}
                </p>
              </div>
              <Switch
                checked={googleChatStandardMarkdown}
                onCheckedChange={setGoogleChatStandardMarkdown}
              />
            </div>
          )}

          {account.channelId === "discord" && (
            <div className="space-y-3">
              <div className="flex items-center justify-between">
                <div className="space-y-0.5">
                  <Label>{t("channels.discordChannelObfuscation")}</Label>
                  <p className="text-xs text-muted-foreground">
                    {t("channels.discordChannelObfuscationHint")}
                  </p>
                </div>
                <Switch
                  checked={discordChannelObfuscation}
                  onCheckedChange={setDiscordChannelObfuscation}
                />
              </div>
              <div className="flex items-center justify-between">
                <div className="space-y-0.5">
                  <Label>{t("channels.discordFileRequests")}</Label>
                  <p className="text-xs text-muted-foreground">
                    {t("channels.discordFileRequestsHint")}
                  </p>
                </div>
                <Switch
                  checked={discordFileRequests}
                  onCheckedChange={setDiscordFileRequests}
                />
              </div>
            </div>
          )}

          {/* Show Thinking toggle — mirrors `/reason` slash command. */}
          <div className="flex items-center justify-between">
            <div className="space-y-0.5">
              <Label>{t("channels.showThinking")}</Label>
              <p className="text-xs text-muted-foreground">
                {t("channels.showThinkingHint")}
              </p>
            </div>
            <Switch
              checked={showThinking}
              onCheckedChange={setShowThinking}
            />
          </div>
        </div>

        <SaveErrorBanner message={saveError} />

        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            {t("common.cancel")}
          </Button>
          <Button
            onClick={handleSave}
            disabled={!label.trim() || saving}
          >
            {saving ? <Loader2 className="h-4 w-4 animate-spin mr-1" /> : null}
            {t("common.save")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

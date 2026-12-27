import { useEffect, useId, useState } from "react"
import { useTranslation } from "react-i18next"
import { QRCodeSVG } from "qrcode.react"
import { ExternalLink, Loader2 } from "lucide-react"
import { toast } from "sonner"
import { openExternalUrl } from "@/lib/openExternalUrl"
import { getTransportRevision, useTransport, useTransportRevision } from "@/lib/transport-provider"
import { Button } from "@/components/ui/button"
import { RadioPills } from "@/components/ui/radio-pills"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import {
  assistantImPlatforms,
  hasPrivateLogin,
  type AssistantImPlatform,
  type Configure,
} from "./assistantImPlatforms"
import { PrivateImSetup } from "./PrivateImSetup"

interface Login {
  loginId: string
  qrUrl: string | null
  state: "waiting" | "scanned" | "ready"
  subject: string | null
}

function WechatSetup({ busy, onConnect }: { busy: boolean; onConnect: Configure }) {
  const { t } = useTranslation()
  const transport = useTransport()
  const revision = useTransportRevision()
  const [request, setRequest] = useState(0)
  const [login, setLogin] = useState<Login | null>(null)
  const [failed, setFailed] = useState(false)
  useEffect(() => {
    if (!request) return
    let disposed = false
    let timer: ReturnType<typeof setTimeout> | undefined
    const current = () => !disposed && revision === getTransportRevision()
    const read = async (loginId?: string) => {
      if (!current()) return
      try {
        const result = await transport.call<Login>(
          "personal_assistant_im_wechat_login",
          loginId ? { loginId } : {},
        )
        if (!current()) return
        if (!result.loginId || (loginId && result.loginId !== loginId)) {
          setFailed(true)
          return
        }
        setLogin((previous) => ({
          ...result,
          qrUrl: result.state === "ready" ? null : (result.qrUrl ?? previous?.qrUrl ?? null),
        }))
        if (result.state !== "ready") timer = setTimeout(() => void read(result.loginId), 1200)
      } catch {
        if (current()) {
          setLogin(null)
          setFailed(true)
        }
      }
    }
    void read()
    return () => {
      disposed = true
      clearTimeout(timer)
    }
  }, [request, revision, transport])
  const start = () => {
    setFailed(false)
    setLogin(null)
    setRequest((value) => value + 1)
  }
  return (
    <div className="space-y-2">
      {login?.qrUrl && (
        <div className="w-fit rounded-md bg-white p-2">
          <QRCodeSVG value={login.qrUrl} size={168} title={t("channels.wechatQrAlt")} />
        </div>
      )}
      {failed && (
        <p role="alert" className="text-sm text-destructive">
          {t("personalAssistant.im.qrFailed")}
        </p>
      )}
      {login?.state === "ready" ? (
        <>
          <p className="break-all text-sm">
            {t("personalAssistant.im.botId")} {login.subject}
          </p>
          <Button
            type="button"
            disabled={busy}
            onClick={() => void onConnect({ platform: "wechat", loginId: login.loginId })}
          >
            {t("personalAssistant.im.connect")}
          </Button>
        </>
      ) : (
        <p role="status" className="text-sm text-muted-foreground">
          {login?.state === "scanned"
            ? t("channels.wechatScannedHint")
            : t("channels.wechatScanHint")}
        </p>
      )}
      <Button
        type="button"
        variant={login ? "ghost" : "outline"}
        disabled={busy || (!!request && !login && !failed)}
        onClick={start}
      >
        {!!request && !login && !failed && <Loader2 className="size-4 animate-spin" />}
        {request ? t("channels.wechatReconnect") : t("channels.wechatConnect")}
      </Button>
    </div>
  )
}

export function AssistantImPlatformLabel({ platform }: { platform: AssistantImPlatform }) {
  const { t } = useTranslation()
  if (platform === "feishu") return t("personalAssistant.im.feishu")
  if (platform === "qqbot") return "QQ"
  if (platform === "lark") return "Lark"
  return t(`channels.pluginName_${platform}`)
}

export function AssistantImSetup({
  current,
  busy,
  onConnect,
  onCancel,
  onChangePlatform,
}: {
  current?: AssistantImPlatform
  busy: boolean
  onConnect: Configure
  onCancel: () => void
  onChangePlatform: () => void
}) {
  const { t } = useTranslation()
  const id = useId()
  const [platform, setPlatform] = useState<AssistantImPlatform>(current ?? "telegram")
  const [appId, setAppId] = useState("")
  const [token, setToken] = useState("")
  const telegram = platform === "telegram"
  const canSubmit = !busy && !!token.trim() && (telegram || !!appId.trim())
  return (
    <div className="space-y-3 rounded-md border border-border-soft p-3">
      <RadioPills
        ariaLabel={t("channels.channelType")}
        value={platform}
        options={assistantImPlatforms.map((value) => ({
          value,
          label: <AssistantImPlatformLabel platform={value} />,
          disabled: busy,
        }))}
        layout="wrap"
        onChange={(value) => {
          if (value === platform) return
          setToken("")
          setAppId("")
          onChangePlatform()
          setPlatform(value)
        }}
      />
      {current && <p className="text-sm font-medium">{t("personalAssistant.im.replaceHint")}</p>}
      {platform !== "telegram" && (
        <p className="text-sm text-muted-foreground">
          {t(`personalAssistant.im.setup.${platform}`)}
          {(platform === "wechat" || platform === "qqbot") && (
            <> {t(`personalAssistant.im.limits.${platform}`)}</>
          )}
        </p>
      )}
      {hasPrivateLogin(platform) ? (
        <PrivateImSetup key={platform} platform={platform} busy={busy} onConnect={onConnect} />
      ) : platform === "wechat" ? (
        <WechatSetup busy={busy} onConnect={onConnect} />
      ) : (
        <form
          className="space-y-2"
          onSubmit={(event) => {
            event.preventDefault()
            if (!canSubmit) return
            const value = token.trim()
            setToken("")
            void onConnect(
              telegram ? { token: value } : { platform, appId: appId.trim(), token: value },
            )
          }}
        >
          {!telegram && (
            <>
              <Label htmlFor={id + "-app"}>{t("channels.appId")}</Label>
              <Input
                id={id + "-app"}
                autoComplete="off"
                spellCheck={false}
                disabled={busy}
                value={appId}
                onChange={(event) => setAppId(event.target.value)}
              />
            </>
          )}
          <Label htmlFor={id + "-secret"}>
            {telegram
              ? t("personalAssistant.im.token")
              : platform === "feishu" || platform === "lark"
                ? t("channels.appSecret")
                : t("channels.clientSecret")}
          </Label>
          <Input
            id={id + "-secret"}
            type="password"
            value={token}
            autoComplete="new-password"
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            onChange={(event) => setToken(event.target.value)}
            disabled={busy}
          />
          <div>
            <Button
              type="button"
              variant="ghost"
              className="h-auto max-w-full justify-start gap-1.5 whitespace-normal px-0 text-left text-xs text-muted-foreground underline-offset-4 hover:underline"
              onClick={() =>
                openExternalUrl(
                  {
                    telegram: "https://t.me/BotFather",
                    feishu: "https://open.feishu.cn/app",
                    lark: "https://open.larksuite.com/app",
                    qqbot: "https://q.qq.com/",
                  }[platform],
                  { onError: () => toast.error(t("common.unavailable")) },
                )
              }
            >
              <ExternalLink aria-hidden="true" className="size-3.5 shrink-0" />
              {telegram
                ? t("channels.telegramTokenHint")
                : platform === "feishu"
                  ? t("channels.feishuTokenHint")
                  : platform === "lark"
                    ? "open.larksuite.com"
                    : t("channels.qqbotTokenHint")}
            </Button>
          </div>
          <Button type="submit" disabled={!canSubmit}>
            {t("personalAssistant.im.connect")}
          </Button>
        </form>
      )}
      {current && (
        <Button type="button" variant="ghost" disabled={busy} onClick={onCancel}>
          {t("common.cancel")}
        </Button>
      )}
    </div>
  )
}

import { useId, useState } from "react"
import { useTranslation } from "react-i18next"
import { Loader2 } from "lucide-react"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import {
  privateImFields,
  type PrivatePlatform,
  type Field,
  type Configure,
} from "./assistantImPlatforms"

export function PrivateImSetup({
  platform,
  busy,
  onConnect,
}: {
  platform: PrivatePlatform
  busy: boolean
  onConnect: Configure
}) {
  const { t } = useTranslation()
  const id = useId()
  const [values, setValues] = useState<Record<string, string>>({})
  const inputs: readonly Field[] = privateImFields[platform]
  const ready =
    !busy &&
    inputs.every(([name]) => {
      const value = values[name]?.trim()
      if (!value) return false
      if (name === "port")
        return /^\d+$/.test(value) && Number(value) >= 1024 && Number(value) <= 65535
      if (name === "projectNumber") return /^\d{1,24}$/.test(value)
      if (name === "account") return /^\+[1-9]\d{5,14}$/.test(value)
      return true
    })
  return (
    <form
      className="space-y-2"
      autoComplete="off"
      onSubmit={(event) => {
        event.preventDefault()
        if (!ready) return
        const credentials: Record<string, string | number> = { kind: platform }
        for (const [name] of inputs) {
          credentials[name] = name === "port" ? Number(values[name]) : values[name].trim()
        }
        setValues({})
        void onConnect({ platform, credentials })
      }}
    >
      {inputs.map(([name, label, secret]) => (
        <div key={name} className="space-y-1.5">
          <Label htmlFor={id + name}>{t(label)}</Label>
          <Input
            id={id + name}
            type={secret ? "password" : "text"}
            inputMode={name === "port" || name === "projectNumber" ? "numeric" : undefined}
            autoComplete={secret ? "new-password" : "off"}
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            disabled={busy}
            value={values[name] ?? ""}
            onChange={(event) => setValues({ ...values, [name]: event.target.value })}
          />
        </div>
      ))}
      <Button type="submit" disabled={!ready}>
        {busy && <Loader2 aria-hidden="true" className="size-4 animate-spin" />}
        {t("personalAssistant.im.connect")}
      </Button>
    </form>
  )
}

export function PrivateWebhookAddress({
  platform,
  connectionId,
}: {
  platform: "line" | "googlechat"
  connectionId: string
}) {
  const { t } = useTranslation()
  const address = `http://127.0.0.1:1456/webhook/pa/${platform}-${connectionId}`
  return (
    <div className="mt-2 space-y-1 text-xs">
      <p className="text-muted-foreground">{t("personalAssistant.im.webhook")}</p>
      <div className="flex items-center gap-2">
        <code dir="ltr" className="min-w-0 select-all break-all">
          {address}
        </code>
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="shrink-0"
          onClick={async () => {
            try {
              await navigator.clipboard.writeText(address)
              toast.success(t("common.copied"))
            } catch {
              toast.error(t("common.unavailable"))
            }
          }}
        >
          {t("common.copy")}
        </Button>
      </div>
    </div>
  )
}

import { useEffect, useId, useState } from "react"
import { useTranslation } from "react-i18next"
import { CalendarClock, RefreshCw } from "lucide-react"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import type { AssistantCheckSource, AssistantCheckTime } from "./usePersonalAssistant"

function localMinute(seconds: number) {
  const date = new Date(seconds * 1000)
  return new Date(date.getTime() - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 16)
}

export function AssistantCheckControls({
  dueAt,
  expiresAt,
  disabled,
  sourceOptions,
  linkedSourceId,
  onChange,
}: {
  dueAt: number
  expiresAt: number
  disabled: boolean
  sourceOptions?: AssistantCheckSource[]
  linkedSourceId?: string
  onChange: (when: AssistantCheckTime) => void
}) {
  const { t } = useTranslation()
  const sourceLabelId = useId()
  const [editing, setEditing] = useState(false)
  const [value, setValue] = useState(() => localMinute(dueAt))
  const [now, setNow] = useState(() => Math.floor(Date.now() / 1000))
  // A due check may still be waiting for the coordinator. Do not suggest
  // starting another one while the panel remains open.
  useEffect(() => {
    const next = now < dueAt ? dueAt : expiresAt
    if (now >= next) return
    const delay = Math.min(2_147_483_647, next * 1000 - Date.now())
    const timer = setTimeout(() => setNow(Math.floor(Date.now() / 1000)), delay)
    return () => clearTimeout(timer)
  }, [dueAt, expiresAt, now])

  if (now >= expiresAt) return <p role="status">{t("personalAssistant.check.expired")}</p>
  const selected = new Date(value).getTime() / 1000
  // Reject calendar normalization (including skipped hours during DST).
  const valid =
    Number.isFinite(selected) &&
    selected > now &&
    selected < expiresAt &&
    localMinute(selected) === value
  const changed = value !== localMinute(dueAt)
  return (
    <div className="mt-1 space-y-1 text-xs">
      {now >= dueAt && (
        <p role="status" className="text-muted-foreground">
          {t("personalAssistant.check.due")}
        </p>
      )}
      {now < dueAt && !!sourceOptions?.length && (
        <div className="space-y-1">
          <p id={sourceLabelId} className="text-muted-foreground">
            {t("personalAssistant.check.earlySource")}
          </p>
          <Select
            value={linkedSourceId ?? "scheduled"}
            disabled={disabled}
            onValueChange={(id) => {
              if (id === "scheduled") {
                onChange({ kind: "clearSource" })
                return
              }
              const source = sourceOptions.find((option) => option.id === id)
              if (source)
                onChange({ kind: "onSourceChange", sourceId: id, sourceRevision: source.revision })
            }}
          >
            <SelectTrigger aria-labelledby={sourceLabelId} className="max-w-full text-xs">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="scheduled">
                {t("personalAssistant.check.scheduledOnly")}
              </SelectItem>
              {sourceOptions.map((source) => (
                <SelectItem key={source.id} value={source.id}>
                  {t("personalAssistant.check.onFileChange", { file: source.relativePath })}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      )}
      {!editing ? (
        <div className="flex flex-wrap gap-1">
          {now < dueAt && (
            <Button
              size="sm"
              variant="secondary"
              disabled={disabled}
              onClick={() => onChange({ kind: "now" })}
            >
              <RefreshCw aria-hidden="true" className="me-1 h-3.5 w-3.5" />
              {t("personalAssistant.check.now")}
            </Button>
          )}
          <Button
            size="sm"
            variant="ghost"
            disabled={disabled}
            onClick={() => {
              setNow(Math.floor(Date.now() / 1000))
              setValue(localMinute(dueAt))
              setEditing(true)
            }}
          >
            <CalendarClock aria-hidden="true" className="me-1 h-3.5 w-3.5" />
            {t("personalAssistant.check.change")}
          </Button>
        </div>
      ) : (
        <form
          className="space-y-1.5 pt-1"
          onSubmit={(event) => {
            event.preventDefault()
            if (valid && changed && !disabled && selected > Date.now() / 1000)
              onChange({ kind: "at", dueAt: selected })
            else setNow(Math.floor(Date.now() / 1000))
          }}
        >
          <label className="block space-y-1">
            <span>{t("personalAssistant.check.localTime")}</span>
            <Input
              type="datetime-local"
              className="min-w-0 max-w-full text-sm"
              value={value}
              min={localMinute(now + 60)}
              max={localMinute(expiresAt - 1)}
              disabled={disabled}
              aria-invalid={!valid}
              onChange={(event) => {
                setNow(Math.floor(Date.now() / 1000))
                setValue(event.target.value)
              }}
            />
          </label>
          <p
            role={valid ? undefined : "alert"}
            className={valid ? "text-muted-foreground" : "text-destructive"}
          >
            {t("personalAssistant.check.window", {
              time: new Date(expiresAt * 1000).toLocaleString(),
            })}
          </p>
          <div className="flex flex-wrap gap-1">
            <Button type="submit" size="sm" disabled={disabled || !valid || !changed}>
              {t(disabled ? "common.loading" : "common.apply")}
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              disabled={disabled}
              onClick={() => setEditing(false)}
            >
              {t("common.cancel")}
            </Button>
          </div>
        </form>
      )}
    </div>
  )
}

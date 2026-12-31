import { useEffect, useId, useRef, useState } from "react"
import { useTranslation } from "react-i18next"
import { Button } from "@/components/ui/button"
import { RadioPills } from "@/components/ui/radio-pills"
import { getTransportRevision, useTransport, useTransportRevision } from "@/lib/transport-provider"

import type { AssistantReportStyle } from "./usePersonalAssistant"

export function AssistantReportStyleSettings() {
  const { t } = useTranslation()
  const titleId = useId()
  const transport = useTransport()
  const revision = useTransportRevision()
  const [stored, setStored] = useState<AssistantReportStyle | null>(null)
  const [draft, setDraft] = useState<AssistantReportStyle | null>(null)
  const [feedback, setFeedback] = useState<"idle" | "saving" | "saved" | "failed">("idle")
  const [loadFailed, setLoadFailed] = useState(false)
  const active = useRef(false)
  const saving = useRef(false)
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)

  useEffect(() => {
    let cancelled = false
    active.current = true
    const current = () => !cancelled && revision === getTransportRevision()
    void transport.call<AssistantReportStyle>("get_personal_assistant_report_style").then(
      (style) => {
        if (!current()) return
        setStored(style)
        setDraft(style)
      },
      () => {
        if (current()) setLoadFailed(true)
      },
    )
    return () => {
      cancelled = true
      active.current = false
      clearTimeout(timer.current)
    }
  }, [revision, transport])

  const save = async () => {
    const current = () => active.current && revision === getTransportRevision()
    if (!current() || saving.current || draft === null || draft === stored) return
    saving.current = true
    clearTimeout(timer.current)
    setFeedback("saving")
    try {
      const style = await transport.call<AssistantReportStyle>(
        "update_personal_assistant_report_style",
        {
          reportStyle: draft,
        },
      )
      if (!current()) return
      setStored(style)
      setDraft(style)
      setFeedback("saved")
    } catch {
      if (current()) setFeedback("failed")
    } finally {
      saving.current = false
      if (current()) timer.current = setTimeout(() => setFeedback("idle"), 2000)
    }
  }

  const title = t("personalAssistant.reportStyle.title")
  return (
    <section aria-labelledby={titleId} className="mt-5 space-y-3 border-t border-border pt-5">
      <h3 id={titleId} className="text-sm font-medium">
        {title}
      </h3>
      <p className="text-sm text-muted-foreground">{t("personalAssistant.reportStyle.hint")}</p>
      {draft === null ? (
        <p role={loadFailed ? "alert" : "status"} className="text-sm text-muted-foreground">
          {loadFailed ? t("personalAssistant.reportStyle.loadFailed") : t("common.loading")}
        </p>
      ) : (
        <>
          <RadioPills
            ariaLabel={title}
            layout="wrap"
            value={draft}
            onChange={(style) => {
              setDraft(style)
              setFeedback("idle")
              clearTimeout(timer.current)
            }}
            options={[
              {
                value: "default",
                label: t("personalAssistant.reportStyle.unset"),
                disabled: feedback === "saving",
              },
              {
                value: "concise",
                label: t("personalAssistant.reportStyle.concise"),
                disabled: feedback === "saving",
              },
              {
                value: "detailed",
                label: t("personalAssistant.reportStyle.detailed"),
                disabled: feedback === "saving",
              },
            ]}
          />
          <div className="flex justify-end">
            <Button
              type="button"
              disabled={draft === stored || feedback === "saving"}
              className={
                feedback === "saved"
                  ? "text-green-600"
                  : feedback === "failed"
                    ? "text-destructive"
                    : undefined
              }
              onClick={() => void save()}
            >
              <span aria-live="polite">
                {t(
                  feedback === "saving"
                    ? "common.saving"
                    : feedback === "saved"
                      ? "common.saved"
                      : feedback === "failed"
                        ? "common.saveFailed"
                        : "personalAssistant.reportStyle.save",
                )}
              </span>
            </Button>
          </div>
        </>
      )}
    </section>
  )
}

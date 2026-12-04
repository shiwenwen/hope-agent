import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslation } from "react-i18next"
import { Loader2, RefreshCw } from "lucide-react"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { getTransport } from "@/lib/transport-provider"
import { logger } from "@/lib/logger"
import type { DesignBaselineRevision, DesignQualityRun } from "@/types/design"

type Finding = { lens: string; severity: string; message: string }
type BaselineState = { revisionId: string | null; revisions: DesignBaselineRevision[] }
type BaselineWrite = { id: string; previousRevision: string | null; restoring: boolean }
type BaselineReadback = BaselineState & { artifactId: string; operationId: string | null }
type Diff = DesignQualityRun["diffs"][number]
type BaselineStatus =
  | "current"
  | "updated"
  | "stale"
  | "staleScenarios"
  | "staleArtifact"
  | "componentUnavailable"

const BASELINE_NOT_PUBLISHED = "design_baseline_not_published"
const BASELINE_REVISION_CONFLICT = "design_baseline_revision_conflict"
const REVIEWED_SCENARIOS_CONFLICT = "design_reviewed_scenarios_conflict"
const REVIEWED_ARTIFACT_CONFLICT = "design_reviewed_artifact_conflict"
const REVIEW_UNAVAILABLE = "design_review_unavailable"
const COMPONENT_PREVIEW_UNAVAILABLE = "design_component_preview_unavailable"
const conflictMessages: Partial<Record<BaselineStatus, string>> = {
  stale: "design.review.baselineConflict",
  staleScenarios: "design.review.scenariosConflict",
  staleArtifact: "design.review.artifactConflict",
  componentUnavailable: "design.review.componentPreviewUnavailable",
}

function errorCode(error: unknown) {
  // Tauri rejects with a string; HTTP puts the code on its response error.
  return typeof error === "object" && error !== null && "code" in error ? error.code : error
}

/** Mounted only for one artifact/connection and one open review dialog. */
export function DesignQualityReview({
  artifactId,
  onClose,
  returnFocusTo,
}: {
  artifactId: string
  onClose: () => void
  returnFocusTo?: HTMLButtonElement
}) {
  const { t } = useTranslation()
  const tx = getTransport()
  const scopeRef = useRef<{ transport: typeof tx } | null>(null)
  const dismissedRef = useRef(false)
  const [attempt, setAttempt] = useState(0)
  const [loading, setLoading] = useState(true)
  const [busy, setBusy] = useState(false)
  const [run, setRun] = useState<DesignQualityRun | null>(null)
  const [findings, setFindings] = useState<Finding[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [selected, setSelected] = useState<number | null>(null)
  const [baseline, setBaseline] = useState<BaselineState>({ revisionId: null, revisions: [] })
  const [baselineStatus, setBaselineStatus] = useState<BaselineStatus>("current")
  const [pendingCheck, setPendingCheck] = useState<BaselineWrite | null>(null)
  const [reviewUnavailable, setReviewUnavailable] = useState(false)
  const markReviewUnavailable = useCallback(() => setReviewUnavailable(true), [])
  const conflictMessage = conflictMessages[baselineStatus]

  useEffect(() => {
    const scope = { transport: tx }
    scopeRef.current = scope
    setLoading(true)
    setBusy(false)
    setRun(null)
    setFindings(null)
    setError(null)
    setSelected(null)
    setBaselineStatus("current")
    setPendingCheck(null)
    setReviewUnavailable(false)
    setBaseline({ revisionId: null, revisions: [] })
    void Promise.allSettled([
      tx.call<Finding[]>("review_design_artifact_cmd", { id: artifactId }),
      tx.call<DesignQualityRun>("run_design_visual_regression_cmd", { artifactId }),
    ]).then(([staticResult, visualResult]) => {
      if (scopeRef.current !== scope || getTransport() !== tx) return
      if (
        visualResult.status === "rejected" &&
        errorCode(visualResult.reason) === COMPONENT_PREVIEW_UNAVAILABLE
      ) {
        setError("design.review.componentPreviewUnavailable")
        setLoading(false)
        return
      }
      if (staticResult.status === "fulfilled") setFindings(staticResult.value)
      if (visualResult.status === "fulfilled" && visualResult.value.artifactId === artifactId) {
        setRun(visualResult.value)
        setBaseline({
          revisionId: visualResult.value.baselineRevision,
          revisions: visualResult.value.baselineRevisions,
        })
      } else {
        setError(
          String(
            visualResult.status === "rejected" ? visualResult.reason : "artifact identity mismatch",
          ).includes("visual_scenarios_incomplete")
            ? "design.review.visualScenarioIncomplete"
            : "design.review.visualUnavailable",
        )
      }
      if (staticResult.status === "rejected") setError("design.err.load")
      setLoading(false)
    })
    return () => {
      scopeRef.current = null
    }
  }, [artifactId, tx, attempt])

  const showUpdatedBaseline = (value: BaselineState, restoring: boolean) => {
    setBaseline(value)
    setBaselineStatus("updated")
    toast.success(
      t(restoring ? "design.review.baselineRestored" : "design.review.baselineAccepted"),
    )
  }

  const checkBaseline = async (operation: BaselineWrite) => {
    const scope = scopeRef.current
    const isCurrent = () => scopeRef.current === scope && getTransport() === tx
    if (!scope || !isCurrent()) return
    try {
      const value = await tx.call<BaselineReadback>("get_design_visual_baseline_cmd", {
        artifactId,
      })
      if (!isCurrent() || value.artifactId !== artifactId) return
      if (value.revisionId && value.revisionId !== operation.previousRevision) {
        setPendingCheck(null)
        if (value.operationId === operation.id) {
          showUpdatedBaseline(value, operation.restoring)
        } else {
          setBaselineStatus("stale")
        }
      }
      // An unchanged revision can still be followed by the in-flight write.
    } catch {
      // Keep the screenshots and allow another read without submitting again.
    } finally {
      if (isCurrent()) setBusy(false)
    }
  }

  const mutate = async (revisionId?: string) => {
    const scope = scopeRef.current
    if (
      !run ||
      !scope ||
      scope.transport !== tx ||
      busy ||
      pendingCheck ||
      loading ||
      getTransport() !== tx ||
      baselineStatus === "stale" ||
      (!revisionId && (baselineStatus !== "current" || reviewUnavailable))
    )
      return
    const isCurrent = () => scopeRef.current === scope && getTransport() === tx
    const operation: BaselineWrite = {
      id: Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) =>
        byte.toString(16).padStart(2, "0"),
      ).join(""),
      previousRevision: revisionId ? baseline.revisionId : run.baselineRevision,
      restoring: Boolean(revisionId),
    }
    setBusy(true)
    try {
      const value = revisionId
        ? await tx.call<BaselineState>("restore_design_visual_baseline_cmd", {
            artifactId,
            input: {
              artifactId,
              revisionId,
              expectedRevisionId: operation.previousRevision,
              operationId: operation.id,
            },
          })
        : await tx.call<BaselineState>("accept_design_visual_baseline_cmd", {
            input: {
              artifactId,
              reviewId: run.reviewId,
              expectedArtifactHash: run.artifactHash,
              expectedScenariosHash: run.scenariosHash,
              expectedBaselineRevision: operation.previousRevision,
              operationId: operation.id,
            },
          })
      if (!isCurrent()) return
      showUpdatedBaseline(value, operation.restoring)
    } catch (e) {
      if (!isCurrent()) return
      const code = errorCode(e)
      if (code === BASELINE_REVISION_CONFLICT) {
        setBaselineStatus("stale")
        return
      }
      if (code === REVIEWED_SCENARIOS_CONFLICT) {
        setBaselineStatus("staleScenarios")
        return
      }
      if (code === REVIEWED_ARTIFACT_CONFLICT) {
        setBaselineStatus("staleArtifact")
        return
      }
      if (code === COMPONENT_PREVIEW_UNAVAILABLE) {
        setBaselineStatus("componentUnavailable")
        return
      }
      if (code === REVIEW_UNAVAILABLE) {
        markReviewUnavailable()
        return
      }
      logger.warn("design", "DesignQualityReview::baseline", "baseline operation failed", e)
      if (code === BASELINE_NOT_PUBLISHED) {
        toast.error(t("design.review.baselineFailed"))
        return
      }
      setPendingCheck(operation)
      await checkBaseline(operation)
    } finally {
      if (isCurrent()) setBusy(false)
    }
  }

  const close = () => {
    dismissedRef.current = true
    scopeRef.current = null
    onClose()
  }
  const rerunButton = (
    <Button
      size="sm"
      variant="outline"
      disabled={busy || loading}
      onClick={() => setAttempt((value) => value + 1)}
    >
      <RefreshCw className="mr-1 h-3 w-3" />
      {t("design.review.rerun", "重新审查")}
    </Button>
  )
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close()
      }}
    >
      <DialogContent
        className="max-h-[90vh] max-w-3xl overflow-y-auto"
        onCloseAutoFocus={(event) => {
          if (!dismissedRef.current || getTransport() !== tx || !returnFocusTo?.isConnected || returnFocusTo.disabled) {
            return
          }
          event.preventDefault()
          returnFocusTo.focus()
        }}
      >
        <DialogHeader>
          <DialogTitle>{t("design.review.qualityTitle", "质量审查")}</DialogTitle>
          <DialogDescription>
            {t("design.review.captureHint", "查看本轮保存的截图；接受时使用同一批画面。")}
          </DialogDescription>
        </DialogHeader>
        {loading && (
          <p role="status" className="flex items-center gap-2 text-sm">
            <Loader2 className="h-4 w-4 animate-spin" />
            {t("common.loading", "加载中")}
          </p>
        )}
        {error && (
          <p role="alert" className="text-sm text-destructive">
            {t(error)}
          </p>
        )}
        {!run && !loading && rerunButton}
        {run && (
          <div className="space-y-3">
            {run.deterministicPassed && (
              <p className="text-xs text-muted-foreground">{t("design.review.visualPassed")}</p>
            )}
            <div
              className="grid grid-cols-2 gap-2 sm:grid-cols-3"
              aria-label={t("design.review.visualTitle")}
            >
              {run.diffs.map((diff, index) => (
                <Button
                  key={`${diff.scenarioId}:${diff.viewport.width}x${diff.viewport.height}`}
                  variant="outline"
                  className="h-auto flex-col items-start px-2 py-1.5 text-xs"
                  aria-pressed={selected === index}
                  disabled={reviewUnavailable}
                  onClick={() => setSelected(index)}
                >
                  <span className="max-w-full truncate">{diff.scenarioTitle}</span>
                  <span className="whitespace-normal text-left">
                    {diff.viewport.width}×{diff.viewport.height} ·{" "}
                    {diff.changedRatio == null
                      ? t("design.review.noBaseline")
                      : `${(diff.changedRatio * 100).toFixed(2)}%`}
                    {diff.changedRatio != null && !diff.passed && (
                      <span className="text-destructive">
                        {" · "}
                        {t("design.review.viewportDifference")}
                      </span>
                    )}
                  </span>
                </Button>
              ))}
            </div>
            {selected !== null && (
              <CapturePair
                key={`${run.reviewId}:${selected}`}
                artifactId={artifactId}
                run={run}
                diff={run.diffs[selected]}
                onUnavailable={markReviewUnavailable}
              />
            )}
            {run.findings.length > 0 && (
              <div className="space-y-1 text-xs">
                <p className="font-medium">{t("design.review.staticFindings")}</p>
                <ul className="list-disc ps-4">
                  {run.findings.map((finding) => (
                    <li
                      key={finding.code}
                      className={finding.severity === "error" ? "text-destructive" : undefined}
                    >
                      {t(`design.review.staticFinding.${finding.code}`, finding.message)}
                    </li>
                  ))}
                </ul>
              </div>
            )}
            <p className="break-all text-[10px] text-muted-foreground">
              {t("design.review.captureVersion", "截图版本")} {run.artifactHash.slice(0, 12)} ·{" "}
              {run.reviewId}
            </p>
            <div className="flex flex-wrap gap-2">
              <Button
                size="sm"
                disabled={
                  busy ||
                  loading ||
                  pendingCheck !== null ||
                  baselineStatus !== "current" ||
                  reviewUnavailable ||
                  !run.reviewId
                }
                onClick={() => void mutate()}
              >
                {t("design.review.acceptBaseline")}
              </Button>
              {pendingCheck && (
                <Button
                  size="sm"
                  variant="outline"
                  disabled={busy}
                  onClick={() => {
                    setBusy(true)
                    void checkBaseline(pendingCheck)
                  }}
                >
                  {t("design.review.checkBaseline")}
                </Button>
              )}
              {rerunButton}
            </div>
            {pendingCheck && (
              <p role="status" className="text-xs text-muted-foreground">
                {t("design.review.baselineUnconfirmed")}
              </p>
            )}
            {conflictMessage && (
              <p role="alert" className="text-sm text-destructive">
                {t(conflictMessage)}
              </p>
            )}
            {reviewUnavailable && (
              <p role="alert" className="text-sm text-destructive">
                {t("design.review.reviewUnavailable")}
              </p>
            )}
            {baselineStatus === "updated" && (
              <p role="status" className="text-xs text-muted-foreground">
                {t("design.review.baselineChanged", "基线已更新；重新审查可比较新基线。")}
              </p>
            )}
            {baseline.revisions.some((r) => r.id !== baseline.revisionId) && (
              <div className="space-y-1">
                <p className="text-xs font-medium">
                  {t("design.review.baselineHistory", "已保留的基线")}
                </p>
                {baseline.revisions
                  .filter((r) => r.id !== baseline.revisionId)
                  .map((r) => (
                    <Button
                      key={r.id}
                      size="sm"
                      variant="ghost"
                      className="mr-1 text-xs"
                      disabled={
                        busy ||
                        pendingCheck !== null ||
                        baselineStatus === "stale" ||
                        !baseline.revisionId
                      }
                      onClick={() => void mutate(r.id)}
                    >
                      {t("design.review.restoreBaseline", "恢复基线")} ·{" "}
                      {new Date(r.createdAt).toLocaleString()} · {r.id.slice(0, 8)}
                    </Button>
                  ))}
              </div>
            )}
          </div>
        )}
        {findings && (findings.length > 0 || !run?.findings.length) && (
          <ul className="space-y-1 text-xs">
            {findings.length === 0 ? (
              <li>{t("design.review.allClear")}</li>
            ) : (
              findings.map((f, i) => (
                <li key={i} className="rounded border p-2">
                  {t(`design.review.lens.${f.lens}`, f.lens)} · {f.message}
                </li>
              ))
            )}
          </ul>
        )}
        <Button variant="ghost" onClick={close}>
          {t("common.close", "关闭")}
        </Button>
      </DialogContent>
    </Dialog>
  )
}

function CapturePair({
  artifactId,
  run,
  diff,
  onUnavailable,
}: {
  artifactId: string
  run: DesignQualityRun
  diff: Diff
  onUnavailable: () => void
}) {
  const { t } = useTranslation()
  const tx = getTransport()
  const [images, setImages] = useState<{ current: string; baseline?: string } | null>(null)
  const [failure, setFailure] = useState<"unavailable" | "other" | null>(null)
  useEffect(() => {
    let alive = true
    const read = async (side: "current" | "baseline", expected: string) => {
      const value = await tx.call<{ dataUrl: string; imageHash: string }>(
        "get_design_quality_image_cmd",
        {
          artifactId,
          input: {
            artifactId,
            reviewId: run.reviewId,
            scenarioId: diff.scenarioId ?? "default",
            viewport: diff.viewport,
            side,
          },
        },
      )
      if (value.imageHash !== expected || !value.dataUrl.startsWith("data:image/png;base64,"))
        throw new Error("capture identity mismatch")
      return value.dataUrl
    }
    void Promise.all([
      read("current", diff.currentHash),
      diff.baselineHash ? read("baseline", diff.baselineHash) : Promise.resolve(undefined),
    ])
      .then(([current, baseline]) => {
        if (alive && getTransport() === tx) setImages({ current, baseline })
      })
      .catch((error: unknown) => {
        if (!alive || getTransport() !== tx) return
        if (errorCode(error) === REVIEW_UNAVAILABLE) {
          setFailure("unavailable")
          onUnavailable()
        } else {
          setFailure("other")
        }
      })
    return () => {
      alive = false
    }
  }, [artifactId, tx, run.reviewId, diff, onUnavailable])
  if (failure === "unavailable") return null
  if (failure === "other")
    return (
      <p role="alert" className="text-xs text-destructive">
        {t("design.review.captureFailed", "截图不可用，请重新审查。")}
      </p>
    )
  if (!images)
    return (
      <p role="status" className="text-xs">
        {t("common.loading", "加载中")}
      </p>
    )
  return (
    <div className="grid grid-cols-2 gap-2">
      <figure>
        <figcaption className="mb-1 text-xs">
          {t("design.review.currentCapture", "本轮截图")}
        </figcaption>
        <img
          className="max-h-[40vh] w-full object-contain"
          src={images.current}
          alt={`${diff.scenarioTitle} ${t("design.review.currentCapture", "本轮截图")}`}
        />
      </figure>
      <figure>
        <figcaption className="mb-1 text-xs">
          {t("design.review.baselineCapture", "审查时基线")}
        </figcaption>
        {images.baseline ? (
          <img
            className="max-h-[40vh] w-full object-contain"
            src={images.baseline}
            alt={`${diff.scenarioTitle} ${t("design.review.baselineCapture", "审查时基线")}`}
          />
        ) : (
          <p className="text-xs text-muted-foreground">{t("design.review.noBaseline")}</p>
        )}
      </figure>
    </div>
  )
}

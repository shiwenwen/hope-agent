import { useEffect } from "react"
import { useTranslation } from "react-i18next"
import { AppWindow, Monitor, Square } from "lucide-react"
import { Button } from "@/components/ui/button"
import type { ChatStopControl } from "./SideChatPanel"
import { FRAME_CAPTURE_FAILED } from "@/lib/frame-store"
import { pauseMacControlPreview, useMacControlFrame } from "@/hooks/useMacControlFrame"
import { usePanelActionHistory } from "@/hooks/usePanelActionHistory"
import { useReplaySelection } from "@/hooks/useReplaySelection"
import { ControlPanelHeader } from "./right-panel/ControlPanelHeader"
import { FramePreview } from "./right-panel/FramePreview"
import { PanelActionTimeline } from "./right-panel/PanelActionTimeline"
import { MacQuickBar } from "./right-panel/PanelQuickBar"
import { PanelSessionStats } from "./right-panel/PanelSessionStats"

export interface MacControlPanelContentProps {
  variant: "docked" | "floating"
  sessionId?: string | null
  active?: boolean
  stopControl?: ChatStopControl | null
  onClose: () => void
  onFloat?: () => void
  integrated?: boolean
}

/** Single source of truth for the mac control panel UI (docked + floating). */
export function MacControlPanelContent({
  variant,
  sessionId,
  active = true,
  stopControl,
  onClose,
  onFloat,
  integrated = false,
}: MacControlPanelContentProps) {
  const { t } = useTranslation()
  const { frame, error, refresh, setDisplayId, displayId } = useMacControlFrame({
    sessionId,
    pollKey: variant,
    pollActive: active,
  })
  const state = frame?.backgroundState
  const { entries, stats } = usePanelActionHistory("mac-control", sessionId, !!state)
  const takenOver = state === "taken_over"
  const { replay, replayActionId, onSelect } = useReplaySelection(entries)
  const exitReplay = replay?.onExit
  useEffect(() => {
    if (takenOver) exitReplay?.()
  }, [takenOver, exitReplay])

  const title = frame?.windowTitle || frame?.frontmostApp?.name || t("settings.macControl.title")
  const live = state === "live"
  const status = state && (
    <div className="flex min-h-10 shrink-0 items-center gap-2 border-t border-border/60 px-3 py-1.5">
      <AppWindow className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
      <span role="status" className="min-w-0 flex-1 truncate text-xs text-muted-foreground">
        {t("chat.controlPanel.background.windowOnly")}
      </span>
      {stopControl && sessionId === stopControl.sessionId && (
        <Button
          type="button"
          variant="secondary"
          size="sm"
          className="h-7 shrink-0 gap-1.5 px-2"
          disabled={stopControl.pending}
          onClick={() => {
            pauseMacControlPreview(stopControl.sessionId)
            stopControl.stop()
          }}
        >
          <Square className="h-3 w-3 fill-current" />
          {t("chat.controlPanel.background.stop")}
        </Button>
      )}
    </div>
  )

  const preview = (
    <FramePreview
      jpegBase64={frame?.jpegBase64}
      alt={title}
      widthPx={frame?.widthPx}
      heightPx={frame?.heightPx}
      emptyText={
        state && state !== "live"
          ? t(`chat.controlPanel.background.${state}`)
          : t("chat.controlPanel.background.waiting")
      }
      zoom={live ? { label: t("chat.controlPanel.background.expand"), footer: status } : undefined}
      errorText={error === FRAME_CAPTURE_FAILED ? t("chat.browserPanel.captureFailed") : error}
      metaText={
        frame?.jpegBase64
          ? `${frame.widthPx}x${frame.heightPx} · ${new Date(frame.capturedAt).toLocaleTimeString()}`
          : null
      }
      variant={variant}
      replay={takenOver ? null : replay}
    />
  )

  if (variant === "floating") {
    return (
      <>
        {preview}
        {status}
      </>
    )
  }

  return (
    <>
      <ControlPanelHeader
        icon={<Monitor className="h-4 w-4 text-muted-foreground" />}
        title={title}
        onFloat={onFloat}
        onRefresh={state && !live ? undefined : () => void refresh()}
        onClose={onClose}
        showFrameControls={!integrated}
      />
      {preview}
      {status || (
        <MacQuickBar
          displayId={displayId}
          onDisplayChange={setDisplayId}
          onCaptureNow={() => void refresh()}
        />
      )}
      <PanelSessionStats {...stats} />
      <PanelActionTimeline
        entries={takenOver ? entries.map((entry) => ({ ...entry, thumbJpegBase64: null })) : entries}
        replayActionId={takenOver ? null : replayActionId}
        onSelect={onSelect}
      />
    </>
  )
}

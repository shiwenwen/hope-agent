import { useEffect, useLayoutEffect, useSyncExternalStore } from "react"
import { getTransport } from "@/lib/transport-provider"
import { createFrameStore } from "@/lib/frame-store"

// ── Types (mirror ha_mac::MacControlFramePayload) ─────────

export interface MacControlAppSummary {
  pid: number
  bundleId?: string | null
  name?: string | null
}

export interface MacControlBounds {
  x: number
  y: number
  width: number
  height: number
}

export interface MacControlFramePayload {
  sessionId?: string | null
  snapshotId: string
  backgroundState?: "live" | "taken_over" | "unavailable" | "paused" | "expired" | null
  mediaId?: string | null
  path?: string | null
  jpegBase64: string
  widthPx: number
  heightPx: number
  target?: "display" | "window"
  displayId?: number | null
  windowId?: string | null
  windowTitle?: string | null
  boundsPoints?: MacControlBounds | null
  scale?: number | null
  capturedAt: number
  frontmostApp?: MacControlAppSummary | null
  /** Action-timeline foreign key when this frame followed a recorded step. */
  actionId?: string | null
}

export interface MacControlFrameResponse {
  frame?: MacControlFramePayload | null
  error?: string | null
}

export interface MacControlDisplaySummary {
  id: number
  framePoints: MacControlBounds
  scale: number
}

export interface MacControlDisplaysResponse {
  displays: MacControlDisplaySummary[]
  error?: string | null
}

export const MAC_CONTROL_FRAME_EVENT = "mac_control:frame"

type MacControlFrameOwner = Pick<
  MacControlFramePayload,
  "sessionId" | "mediaId" | "path" | "actionId" | "backgroundState"
>

export function isMacControlToolFrameForSession(
  frame: MacControlFrameOwner,
  sessionId: string | null,
): boolean {
  return (
    !!sessionId && frame.sessionId === sessionId &&
    !!(frame.backgroundState || frame.mediaId || frame.path || frame.actionId)
  )
}

function canResume(frame: MacControlFramePayload): boolean {
  return frame.backgroundState === "live" || frame.backgroundState === "taken_over"
}

function isWindowPreview(frame: MacControlFramePayload): boolean {
  return !!frame.backgroundState && frame.target === "window" && !!frame.snapshotId &&
    !frame.path && !frame.mediaId && frame.displayId == null && !frame.frontmostApp &&
    (frame.backgroundState === "live" ? !!frame.jpegBase64 : !frame.jpegBase64 && !frame.windowTitle)
}

function emptyPreview(
  current: MacControlFramePayload,
  backgroundState: "unavailable" | "expired" | "paused",
): MacControlFramePayload {
  return {
    sessionId: current.sessionId,
    snapshotId: current.snapshotId,
    backgroundState,
    target: "window",
    widthPx: 0,
    heightPx: 0,
    capturedAt: Date.now(),
    jpegBase64: "",
  }
}

const store = createFrameStore<MacControlFramePayload>({
  name: "mac-control",
  eventName: MAC_CONTROL_FRAME_EVENT,
  clearOnDetach: true,
  // Only the caller of a manual display capture consumes its response. A
  // delayed global broadcast must never start a mirror in another session.
  acceptEvent: (frame, { sessionId }, current) => {
    if (!sessionId || frame.sessionId !== sessionId) return false
    if (frame.backgroundState) {
      // A delayed second listener must not revive a stopped or expired preview.
      if (current?.backgroundState && current.snapshotId === frame.snapshotId && canResume(frame)) {
        if (!canResume(current) || frame.capturedAt < current.capturedAt) return false
      }
      return isWindowPreview(frame)
    }
    return !current?.backgroundState
  },
  supersedesCapture: () => true,
  // A tool snapshot (including one taken before a background inspect) never
  // authorizes polling the whole desktop. Display mirroring is opt-in.
  canPoll: (frame) => !!frame && (canResume(frame) || !frame.sessionId),
  capture: async ({ displayId, sessionId }, current) => {
    if (current?.backgroundState) {
      if (!canResume(current) || !sessionId || current.sessionId !== sessionId) {
        return { frame: current, error: null }
      }
      try {
        const frame = await getTransport().call<MacControlFramePayload | null>(
          "mac_control_preview_window",
          { sessionId, previewId: current.snapshotId },
        )
        if (frame && frame.sessionId === sessionId && frame.snapshotId === current.snapshotId &&
          isWindowPreview(frame)) {
          return { frame, error: null }
        }
        return { frame: emptyPreview(current, "expired"), error: null }
      } catch {
        return { frame: emptyPreview(current, "unavailable"), error: null }
      }
    }
    const response = await getTransport().call<MacControlFrameResponse>(
      "mac_control_capture_frame",
      displayId != null ? { displayId } : undefined,
    )
    return { frame: response.frame ?? null, error: response.error ?? null }
  },
})

/** The first event opens the panel before its transport subscription exists. */
export function primeMacControlFrame(frame: MacControlFramePayload, sessionId: string | null) {
  if (!isMacControlToolFrameForSession(frame, sessionId)) return
  store.setSessionId(sessionId)
  store.receive(frame)
}

export function pauseMacControlPreview(sessionId: string) {
  const { frame } = store.getSnapshot()
  if (frame?.sessionId === sessionId && canResume(frame)) {
    store.receive(emptyPreview(frame, "paused"))
  }
}

export function useMacControlFrame(opts: {
  sessionId?: string | null
  pollKey: string
  pollActive: boolean
}) {
  const { sessionId = null, pollKey, pollActive } = opts
  useLayoutEffect(() => {
    store.setSessionId(sessionId)
  }, [sessionId])
  useEffect(() => {
    store.setPollActive(pollKey, pollActive)
    return () => store.setPollActive(pollKey, false)
  }, [pollKey, pollActive])
  const snapshot = useSyncExternalStore(store.subscribe, store.getSnapshot)
  return {
    frame: snapshot.frame?.sessionId && snapshot.frame.sessionId !== sessionId ? null : snapshot.frame,
    error: snapshot.error,
    refresh: store.refresh,
    setDisplayId: store.setDisplayId,
    // Reactive: lives in the snapshot so the display Select re-renders on
    // selection change (setDisplayId republishes).
    displayId: snapshot.displayId,
  }
}

// @vitest-environment jsdom

import { act, cleanup, renderHook } from "@testing-library/react"
import { afterEach, expect, test, vi } from "vitest"
import {
  isMacControlToolFrameForSession,
  pauseMacControlPreview,
  primeMacControlFrame,
  useMacControlFrame,
  type MacControlFramePayload,
} from "./useMacControlFrame"

const transport = vi.hoisted(() => ({
  listener: null as ((raw: unknown) => void) | null,
  call: vi.fn().mockResolvedValue({ frame: null }),
}))
vi.mock("@/lib/transport-provider", () => ({
  getTransport: () => ({ call: transport.call, listen: (_event: string, listener: (raw: unknown) => void) => {
    transport.listener = listener
    return () => { transport.listener = null }
  } }),
}))
afterEach(() => {
  cleanup()
  transport.call.mockReset().mockResolvedValue({ frame: null })
  vi.useRealTimers()
})

function frame(sessionId?: string): MacControlFramePayload {
  return { sessionId, snapshotId: "snapshot", actionId: "action", jpegBase64: "jpeg",
    capturedAt: 1, widthPx: 10, heightPx: 10 }
}

test("only the visible owner can open the panel for a tool frame", () => {
  expect(isMacControlToolFrameForSession(frame("side"), "main")).toBe(false)
  expect(isMacControlToolFrameForSession(frame("side"), "other-side")).toBe(false)
  expect(isMacControlToolFrameForSession(frame("side"), "side")).toBe(true)
  expect(isMacControlToolFrameForSession({ mediaId: "shot" }, "side")).toBe(false)
  expect(isMacControlToolFrameForSession({}, "side")).toBe(false)
})

test("session switches clear frames and reject background side events", () => {
  const { result, rerender } = renderHook(({ id }) => useMacControlFrame({
    sessionId: id, pollKey: "test", pollActive: false,
  }), { initialProps: { id: "main" } })
  act(() => { transport.listener?.(frame("side")) })
  expect(result.current.frame).toBeNull()
  act(() => { transport.listener?.(frame("main")) })
  expect(result.current.frame?.sessionId).toBe("main")
  rerender({ id: "side" })
  expect(result.current.frame).toBeNull()
  act(() => { transport.listener?.(frame("main")) })
  expect(result.current.frame).toBeNull()
  act(() => { transport.listener?.(frame("side")) })
  expect(result.current.frame?.sessionId).toBe("side")
  act(() => { transport.listener?.({ ...frame(), path: "unowned-tool.jpg" }) })
  expect(result.current.frame?.sessionId).toBe("side")
  act(() => { transport.listener?.({ ...frame(), actionId: null }) })
  // Even an ownerless poll belongs to the panel that requested it.
  expect(result.current.frame?.sessionId).toBe("side")
})

function live(sessionId: string, snapshotId = "preview"): MacControlFramePayload {
  return {
    ...frame(sessionId),
    actionId: null,
    snapshotId,
    target: "window",
    windowTitle: "Draft",
    backgroundState: "live",
  }
}

test("inspection opens before mount and polls only its own window across a container swap", async () => {
  vi.useFakeTimers()
  const target = live("owner")
  expect(isMacControlToolFrameForSession(target, "owner")).toBe(true)
  primeMacControlFrame(target, "owner")
  transport.call.mockResolvedValue({ ...target, jpegBase64: "new" })
  const options = { sessionId: "owner", pollKey: "docked", pollActive: true }
  const docked = renderHook(() => useMacControlFrame(options))
  expect(docked.result.current.frame).toEqual(target)
  await act(async () => { await vi.advanceTimersByTimeAsync(1_000) })
  expect(docked.result.current.frame?.jpegBase64).toBe("new")
  docked.unmount()
  const floating = renderHook(() => useMacControlFrame({ ...options, pollKey: "floating" }))
  expect(floating.result.current.frame?.jpegBase64).toBe("new")
  await act(async () => { await vi.advanceTimersByTimeAsync(1_000) })
  expect(transport.call.mock.calls).toEqual(Array(2).fill([
    "mac_control_preview_window", { sessionId: "owner", previewId: "preview" },
  ]))
  act(() => {
    transport.listener?.(frame("owner"))
    transport.listener?.({ ...frame(), actionId: null })
    transport.listener?.(live("foreign"))
    transport.listener?.({ ...target, target: "display", jpegBase64: "desktop" })
  })
  expect(floating.result.current.frame?.jpegBase64).toBe("new")
})

test("a background push invalidates an older display capture and stop invalidates a window poll", async () => {
  vi.useFakeTimers()
  const { result } = renderHook(() => useMacControlFrame({
    sessionId: "race", pollKey: "docked", pollActive: true,
  }))
  await act(async () => { await vi.advanceTimersByTimeAsync(1_000) })
  expect(transport.call).not.toHaveBeenCalled()
  for (const kind of ["display", "window"]) {
    let finish!: (v: unknown) => void
    transport.call.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve }))
    const work = result.current.refresh()
    act(() => {
      if (kind === "display") transport.listener?.(live("race"))
      else pauseMacControlPreview("race")
    })
    await act(async () => {
      finish(kind === "display" ? { frame: frame() } : live("race"))
      await work
    })
    expect(result.current.frame?.backgroundState).toBe(kind === "display" ? "live" : "paused")
  }
  act(() => {
    transport.listener?.(live("race"))
    primeMacControlFrame(live("race"), "race")
  })
  expect(result.current.frame?.backgroundState).toBe("paused")
  expect(result.current.frame?.jpegBase64).toBe("")
  await act(async () => { await vi.advanceTimersByTimeAsync(3_000) })
  expect(transport.call.mock.calls.map(([name]) => name)).toEqual([
    "mac_control_capture_frame", "mac_control_preview_window",
  ])
})

test("takeover discards pixels, polls only the bound window, and resumes unless stopped", async () => {
  vi.useFakeTimers()
  const original = live("handoff")
  const taken = {
    ...original, backgroundState: "taken_over" as const, capturedAt: 2,
    jpegBase64: "", windowTitle: undefined, widthPx: 0, heightPx: 0,
  }
  primeMacControlFrame(original, "handoff")
  transport.call.mockResolvedValueOnce(taken).mockResolvedValue({ ...original, capturedAt: 3, jpegBase64: "fresh" })
  const { result } = renderHook(() => useMacControlFrame({
    sessionId: "handoff", pollKey: "docked", pollActive: true,
  }))
  await act(async () => { await vi.advanceTimersByTimeAsync(1_000) })
  expect(result.current.frame).toEqual(taken)
  act(() => { transport.listener?.(original) })
  expect(result.current.frame?.jpegBase64).toBe("")
  await act(async () => { await vi.advanceTimersByTimeAsync(1_000) })
  expect(result.current.frame?.jpegBase64).toBe("fresh")
  act(() => {
    transport.listener?.({ ...taken, capturedAt: 4 })
    pauseMacControlPreview("handoff")
    transport.listener?.({ ...taken, capturedAt: Date.now() + 1 })
    transport.listener?.({ ...original, capturedAt: Date.now() + 2 })
  })
  await act(async () => { await vi.advanceTimersByTimeAsync(3_000) })
  expect(result.current.frame?.backgroundState).toBe("paused")
  expect(result.current.frame?.jpegBase64).toBe("")
  expect(transport.call.mock.calls).toEqual(Array(2).fill([
    "mac_control_preview_window", { sessionId: "handoff", previewId: "preview" },
  ]))
})

test("stale keys, mismatched owners, bad pixels and failed polls clear the preview without fallback", async () => {
  vi.useFakeTimers()
  const { result, rerender } = renderHook(({ id }) => useMacControlFrame({
    sessionId: id, pollKey: "docked", pollActive: true,
  }), { initialProps: { id: "bad" } })
  const invalid = [
    null, { sessionId: "other" }, { snapshotId: "stale" }, { target: "display" },
    { mediaId: "disk" }, { backgroundState: "paused" }, new Error("offline"),
  ]
  for (const [index, response] of invalid.entries()) {
    const target = live("bad", `preview-${index}`)
    if (response instanceof Error) transport.call.mockRejectedValueOnce(response)
    else transport.call.mockResolvedValueOnce(response ? { ...target, ...response } : null)
    act(() => { transport.listener?.(target) })
    await act(async () => { await vi.advanceTimersByTimeAsync(2_000) })
    expect(result.current.frame?.jpegBase64).toBe("")
    expect(result.current.frame?.windowTitle).toBeUndefined()
    expect(result.current.frame?.backgroundState).toBe(response instanceof Error ? "unavailable" : "expired")
  }
  rerender({ id: "fresh" })
  await act(async () => { await vi.advanceTimersByTimeAsync(3_000) })
  expect(result.current.frame).toBeNull()
  expect(transport.call.mock.calls.map(([name]) => name)).toEqual(
    Array(invalid.length).fill("mac_control_preview_window"),
  )
})

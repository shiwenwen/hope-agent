// @vitest-environment jsdom

import { act, cleanup, renderHook } from "@testing-library/react"
import { afterEach, expect, test, vi } from "vitest"
import { usePanelActionHistory, type PanelActionEntry } from "./usePanelActionHistory"

const transport = vi.hoisted(() => ({
  call: vi.fn(),
  listeners: new Map<string, (event: unknown) => void>(),
}))

vi.mock("@/lib/transport-provider", () => ({
  getTransport: () => ({
    call: transport.call,
    listen: (name: string, listener: (event: unknown) => void) => {
      transport.listeners.set(name, listener)
      return () => transport.listeners.delete(name)
    },
  }),
}))

afterEach(() => {
  cleanup()
  transport.call.mockReset()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

function record(actionId: string, sessionId = "main"): PanelActionEntry {
  return {
    actionId, sessionId, action: "background", op: "click", source: "mac_control",
    ok: true, durationMs: 100, startedAt: 1, hasFrame: true,
  }
}

test("a late history response keeps the window thumbnail already delivered to this session", async () => {
  let seed!: (entries: PanelActionEntry[]) => void
  transport.call.mockImplementation(() => new Promise((resolve) => { seed = resolve }))
  const decode = vi.fn().mockResolvedValue(undefined)
  vi.stubGlobal("Image", class {
    naturalWidth = 100
    naturalHeight = 60
    decode = decode
  })
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(
    { drawImage: vi.fn() } as unknown as CanvasRenderingContext2D,
  )
  vi.spyOn(HTMLCanvasElement.prototype, "toDataURL").mockReturnValue("data:image/jpeg;base64,thumb")
  const { result } = renderHook(() => usePanelActionHistory("mac-control", "main", true))
  act(() => transport.listeners.get("mac_control:action")?.(record("once")))
  const frame = { actionId: "once", jpegBase64: "image" }
  await act(async () => {
    const listener = transport.listeners.get("mac_control:frame")
    listener?.(frame)
    listener?.({ ...frame, sessionId: "side" })
    listener?.({ ...frame, sessionId: "main" })
  })
  expect(decode).toHaveBeenCalledTimes(1)
  await act(async () => seed([
    record("once"),
    record("other", "side"),
    { ...record("desktop"), action: "act" },
    { ...record("browser"), source: "browser" },
  ]))
  expect(result.current.entries).toEqual([{ ...record("once"), thumbJpegBase64: "thumb" }])
  expect(result.current.stats.steps).toBe(1)
})

test("switching chats clears replay immediately and ignores the old history response", async () => {
  let seed!: (entries: PanelActionEntry[]) => void
  transport.call.mockImplementationOnce(() => new Promise((resolve) => { seed = resolve }))
    .mockResolvedValueOnce([record("side-step", "side")])
  const { result, rerender } = renderHook(({ id }) => usePanelActionHistory("mac-control", id, true),
    { initialProps: { id: "main" } })
  act(() => transport.listeners.get("mac_control:action")?.(record("main-step")))
  expect(result.current.entries).toHaveLength(1)
  rerender({ id: "side" })
  expect(result.current.entries).toEqual([])
  await act(async () => seed([record("old-step")]))
  expect(result.current.entries).toEqual([record("side-step", "side")])
})

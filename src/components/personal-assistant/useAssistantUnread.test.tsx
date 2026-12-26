// @vitest-environment jsdom
import { act, cleanup, renderHook, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { TRANSPORT_EVENT_RESYNC_REQUIRED } from "@/lib/transport"
import { useAssistantUnread } from "./useAssistantUnread"

const fixture = vi.hoisted(() => ({
  revision: 1,
  call: vi.fn(),
  listeners: new Map<string, (payload?: unknown) => void>(),
  listen: (event: string, listener: (payload?: unknown) => void) => {
    fixture.listeners.set(event, listener)
    return () => fixture.listeners.delete(event)
  },
}))

vi.mock("@/lib/transport-provider", () => ({
  useTransport: () => fixture,
  useTransportRevision: () => fixture.revision,
  getTransportRevision: () => fixture.revision,
}))

const replies = { count: 2, latestMessageId: 23 }
const none = { count: 0, latestMessageId: null }
const change = (domain: string | null) =>
  fixture.listeners.get("session:unread_changed")?.({ domain, sessionId: null })

beforeEach(() => {
  fixture.revision = 1
  fixture.call.mockReset().mockResolvedValue(replies)
})
afterEach(() => {
  cleanup()
  expect(fixture.listeners.size).toBe(0)
})

describe("personal assistant chat badge", () => {
  it("waits for owner access and ignores other unread domains", async () => {
    const { result, rerender } = renderHook(useAssistantUnread, { initialProps: false })
    expect(fixture.call).not.toHaveBeenCalled()
    rerender(true)
    await waitFor(() => expect(result.current).toMatchObject(replies))
    expect(fixture.call).toHaveBeenCalledWith("get_personal_assistant_unread")
    act(() => {
      change("regular")
      change("channel")
      change("cron")
    })
    await new Promise((resolve) => setTimeout(resolve, 80))
    expect(fixture.call).toHaveBeenCalledTimes(1)
    rerender(false)
    expect(result.current).toMatchObject(none)
  })

  it("coalesces local and remote receipts and never assumes that everything was read", async () => {
    const { result } = renderHook(() => useAssistantUnread(true))
    await waitFor(() => expect(result.current).toMatchObject(replies))
    fixture.call.mockResolvedValue({ count: 1, latestMessageId: 25 })
    act(() => {
      result.current.refresh()
      change("personal_assistant")
      change("personal_assistant")
    })
    await waitFor(() => expect(result.current).toMatchObject({ count: 1, latestMessageId: 25 }))
    expect(fixture.call).toHaveBeenCalledTimes(2)
    fixture.call.mockResolvedValue(none)
    act(() => change(null))
    await waitFor(() => expect(result.current).toMatchObject(none))
  })

  it("rejects a late response from the previous owner and recovers after a resync", async () => {
    let resolve!: (value: typeof replies) => void
    fixture.call.mockImplementationOnce(
      () =>
        new Promise((done) => {
          resolve = done
        }),
    )
    const { result, rerender } = renderHook(() => useAssistantUnread(true))
    fixture.revision++
    fixture.call.mockRejectedValueOnce(new Error("older server"))
    rerender()
    await act(async () => resolve(replies))
    expect(result.current).toMatchObject(none)
    act(() => fixture.listeners.get(TRANSPORT_EVENT_RESYNC_REQUIRED)?.())
    await waitFor(() => expect(result.current).toMatchObject(replies))
    fixture.revision++
    fixture.call.mockResolvedValue(none)
    rerender()
    expect(result.current).toMatchObject(none)
  })

  it("does not let a slow, stale count undo a newer read on the same connection", async () => {
    let resolve!: (value: typeof replies) => void
    fixture.call.mockImplementationOnce(
      () =>
        new Promise((done) => {
          resolve = done
        }),
    )
    const { result } = renderHook(() => useAssistantUnread(true))
    fixture.call.mockResolvedValue(none)
    act(() => window.dispatchEvent(new Event("focus")))
    await waitFor(() => expect(fixture.call).toHaveBeenCalledTimes(2))
    await act(async () => resolve(replies))
    expect(result.current).toMatchObject(none)
  })
})

// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react"
import { afterEach, describe, expect, test, vi } from "vitest"
import BrowserPanel from "./BrowserPanel"
import { MacControlPanelContent } from "./MacControlPanelContent"
import { PanelActionTimeline } from "./right-panel/PanelActionTimeline"
import { primeMacControlFrame } from "@/hooks/useMacControlFrame"
import CanvasPanel from "./CanvasPanel"
import { FileBrowserPanel } from "./FileBrowserPanel"
import { TooltipProvider } from "@/components/ui/tooltip"

const transportMock = vi.hoisted(() => ({
  call: vi.fn((name: string) => {
    if (name === "list_canvas_projects_by_session") {
      return Promise.resolve([
        {
          id: "canvas-1",
          title: "Canvas Preview",
          contentType: "html",
          projectPath: "/tmp/canvas-1",
          sessionId: "s1",
        },
      ])
    }
    if (name === "mac_control_capture_frame") return Promise.resolve({})
    return Promise.resolve(null)
  }),
  listen: vi.fn(() => () => {}),
  resolveAssetUrl: vi.fn((path: string) => path),
  artifactPreviewUrl: vi.fn(async (id: string) => `/api/canvas/projects/${id}/index.html`),
}))

vi.mock("react-i18next", () => ({
  useTranslation: () => ({
    t: (key: string, fallback?: string) => (typeof fallback === "string" ? fallback : key),
  }),
  // Needed by src/i18n/i18n.ts, pulled in transitively via chatUtils
  // (PanelActionTimeline reuses its formatDuration).
  initReactI18next: { type: "3rdParty", init: () => {} },
}))

vi.mock("@/lib/transport-provider", () => ({
  getTransport: () => transportMock,
  useTransport: () => transportMock,
  useTransportRevision: () => 0,
}))

vi.mock("@/lib/transport", () => ({
  isTauriMode: () => false,
  parsePayload: (raw: unknown) => raw,
}))

vi.mock("@tauri-apps/api/webviewWindow", () => ({
  WebviewWindow: class {
    once() {}
    close() {
      return Promise.resolve()
    }
  },
}))

vi.mock("@tauri-apps/api/window", () => ({
  LogicalSize: class {
    width: number
    height: number

    constructor(width: number, height: number) {
      this.width = width
      this.height = height
    }
  },
  getCurrentWindow: () => ({ setMinSize: vi.fn() }),
}))

vi.mock("./project/file-browser/FileBrowserView", () => ({
  FileBrowserView: () => <div>File browser body</div>,
}))

vi.mock("@/components/team/useTeam", () => ({
  useTeam: () => ({
    team: { id: "team-1", name: "Product Team", status: "running" },
    members: [],
    messages: [],
    tasks: [],
    sendMessage: vi.fn(),
    hasMore: false,
    loadingMore: false,
    loadMoreMessages: vi.fn(),
  }),
}))

afterEach(() => {
  cleanup()
  vi.clearAllMocks()
})

function renderPanel(ui: React.ReactNode) {
  return render(<TooltipProvider>{ui}</TooltipProvider>)
}

describe("docked panel contract", () => {
  test("background timeline distinguishes observed results from submissions", () => {
    const item = {
      action: "background", source: "mac_control" as const, ok: true,
      startedAt: 1, durationMs: 50, hasFrame: false,
    }
    renderPanel(<PanelActionTimeline replayActionId={null} onSelect={vi.fn()} entries={[
      { ...item, op: "click", actionId: "one", verified: true },
      { ...item, op: "hotkey", actionId: "two", verified: false },
      { ...item, op: "menu", actionId: "legacy" },
      { ...item, op: "visual_click", actionId: "three", verified: true },
      { ...item, op: "type", actionId: "four", ok: false, error: "failed" },
    ]} />)
    expect(screen.getAllByText(/background\.verified/)).toHaveLength(2)
    expect(screen.getAllByText(/background\.submitted/)).toHaveLength(2)
    expect(screen.getByText(/failed/)).toBeTruthy()
  })

  test("a takeover closes an expanded preview and removes pixels until the window is released", async () => {
    const sessionId = "handoff"
    transportMock.call.mockResolvedValueOnce([{
      actionId: "old-click", action: "background", source: "mac_control", sessionId,
      op: "click", ok: true, verified: true, startedAt: 1, durationMs: 40, hasFrame: true,
      thumbJpegBase64: "eQ==",
    }])
    const target = {
      sessionId, snapshotId: "hand", backgroundState: "live", target: "window",
      windowTitle: "Editor", jpegBase64: "eA==", widthPx: 500, heightPx: 392, capturedAt: 1,
    } as const
    primeMacControlFrame(target, sessionId)
    renderPanel(<MacControlPanelContent sessionId={sessionId} variant="docked" onClose={vi.fn()} />)
    fireEvent.click(screen.getByRole("button", { name: "chat.controlPanel.background.expand" }))
    expect(await screen.findByRole("dialog", { name: "Editor" })).toBeTruthy()
    await waitFor(() => expect(document.querySelectorAll('img[alt=""]')).toHaveLength(1))
    act(() => primeMacControlFrame({
      ...target, capturedAt: 2, backgroundState: "taken_over", windowTitle: undefined,
      jpegBase64: "", widthPx: 0, heightPx: 0,
    }, sessionId))
    expect(screen.getByText("chat.controlPanel.background.taken_over")).toBeTruthy()
    expect(screen.queryByRole("img")).toBeNull()
    expect(screen.queryByRole("dialog")).toBeNull()
    expect(document.querySelectorAll("img")).toHaveLength(0)
    act(() => primeMacControlFrame({ ...target, capturedAt: 3 }, sessionId))
    expect(document.querySelectorAll('img[alt=""]')).toHaveLength(1)
    expect(screen.getByRole("img").getAttribute("alt")).toBe("Editor")
  })

  test.each(["docked", "floating"] as const)("scopes and expands a %s background preview", async (variant) => {
    const sessionId = `test-${variant}`
    const stop = vi.fn()
    primeMacControlFrame({
      sessionId, snapshotId: "window-preview", backgroundState: "live", target: "window",
      windowTitle: "Synthetic window", jpegBase64: "eA==", widthPx: 500, heightPx: 392, capturedAt: 1,
    }, sessionId)
    renderPanel(<MacControlPanelContent
      variant={variant}
      sessionId={sessionId}
      onClose={vi.fn()}
      stopControl={{ sessionId, pending: false, stop }}
    />)
    expect(screen.getByText("chat.controlPanel.background.windowOnly")).toBeTruthy()
    expect(screen.queryByText("chat.controlPanel.quick.captureNow")).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "chat.controlPanel.background.expand" }))
    const dialog = await screen.findByRole("dialog", { name: "Synthetic window" })
    expect(within(dialog).getByRole("img").getAttribute("src")).toBe("data:image/jpeg;base64,eA==")
    fireEvent.click(within(dialog).getByRole("button", { name: "chat.controlPanel.background.stop" }))
    expect(stop).toHaveBeenCalledOnce()
    expect(screen.getByText("chat.controlPanel.background.paused")).toBeTruthy()
    expect(screen.queryByRole("img")).toBeNull()
    expect(transportMock.call.mock.calls.map(([name]) => name)).toEqual(["tool_recent_actions"])
  })

  test("never offers another turn's stop button or a display capture for an unavailable preview", () => {
    primeMacControlFrame({
      sessionId: "side", snapshotId: "missing", backgroundState: "unavailable", target: "window",
      jpegBase64: "", widthPx: 0, heightPx: 0, capturedAt: 2,
    }, "side")
    renderPanel(<MacControlPanelContent
      variant="docked" sessionId="side" onClose={vi.fn()}
      stopControl={{ sessionId: "main", pending: false, stop: vi.fn() }}
    />)
    expect(screen.getByText("chat.controlPanel.background.unavailable")).toBeTruthy()
    expect(screen.queryByRole("img")).toBeNull()
    expect(screen.queryByText("chat.controlPanel.background.stop")).toBeNull()
    expect(screen.queryByText("chat.controlPanel.quick.captureNow")).toBeNull()
    expect(screen.queryByRole("button", { name: "chat.browserPanel.refresh" })).toBeNull()
  })

  test("BrowserPanel keeps refresh but delegates float and close to the workbench", () => {
    renderPanel(<BrowserPanel onClose={() => {}} onFloat={() => {}} />)

    expect(screen.getByRole("button", { name: "chat.browserPanel.refresh" })).toBeTruthy()
    expect(screen.queryByRole("button", { name: "chat.controlPanel.floatWindow" })).toBeNull()
    expect(screen.queryByRole("button", { name: "chat.browserPanel.close" })).toBeNull()
  })

  test("FileBrowserPanel renders its browser body inside the shell", () => {
    renderPanel(
      <FileBrowserPanel scope="session" scopeId="s1" rootPath="/repo" sessionId="s1" visible onClose={() => {}} />,
    )

    expect(screen.getByText("File browser body")).toBeTruthy()
  })

  test("CanvasPanel is interactive immediately when the shared dock requests mount animation", async () => {
    const requestFrame = vi.spyOn(window, "requestAnimationFrame").mockImplementation(() => 1)
    const { container } = renderPanel(<CanvasPanel currentSessionId="s1" visible animateOnMount />)

    await waitFor(() => expect(screen.getByText("Canvas Preview")).toBeTruthy())
    const shell = container.firstElementChild as HTMLElement
    expect(shell.getAttribute("aria-hidden")).toBeNull()
    expect(shell.hasAttribute("inert")).toBe(false)
    requestFrame.mockRestore()
  })
})

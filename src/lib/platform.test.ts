import { afterEach, expect, it, vi } from "vitest"
import { usesMacOverlayTitleBar } from "./platform"
import { isTauriMode } from "./transport"

vi.mock("./transport", () => ({ isTauriMode: vi.fn() }))

afterEach(() => {
  vi.unstubAllGlobals()
  vi.resetAllMocks()
})

it("reserves the macOS controls for main and space windows before choosing a screen", () => {
  vi.stubGlobal("navigator", { platform: "MacIntel" })
  vi.mocked(isTauriMode).mockReturnValue(true)
  for (const windowType of [null, "main", "space"]) {
    expect(usesMacOverlayTitleBar(windowType)).toBe(true)
  }
  for (const windowType of ["help", "plan", "files", "pet", "quickchat"]) {
    expect(usesMacOverlayTitleBar(windowType)).toBe(false)
  }
})

it.each([
  ["MacIntel", false],
  ["Win32", true],
  ["Linux x86_64", true],
] as const)("keeps normal title bars on %s (desktop %s)", (platform, desktop) => {
  vi.stubGlobal("navigator", { platform })
  vi.mocked(isTauriMode).mockReturnValue(desktop)
  expect(usesMacOverlayTitleBar(null)).toBe(false)
  expect(usesMacOverlayTitleBar("space")).toBe(false)
})

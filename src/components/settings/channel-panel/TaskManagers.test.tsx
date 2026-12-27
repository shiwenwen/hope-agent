// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, expect, test, vi } from "vitest"
import EditAccountDialog from "./EditAccountDialog"
import type { ChannelAccountConfig } from "./types"

const transport = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock("@/lib/transport-provider", () => ({
  getTransport: () => transport,
  useTransport: () => transport,
}))
vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }))
vi.mock("./WeChatConnectSection", () => ({ default: () => null }))
vi.mock("./TelegramConnectionFields", () => ({ default: () => null }))
vi.mock("./TelegramGroupConfig", () => ({ default: () => null }))
vi.mock("@/components/common/ChannelIcon", () => ({ default: () => null }))

function editor(channelId: string, ids: string[]) {
  const saved = vi.fn()
  const account: ChannelAccountConfig = {
    id: "test",
    channelId,
    label: "Fixture",
    enabled: true,
    credentials: {},
    settings: { taskManagerIds: ids, custom: "preserved" },
    security: {
      dmPolicy: "open", groupPolicy: "open", userAllowlist: [], groupAllowlist: [],
      adminIds: ["admin"], groups: {}, channels: {},
    },
  }
  render(<EditAccountDialog open account={account} onSaved={saved} onOpenChange={vi.fn()} agents={[]} plugins={[]} />)
  return saved
}

const previousScroll = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollIntoView")

beforeEach(() => {
  transport.call.mockReset().mockResolvedValue(undefined)
  Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: vi.fn() })
})

afterEach(() => {
  cleanup()
  if (previousScroll) Object.defineProperty(HTMLElement.prototype, "scrollIntoView", previousScroll)
  else Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView")
})

test.each(["wechat", "telegram", "feishu"])("saves only explicit manager IDs for %s", async (channel) => {
  const saved = editor(channel, [])
  const field = screen.getByLabelText("channels.taskManagers")
  fireEvent.change(field, { target: { value: "mobile-owner" } })
  fireEvent.keyDown(field, { key: "Enter" })
  fireEvent.click(screen.getByRole("button", { name: "common.save" }))
  await waitFor(() => expect(saved).toHaveBeenCalledOnce())
  expect(transport.call).toHaveBeenCalledWith("channel_update_account",
    expect.objectContaining({
      settings: expect.objectContaining({
        expectedTaskManagerIds: [], taskManagerIds: ["mobile-owner"], custom: "preserved",
      }),
      security: expect.objectContaining({ adminIds: ["admin"], userAllowlist: [] }),
    }),
  )
})

test("removing the last manager sends an explicit empty list", async () => {
  const saved = editor("feishu", ["owner"])
  fireEvent.click(screen.getByRole("button", { name: "channels.remove owner" }))
  fireEvent.click(screen.getByRole("button", { name: "common.save" }))
  await waitFor(() => expect(saved).toHaveBeenCalledOnce())
  expect(transport.call).toHaveBeenCalledWith("channel_update_account", expect.objectContaining({
    settings: expect.objectContaining({ taskManagerIds: [], expectedTaskManagerIds: ["owner"] }),
  }))
})

test("other channels do not offer mobile task management", () => {
  editor("slack", [])
  expect(screen.queryByLabelText("channels.taskManagers")).toBeNull()
})

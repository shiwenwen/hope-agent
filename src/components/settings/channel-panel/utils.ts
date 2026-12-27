import type { TFunction } from "i18next"
import type { ChannelAccountConfig, WeChatConnection } from "./types"

// Must match DUPLICATE_CREDENTIAL_ERROR_PREFIX in
// crates/ha-core/src/channel/accounts.rs.
export const DUPLICATE_CREDENTIAL_ERROR_PREFIX = "DUPLICATE_CREDENTIAL"

export function parseChannelSaveError(e: unknown, t: TFunction): string {
  const raw = String(e)
  const marker = `${DUPLICATE_CREDENTIAL_ERROR_PREFIX}:`
  const idx = raw.indexOf(marker)
  if (idx === -1) return raw
  const label = raw.slice(idx + marker.length).trim()
  return t("channels.duplicateCredential", { label })
}

export function formatUptime(secs: number): string {
  if (secs < 60) return `${secs}s`
  if (secs < 3600) return `${Math.floor(secs / 60)}m`
  if (secs < 86400) return `${Math.floor(secs / 3600)}h ${Math.floor((secs % 3600) / 60)}m`
  return `${Math.floor(secs / 86400)}d ${Math.floor((secs % 86400) / 3600)}h`
}

export function readTelegramApiRoot(settings: unknown): string {
  if (!settings || typeof settings !== "object" || Array.isArray(settings)) return ""
  const value = (settings as Record<string, unknown>).apiRoot
  return typeof value === "string" ? value.trim() : ""
}

/** Return a fresh settings object with a normalized Telegram API root.
 * Empty input removes the key so absence remains the canonical representation
 * of the official Telegram endpoint. */
export function withTelegramApiRoot(settings: unknown, apiRoot: string): Record<string, unknown> {
  const next =
    settings && typeof settings === "object" && !Array.isArray(settings)
      ? { ...(settings as Record<string, unknown>) }
      : {}
  const normalized = apiRoot.trim()
  if (normalized) {
    next.apiRoot = normalized
  } else {
    delete next.apiRoot
  }
  return next
}

export function getWeChatConnectionFromAccount(
  account: ChannelAccountConfig | null,
): WeChatConnection | null {
  if (!account || account.channelId !== "wechat") return null

  const credentials = account.credentials as Record<string, string | undefined>
  const settings = account.settings as Record<string, string | undefined>
  const botToken = credentials.token?.trim()
  const baseUrl = settings.baseUrl?.trim() || credentials.baseUrl?.trim()

  if (!botToken || !baseUrl) return null

  return {
    botToken,
    baseUrl,
    remoteAccountId: credentials.remoteAccountId ?? null,
    userId: credentials.userId ?? null,
  }
}

export function defaultWeChatLabel(connection: WeChatConnection): string {
  const identity = connection.userId?.trim() || connection.remoteAccountId?.trim()
  return identity ? `WeChat ${identity}` : "WeChat"
}

/** Keep custom group policies intact; only explicitly added WeCom group IDs
 * receive the first-version no-mention text policy. */
export function withWeComGroups(
  current: Record<string, import("./types").TelegramGroupConfig>,
  raw: string,
): Record<string, import("./types").TelegramGroupConfig> {
  const result = new Map<string, import("./types").TelegramGroupConfig>()
  for (const entry of raw
    .split(/[\n,]/)
    .map((value) => value.trim())
    .filter(Boolean)) {
    const id =
      entry.startsWith("group:") || Object.hasOwn(current, entry) ? entry : `group:${entry}`
    if ((id === "group:*" || id === "*") && !Object.hasOwn(current, id)) continue
    if (
      id === "group:" ||
      Array.from(id).some(
        (character) => character.charCodeAt(0) < 32 || character.charCodeAt(0) === 127,
      )
    )
      continue
    result.set(
      id,
      current[id] ?? { requireMention: false, enabled: true, allowFrom: [], topics: {} },
    )
  }
  return Object.fromEntries(result)
}

export function readWeComGroups(current: Record<string, unknown>): string {
  return Object.keys(current).join("\n")
}

// Never infer task access from DM policy, the recipient list or channel admins.
export function readTaskManagerIds(settings: unknown): string[] {
  const ids = (settings as Record<string, unknown> | null)?.taskManagerIds
  if (!Array.isArray(ids)) return []
  return [...new Set(ids.filter((id): id is string =>
    typeof id === "string" && id.length > 0 && id.trim() === id && id !== "*",
  ))]
}

export function taskManagerSettings(
  settings: unknown,
  next: string[],
): Record<string, unknown> {
  const previous = readTaskManagerIds(settings)
  if (JSON.stringify(previous) === JSON.stringify(next)) return {}
  // Consumed under the config writer lock. Never persist the expected value.
  return { taskManagerIds: next, expectedTaskManagerIds: previous }
}

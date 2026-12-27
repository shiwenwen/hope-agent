export const assistantImPlatforms = [
  "telegram",
  "feishu",
  "lark",
  "wechat",
  "qqbot",
  "wecom",
  "discord",
  "slack",
  "whatsapp",
  "signal",
  "imessage",
  "line",
  "googlechat",
  "irc",
] as const

export type AssistantImPlatform = (typeof assistantImPlatforms)[number]

export type Configure = (payload: Record<string, unknown>) => Promise<void>

export const privateImFields = {
  wecom: [
    ["botId", "channels.wecomBotId"],
    ["secret", "channels.wecomSecret", true],
  ],
  discord: [["token", "channels.botToken", true]],
  slack: [
    ["botToken", "channels.slackBotToken", true],
    ["appToken", "channels.slackAppToken", true],
  ],
  whatsapp: [
    ["baseUrl", "channels.whatsappBaseUrl"],
    ["token", "personalAssistant.im.bridgeToken", true],
  ],
  signal: [
    ["account", "channels.signalAccount"],
    ["port", "channels.ircPort"],
  ],
  imessage: [],
  line: [
    ["channelAccessToken", "channels.lineAccessToken", true],
    ["channelSecret", "channels.lineChannelSecret", true],
  ],
  googlechat: [
    ["projectNumber", "channels.gchatProjectNumber"],
    ["credentialsJson", "channels.gchatCredentials", true],
  ],
  irc: [
    ["server", "channels.ircServer"],
    ["nick", "channels.ircNick"],
    ["password", "personalAssistant.im.saslPassword", true],
  ],
} as const

export type PrivatePlatform = keyof typeof privateImFields
export type Field = readonly [string, string, boolean?]

export function hasPrivateLogin(platform: AssistantImPlatform): platform is PrivatePlatform {
  return Object.hasOwn(privateImFields, platform)
}

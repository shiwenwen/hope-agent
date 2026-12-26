import { MAX_WIDGET_PAYLOAD_LENGTH, parseWidget } from "./widgets"

type AnswerPart =
  | { kind: "markdown"; offset: number; text: string }
  | { kind: "widget"; offset: number; payload?: string; complete: boolean }
  | { kind: "pending"; offset: number }

const OPENER = "\x60\x60\x60hope-ui"
const MAX_WIDGETS_PER_BLOCK = 8
const FENCE_LINE = /^ {0,3}(\x60{3,}|~{3,})([^\r\n]*)\r?$/gm

export function hasIntelligentUi(source: string): boolean {
  return source.includes(OPENER)
}

/** Split only the reserved, top-level fence. Other Markdown fences own all
 * their contents, including examples that happen to contain our delimiter. */
export function answerParts(source: string, streaming = false): AnswerPart[] {
  if (!source.includes("\x60\x60\x60")) return [{ kind: "markdown", offset: 0, text: source }]

  const parts: AnswerPart[] = []
  let plainStart = 0
  let widgetCount = 0
  let open: { marker: string; widgetOffset?: number; payloadStart: number } | undefined

  function addMarkdown(end: number) {
    if (plainStart < end) {
      parts.push({ kind: "markdown", offset: plainStart, text: source.slice(plainStart, end) })
    }
  }

  for (const match of source.matchAll(FENCE_LINE)) {
    const lineStart = match.index
    const lineEnd = lineStart + match[0].length
    const nextLine = source[lineEnd] === "\n" ? lineEnd + 1 : lineEnd
    const [, marker, info] = match
    if (open) {
      const closes =
        marker[0] === open.marker[0] && marker.length >= open.marker.length && !info.trim()
      if (!closes || (streaming && lineEnd === source.length)) continue
      if (open.widgetOffset !== undefined) {
        const payload =
          widgetCount < MAX_WIDGETS_PER_BLOCK &&
          lineStart - open.payloadStart <= MAX_WIDGET_PAYLOAD_LENGTH
            ? source.slice(open.payloadStart, lineStart)
            : undefined
        parts.push({ kind: "widget", offset: open.widgetOffset, payload, complete: true })
        widgetCount++
        plainStart = nextLine
      }
      open = undefined
      continue
    }

    // Backtick fence info strings cannot contain a backtick (CommonMark).
    if (marker[0] === "\x60" && info.includes("\x60")) continue
    const isWidget = match[0].trimEnd() === OPENER
    if (isWidget) {
      addMarkdown(lineStart)
      plainStart = source.length
    }
    open = { marker, widgetOffset: isWidget ? lineStart : undefined, payloadStart: nextLine }
  }

  if (open?.widgetOffset !== undefined) {
    parts.push(
      streaming
        ? { kind: "pending", offset: open.widgetOffset }
        : {
            kind: "widget",
            offset: open.widgetOffset,
            complete: false,
            payload:
              source.length - open.payloadStart <= MAX_WIDGET_PAYLOAD_LENGTH
                ? source.slice(open.payloadStart)
                : undefined,
          },
    )
  } else {
    const lastLine = source.lastIndexOf("\n") + 1
    const tail = source.slice(lastLine)
    // Hold the prefix of a new reserved delimiter until it can be classified.
    const startingWidget =
      streaming &&
      lastLine >= plainStart &&
      tail.startsWith("\x60\x60\x60") &&
      OPENER.startsWith(tail) &&
      (!open || open.payloadStart === source.length)
    addMarkdown(startingWidget ? lastLine : source.length)
  }
  return parts
}

export function readableAnswer(source: string, streaming = false): string {
  if (!streaming && !hasIntelligentUi(source)) return source
  return answerParts(source, streaming)
    .map((part) => {
      if (part.kind === "markdown") return part.text
      if (part.kind !== "widget" || part.payload === undefined) return ""
      const { summary } = parseWidget(part.payload)
      return summary ? summary + "\n\n" : ""
    })
    .join("")
}

/** URL previews may inspect ordinary Markdown only, never the component data. */
export function answerMarkdown(source: string): string {
  if (!hasIntelligentUi(source)) return source
  return answerParts(source)
    .filter((part) => part.kind === "markdown")
    .map((part) => part.text)
    .join("\n")
}

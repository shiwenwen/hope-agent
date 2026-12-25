import { memo } from "react"
import { useTranslation } from "react-i18next"
import MarkdownRenderer from "@/components/common/MarkdownRenderer"
import PlainTextRenderer from "@/components/common/PlainTextRenderer"
import type { ContentRenderMode } from "@/types/chat"
import { answerParts, readableAnswer } from "./response"
import { InlineWidget } from "./InlineWidget"
import { parseWidget } from "./widgets"

interface AnswerTextProps {
  content: string
  isStreaming: boolean
  mode: ContentRenderMode
  storagePrefix?: string
}

// Memoize individual completed frames, not the changing Markdown response.
// Stream updates after a widget shouldn't rerun its validation or chart layout.
const WidgetFrame = memo(function WidgetFrame({
  payload,
  complete,
  storageKey,
}: {
  payload?: string
  complete: boolean
  storageKey?: string
}) {
  const { t } = useTranslation()
  const parsed = payload === undefined ? null : parseWidget(payload)
  if (complete && parsed?.widget) {
    return (
      <div className="my-3 min-w-0">
        <InlineWidget key={payload} widget={parsed.widget} storageKey={storageKey} />
      </div>
    )
  }
  return (
    <p className="my-2 text-sm break-words text-muted-foreground">
      {parsed?.summary ?? t("chat.intelligentUi.unavailable")}
    </p>
  )
})

export function AnswerText({ content, isStreaming, mode, storagePrefix }: AnswerTextProps) {
  if (mode === "text") {
    return <PlainTextRenderer content={readableAnswer(content, isStreaming)} />
  }

  const parts = answerParts(content, isStreaming)
  return parts.map((part, index) => {
    if (part.kind === "markdown") {
      return (
        <MarkdownRenderer
          key={part.offset}
          content={part.text}
          isStreaming={isStreaming && index === parts.length - 1}
        />
      )
    }
    if (part.kind === "pending") return null
    return (
      <WidgetFrame
        key={part.offset}
        payload={part.payload}
        complete={part.complete}
        storageKey={storagePrefix ? [storagePrefix, part.offset].join(":") : undefined}
      />
    )
  })
}

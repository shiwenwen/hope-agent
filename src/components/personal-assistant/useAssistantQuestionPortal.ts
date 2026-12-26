import { useCallback, useState } from "react"
import type { AskUserQuestionGroup } from "@/components/chat/ask-user/AskUserQuestionBlock"

type Identity = Pick<AskUserQuestionGroup, "requestId" | "sessionId">
export type AssistantQuestionOutlet = Identity & { attach: (node: HTMLDivElement | null) => void }

// Only the exact question already in chat can move into an expanded item.
// Keep the form mounted so its draft, errors and in-flight submit move with it.
export function useAssistantQuestionPortal(group?: AskUserQuestionGroup | null) {
  const requestId = group?.requestId
  const sessionId = group?.sessionId
  const [host, setHost] = useState<(Identity & { node: HTMLDivElement }) | null>(null)
  const attach = useCallback(
    (node: HTMLDivElement | null) => {
      setHost(node && requestId && sessionId ? { requestId, sessionId, node } : null)
    },
    [requestId, sessionId],
  )
  return {
    outlet: requestId && sessionId ? { requestId, sessionId, attach } : undefined,
    target: host && host.requestId === requestId && host.sessionId === sessionId ? host.node : null,
  }
}

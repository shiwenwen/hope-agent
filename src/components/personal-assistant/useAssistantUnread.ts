import { useCallback, useEffect, useRef, useState } from "react"
import { TRANSPORT_EVENT_RESYNC_REQUIRED } from "@/lib/transport"
import { getTransportRevision, useTransport, useTransportRevision } from "@/lib/transport-provider"

interface AssistantUnread {
  count: number
  latestMessageId: number | null
}

const empty: AssistantUnread = { count: 0, latestMessageId: null }

// Keep this optional query independent of the inbox. An older server can
// still serve requests, watches and updates without supporting chat counts.
export function useAssistantUnread(authorized: boolean) {
  const transport = useTransport()
  const revision = useTransportRevision()
  const [snapshot, setSnapshot] = useState({ ...empty, revision })
  const invalidate = useRef<() => void>(() => {})
  const refresh = useCallback(() => invalidate.current(), [])

  useEffect(() => {
    setSnapshot({ ...empty, revision })
    if (!authorized) return
    let generation = 0
    let timer: ReturnType<typeof setTimeout> | undefined
    const load = async () => {
      const request = ++generation
      try {
        const next = await transport.call<AssistantUnread>("get_personal_assistant_unread")
        if (request !== generation || revision !== getTransportRevision()) return
        if (!Number.isSafeInteger(next.count) || next.count < 0) return
        if (next.count > 0 && !Number.isSafeInteger(next.latestMessageId)) return
        setSnapshot({ count: next.count, latestMessageId: next.latestMessageId, revision })
      } catch {
        // A failed refresh is not a read receipt. Retry on focus or resync.
      }
    }
    // Coalesce the read command's completion with the broadcast from the
    // same write. The event is a hint only, never a counter increment.
    const schedule = () => {
      generation++
      if (timer !== undefined) return
      timer = setTimeout(() => {
        timer = undefined
        void load()
      }, 50)
    }
    invalidate.current = schedule
    const offUnread = transport.listen("session:unread_changed", (raw) => {
      const domain = (raw as { domain?: string | null } | null)?.domain
      if (!domain || domain === "personal_assistant") schedule()
    })
    const offResync = transport.listen(TRANSPORT_EVENT_RESYNC_REQUIRED, schedule)
    const onVisible = () => {
      if (document.visibilityState === "visible") schedule()
    }
    window.addEventListener("focus", onVisible)
    document.addEventListener("visibilitychange", onVisible)
    void load()
    return () => {
      generation++
      invalidate.current = () => {}
      clearTimeout(timer)
      offUnread()
      offResync()
      window.removeEventListener("focus", onVisible)
      document.removeEventListener("visibilitychange", onVisible)
    }
  }, [authorized, transport, revision])

  const unread = authorized && snapshot.revision === revision ? snapshot : empty
  return { count: unread.count, latestMessageId: unread.latestMessageId, refresh }
}

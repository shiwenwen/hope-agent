import { useEffect, useState } from "react"
import { logger } from "@/lib/logger"
import { getTransport } from "@/lib/transport-provider"
import type { SessionSearchResult } from "@/types/chat"
import { sortSessionSearchResults } from "../chatUtils"
import { SEARCH_LIMIT } from "../hooks/constants"
import {
  filterGlobalSessionSearchResults,
  GLOBAL_SESSION_SEARCH_TYPES,
  type SessionSearchScope,
} from "./sessionListModel"

interface SearchPage {
  query: string
  scope: SessionSearchScope
  revision: number
  results: SessionSearchResult[] | null
  truncated: boolean
}

/** Only expose hits for the current request, including during the debounce window.
 * A Codex re-import can replace message IDs even when the query stays the same. */
export function useSessionSearch(query: string, scope: SessionSearchScope, revision: number) {
  const [page, setPage] = useState<SearchPage>()
  useEffect(() => {
    if (!query) return
    let cancelled = false
    const timer = window.setTimeout(async () => {
      try {
        const hits = await getTransport().call<SessionSearchResult[]>("search_sessions_cmd", {
          query,
          limit: SEARCH_LIMIT,
          // Filter before LIMIT so hidden types cannot crowd out visible hits.
          types: scope === "all" ? GLOBAL_SESSION_SEARCH_TYPES : [scope],
        })
        if (cancelled) return
        setPage({
          query,
          scope,
          revision,
          results: sortSessionSearchResults(filterGlobalSessionSearchResults(hits)),
          truncated: hits.length >= SEARCH_LIMIT,
        })
      } catch (error) {
        if (cancelled) return
        logger.error("chat", "SessionSearchDialog::search", "Search failed", error)
        setPage({ query, scope, revision, results: null, truncated: false })
      }
    }, 220)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [query, scope, revision])

  return page?.query === query && page.scope === scope && page.revision === revision
    ? page
    : undefined
}

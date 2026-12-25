import { useQuery } from '@tanstack/react-query'
import { useEffect, useState } from 'react'
import { trackFeatureAction } from '../lib/telemetry-track'
import type { SearchResponse } from '../types/generated'

interface UseSearchOptions {
  limit?: number
  enabled?: boolean
  /** Keep only sessions of this project (id, name or folder). */
  project?: string | null
  /** Keep only sessions on this branch. */
  branch?: string | null
}

export function useSearch(query: string, options: UseSearchOptions = {}) {
  const { limit = 20, enabled = true, project, branch } = options

  // Debounce query by 200ms
  const [debouncedQuery, setDebouncedQuery] = useState(query)

  useEffect(() => {
    const timer = setTimeout(() => setDebouncedQuery(query), 200)
    return () => clearTimeout(timer)
  }, [query])

  const queryResult = useQuery<SearchResponse>({
    queryKey: ['search', debouncedQuery, limit, project, branch],
    queryFn: async () => {
      const params = new URLSearchParams()
      params.set('q', debouncedQuery)
      params.set('limit', String(limit))
      if (project) params.set('project', project)
      if (branch) params.set('branch', branch)

      const res = await fetch(`/api/search?${params}`)
      if (!res.ok) {
        throw new Error(`Search failed: ${res.statusText}`)
      }
      // A distinct query actually executed (react-query dedupes identical
      // keys within staleTime, so this is ~one event per real search).
      trackFeatureAction('search_run')
      return res.json()
    },
    enabled: enabled && debouncedQuery.trim().length > 0,
    staleTime: 30_000,
    gcTime: 5 * 60_000,
  })

  return {
    ...queryResult,
    debouncedQuery,
    isDebouncing: query !== debouncedQuery,
  }
}

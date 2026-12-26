import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { render, screen } from '@testing-library/react'
import { MemoryRouter, Outlet, Route, Routes } from 'react-router-dom'
import { expect, it, vi } from 'vitest'
import type { SessionInfo } from '../hooks/use-projects'
import { useAppStore } from '../store/app-store'
import { HistoryView } from './HistoryView'

const session = (id: string, totalCostUsd: number | null) =>
  ({ id, preview: id, project: 'p', modifiedAt: 1_700_000_000, totalCostUsd }) as SessionInfo

vi.mock('../hooks/use-sessions-infinite', () => ({
  useSessionsInfinite: () => ({
    data: { sessions: [session('stored', 12), session('not-stored', null)], total: 2 },
  }),
}))

vi.mock('../hooks/use-live-session-ids', () => ({
  useLiveSessionPresence: () => ({
    ids: new Set(['stored', 'not-stored']),
    costById: new Map([
      ['stored', 4],
      ['not-stored', 3],
    ]),
  }),
}))

it('shows the live cost only for a session without a stored cost', () => {
  useAppStore.setState({ showPrices: true })
  render(
    <QueryClientProvider client={new QueryClient()}>
      <MemoryRouter>
        <Routes>
          <Route element={<Outlet context={{}} />}>
            <Route path="/" element={<HistoryView />} />
          </Route>
        </Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  )
  expect(screen.getByText('12.00')).toBeInTheDocument()
  expect(screen.getByText('3.00')).toBeInTheDocument()
})

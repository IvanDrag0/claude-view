import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { cleanup, render, screen } from '@testing-library/react'
import { expect, it, vi } from 'vitest'
import type { SessionInfo } from '../hooks/use-projects'
import { useAppStore } from '../store/app-store'
import { WarningBanner } from './contributions/WarningBanner'
import { ReportCard } from './reports/ReportCard'
import { SessionCard } from './SessionCard'
import { TokenCostSummary } from './TokenCostSummary'

vi.mock('../hooks/use-ai-generation', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../hooks/use-ai-generation')>()),
  useAIGenerationStats: () => ({
    data: {
      totalInputTokens: 50_000,
      totalOutputTokens: 30_000,
      cacheReadTokens: 0,
      cacheCreationTokens: 0,
      cost: {
        totalCostUsd: 22.22,
        inputCostUsd: 10,
        outputCostUsd: 12.22,
        cacheReadCostUsd: 0,
        cacheCreationCostUsd: 0,
        cacheSavingsUsd: 0,
      },
    },
    isLoading: false,
  }),
}))

vi.mock('../hooks/use-report-preview', () => ({
  useReportPreview: () => ({
    data: { sessionCount: 4, projectCount: 2, totalDurationSecs: 3600, totalCostCents: 3333 },
    isLoading: false,
  }),
}))

const session = {
  id: 'session-1',
  preview: 'Fix the login page',
  modifiedAt: 1_700_000_000,
  totalCostUsd: 11.11,
} as SessionInfo

function renderedText(showPrices: boolean): string {
  useAppStore.setState({ showPrices })
  const { container } = render(
    <QueryClientProvider client={new QueryClient()}>
      <SessionCard session={session} />
      <TokenCostSummary />
      <WarningBanner warnings={[{ code: 'UnpricedModels', message: 'Cost excludes model x' }]} />
      <ReportCard
        label="Today"
        dateStart="2026-01-01"
        dateEnd="2026-01-01"
        type="daily"
        startTs={0}
        endTs={1}
      />
    </QueryClientProvider>,
  )
  return container.textContent ?? ''
}

it('history and dashboard hide prices', () => {
  // The session row draws its dollar sign as an icon, so look for the amounts too.
  const amounts = ['11.11', '$22.22', '$33.33', 'Cost excludes']

  const withPrices = renderedText(true)
  for (const amount of amounts) expect(withPrices).toContain(amount)
  cleanup()

  const withoutPrices = renderedText(false)
  expect(withoutPrices).not.toContain('$')
  for (const amount of amounts) expect(withoutPrices).not.toContain(amount)
  expect(screen.getByText('Fix the login page')).toBeInTheDocument()
  expect(screen.getByText('Total Tokens Processed')).toBeInTheDocument()
  expect(screen.getByText(/4 sessions/)).toBeInTheDocument()
})

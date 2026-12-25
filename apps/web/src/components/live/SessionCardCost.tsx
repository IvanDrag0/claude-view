import { useTeamSidechains } from '../../hooks/use-teams'
import { formatCostUsd } from '../../lib/format-utils'
import { CostTooltip } from './CostTooltip'
import { hasUnavailableCost, unavailableCostReason } from './cost-display'
import { type LiveSession, sessionTotalCost } from './use-live-sessions'

/** The session's total cost with its breakdown on hover. */
export function SessionCardCost({ session }: { session: LiveSession }) {
  // Fetch sidechain costs for team sessions (team sessions are rare — 1-2 max in any view)
  const { data: sidechainsData } = useTeamSidechains(
    session.teamName ?? null,
    session.teamName ? session.id : null,
  )
  const sidechainCostTotal = sidechainsData?.reduce((sum, sc) => sum + (sc.costUsd ?? 0), 0) ?? 0
  const totalCost = sessionTotalCost(session) + sidechainCostTotal
  const isCostUnavailable = hasUnavailableCost(totalCost, session.cost, session.tokens.totalTokens)

  return (
    <CostTooltip
      cost={session.cost}
      cacheStatus={session.cacheStatus}
      tokens={session.tokens}
      subAgents={session.subAgents}
      sidechains={sidechainsData}
      compactCount={session.compactCount}
    >
      <span
        className="text-sm font-mono text-gray-500 dark:text-gray-400 tabular-nums shrink-0"
        title={isCostUnavailable ? unavailableCostReason(session.cost) : undefined}
      >
        {isCostUnavailable ? 'Unavailable' : formatCostUsd(totalCost)}
      </span>
    </CostTooltip>
  )
}

import { DollarSign } from 'lucide-react'
import { COST_CATEGORY_COLORS } from '../../theme'
import type { SessionPanelData } from './session-panel-data'

interface SessionCostCardProps {
  data: SessionPanelData
  totalCostLabel: string
  subAgentCostUsd: number
  onClick: () => void
}

/** Overview card with the session's cost by category. */
export function SessionCostCard({
  data,
  totalCostLabel,
  subAgentCostUsd,
  onClick,
}: SessionCostCardProps) {
  const cacheCreation5mTokens = data.tokens?.cacheCreation5mTokens ?? 0
  const cacheCreation1hrTokens = data.tokens?.cacheCreation1hrTokens ?? 0
  const hasCacheCreationSplit = cacheCreation5mTokens > 0 || cacheCreation1hrTokens > 0

  return (
    <button
      type="button"
      onClick={onClick}
      className="text-left rounded-lg border border-gray-200 dark:border-gray-800 bg-gray-50 dark:bg-gray-900 p-3 hover:bg-gray-100 dark:hover:bg-gray-800/70 transition-colors cursor-pointer"
    >
      <div className="flex items-center gap-1.5 mb-2">
        <DollarSign className="w-3.5 h-3.5 text-gray-400 dark:text-gray-500" />
        <span className="text-xs font-medium text-gray-500 dark:text-gray-500 uppercase tracking-wide">
          Cost
        </span>
      </div>
      <div className="text-xl font-mono font-semibold text-gray-900 dark:text-gray-100 tabular-nums">
        {totalCostLabel}
      </div>
      <div className="flex flex-wrap gap-x-3 gap-y-0.5 mt-1.5 text-xs font-mono text-gray-500 dark:text-gray-500 tabular-nums">
        <span>In: ${(data.cost?.inputCostUsd ?? 0).toFixed(2)}</span>
        <span>Out: ${(data.cost?.outputCostUsd ?? 0).toFixed(2)}</span>
        <span>CacheR: ${(data.cost?.cacheReadCostUsd ?? 0).toFixed(2)}</span>
        <span>CacheW: ${(data.cost?.cacheCreationCostUsd ?? 0).toFixed(2)}</span>
      </div>
      {(data.subAgents?.length ?? 0) > 0 && (
        <div className="mt-0.5 text-xs font-mono text-gray-400 dark:text-gray-500 tabular-nums">
          + {data.subAgents?.length ?? 0} sub-agent
          {(data.subAgents?.length ?? 0) !== 1 ? 's' : ''}: ${subAgentCostUsd.toFixed(2)}
        </div>
      )}
      {hasCacheCreationSplit && (
        <div className="mt-0.5 text-xs font-mono text-gray-400 dark:text-gray-500 tabular-nums">
          CacheW tokens: 5m {cacheCreation5mTokens.toLocaleString()} · 1h{' '}
          {cacheCreation1hrTokens.toLocaleString()}
        </div>
      )}
      {(data.cost?.cacheSavingsUsd ?? 0) > 0 && (
        <div className={`text-xs font-mono ${COST_CATEGORY_COLORS.savings.text} mt-0.5`}>
          Saved: ${(data.cost?.cacheSavingsUsd ?? 0).toFixed(2)}
        </div>
      )}
    </button>
  )
}

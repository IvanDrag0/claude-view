import { DollarSign } from 'lucide-react'
import { useShowPrices } from '../../hooks/use-show-prices'
import { useAppStore } from '../../store/app-store'
import { AppleToggle } from '../plugins/AppleToggle'
import { SettingsSection } from './SettingsSection'

export function PricesSection() {
  const showPrices = useShowPrices()
  const setShowPrices = useAppStore((s) => s.setShowPrices)

  return (
    <SettingsSection icon={<DollarSign className="w-4 h-4" />} title="Prices">
      {/* biome-ignore lint/a11y/noLabelWithoutControl: AppleToggle renders the button this labels */}
      <label className="flex items-center justify-between text-sm text-gray-700 dark:text-gray-300">
        Show prices
        <AppleToggle checked={showPrices} onChange={() => setShowPrices(!showPrices)} />
      </label>
      <p className="text-xs text-gray-500 dark:text-gray-400 mt-1">
        Estimated cost at Anthropic's list prices. If you use a subscription, you don't pay these
        amounts.
      </p>
    </SettingsSection>
  )
}

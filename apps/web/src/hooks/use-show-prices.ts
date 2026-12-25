import { useAppStore } from '../store/app-store'

/** Whether the user turned prices on. Every price display reads this. */
export function useShowPrices(): boolean {
  return useAppStore((s) => s.showPrices)
}

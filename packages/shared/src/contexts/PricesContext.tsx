import { createContext, useContext } from 'react'

/**
 * Whether conversation blocks show prices.
 *
 * apps/web provides the user's setting. Without a provider (the share viewer), no price shows.
 */
const PricesContext = createContext(false)

export const PricesProvider = PricesContext.Provider

export function useBlockPrices(): boolean {
  return useContext(PricesContext)
}

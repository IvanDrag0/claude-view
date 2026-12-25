import { ConversationThread as SharedConversationThread } from '@claude-view/shared/components/conversation/ConversationThread'
import { PricesProvider } from '@claude-view/shared/contexts/PricesContext'
import type { ComponentProps } from 'react'
import { useShowPrices } from '../../hooks/use-show-prices'

/** The shared conversation thread, following the user's price setting. */
export function ConversationThread(props: ComponentProps<typeof SharedConversationThread>) {
  return (
    <PricesProvider value={useShowPrices()}>
      <SharedConversationThread {...props} />
    </PricesProvider>
  )
}

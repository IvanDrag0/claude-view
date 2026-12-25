import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { render, screen } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, expect, it, vi } from 'vitest'
import { ChatSession } from './ChatSession'

/** The sidecar's end of the chat socket, for a session that runs in bypass mode. */
class SidecarSocket {
  static readonly OPEN = 1
  readyState = 1
  onopen?: () => void
  onmessage?: (event: { data: string }) => void
  constructor() {
    setTimeout(() => {
      this.onopen?.()
      this.reply({ type: 'control_ready' })
      this.reply({ type: 'mode_changed', mode: 'bypassPermissions' })
    })
  }
  reply(message: unknown) {
    this.onmessage?.({ data: JSON.stringify(message) })
  }
  send() {}
  close() {}
}

afterEach(() => {
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  localStorage.clear()
})

it('mode shown is the mode in force', async () => {
  localStorage.setItem('claude-view:last-mode', 'default')
  vi.stubGlobal('WebSocket', SidecarSocket)
  vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) =>
    input === '/api/sidecar/sessions'
      ? Response.json({
          active: [{ controlId: 'c1', sessionId: 'sess-1', state: 'waiting_input' }],
        })
      : new Response('{}', { status: 404 }),
  )

  render(
    <QueryClientProvider client={new QueryClient()}>
      <MemoryRouter>
        <ChatSession sessionId="sess-1" ownership={null} />
      </MemoryRouter>
    </QueryClientProvider>,
  )

  await screen.findByText('Live')
  expect(await screen.findByRole('button', { name: /^Mode: / })).toHaveAccessibleName(
    'Mode: Trust All. Click to change.',
  )
})

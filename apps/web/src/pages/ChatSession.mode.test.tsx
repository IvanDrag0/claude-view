import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, fireEvent, render, screen } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, expect, it, vi } from 'vitest'
import { ChatSession } from './ChatSession'

const CONTROL_READY = { type: 'control_ready' }
const SESSION_INIT = {
  type: 'session_init',
  model: 'opus',
  permissionMode: 'default',
  mcpServers: [],
  capabilities: [],
}

/** Renders a chat the sidecar already runs, and returns the messages the page sends it and a way to end it. */
async function openChat(ready: object, mode: string) {
  const sent: { type: string }[] = []
  let loseConnection = () => {}
  class SidecarSocket {
    static readonly OPEN = 1
    readyState = 1
    onopen?: () => void
    onmessage?: (event: { data: string }) => void
    onclose?: (event: { code: number }) => void
    constructor() {
      // 4500: the sidecar shut down
      loseConnection = () => act(() => this.onclose?.({ code: 4500 }))
      setTimeout(() => {
        this.onopen?.()
        for (const message of [ready, { type: 'mode_changed', mode }]) {
          this.onmessage?.({ data: JSON.stringify(message) })
        }
      })
    }
    send(data: string) {
      sent.push(JSON.parse(data))
    }
    close() {}
  }
  vi.stubGlobal('WebSocket', SidecarSocket)
  vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
    if (input === '/api/sidecar/sessions')
      return Response.json({
        active: [{ controlId: 'c1', sessionId: 'sess-1', state: 'waiting_input' }],
      })
    if (input === '/api/sidecar/sessions/models')
      return Response.json({ models: [{ value: 'opus' }], updatedAt: 1 })
    return new Response('{}', { status: 404 })
  })
  render(
    <QueryClientProvider client={new QueryClient()}>
      <MemoryRouter>
        <ChatSession sessionId="sess-1" ownership={null} />
      </MemoryRouter>
    </QueryClientProvider>,
  )
  await screen.findByText('Live')
  return { sent, loseConnection: () => loseConnection() }
}

afterEach(() => {
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  localStorage.clear()
})

it('mode shown is the mode in force', async () => {
  localStorage.setItem('claude-view:last-mode', 'default')
  await openChat(CONTROL_READY, 'bypassPermissions')
  expect(screen.getByRole('button', { name: /^Mode: / })).toHaveAccessibleName(
    'Mode: Trust All. Click to change.',
  )
})

it('shows the mode the next message uses once the connection is lost', async () => {
  localStorage.setItem('claude-view:last-mode', 'bypassPermissions')
  const { loseConnection } = await openChat(CONTROL_READY, 'default')
  const mode = () => screen.getByRole('button', { name: /^Mode: / })
  expect(mode()).toHaveAccessibleName('Mode: Default. Click to change.')

  loseConnection()

  expect(mode()).toHaveAccessibleName('Mode: Trust All. Click to change.')
})

// The command palette replaces the slash list once the session has reported its capabilities.
it.each([
  {
    from: 'slash command',
    ready: CONTROL_READY,
    choose: () => fireEvent.click(screen.getByText('/bypassPermissions')),
  },
  {
    from: 'palette',
    ready: SESSION_INIT,
    choose: () => {
      fireEvent.click(screen.getByText('Permissions'))
      fireEvent.click(screen.getByText('bypassPermissions'))
    },
  },
])('bypass always asks first ($from)', async ({ ready, choose }) => {
  const { sent } = await openChat(ready, 'default')
  const modeChanges = () => sent.filter((message) => message.type === 'set_mode')
  const chooseBypass = () => {
    fireEvent.change(screen.getByTestId('chat-input'), { target: { value: '/' } })
    choose()
  }

  chooseBypass()
  expect(modeChanges()).toEqual([])
  fireEvent.click(await screen.findByRole('button', { name: 'Cancel' }))
  expect(modeChanges()).toEqual([])

  chooseBypass()
  fireEvent.click(await screen.findByRole('button', { name: 'Enable Trust All' }))
  expect(modeChanges()).toEqual([{ type: 'set_mode', mode: 'bypassPermissions' }])
})

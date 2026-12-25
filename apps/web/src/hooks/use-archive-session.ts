import { useMutation, useQueryClient } from '@tanstack/react-query'
import { toast } from 'sonner'
import { TOAST_DURATION } from '../lib/notify'

/** The server refused the move; the message is its reason, written for the user. */
class ConflictError extends Error {}

async function checkResponse(res: Response): Promise<void> {
  if (res.ok) return
  if (res.status === 409) {
    const body: { details?: string } = await res.json()
    if (body.details) throw new ConflictError(body.details)
  }
  throw new Error(`Request failed: ${res.status}`)
}

function toastError(error: Error, fallback: string) {
  toast.error(error instanceof ConflictError ? error.message : fallback, {
    duration: TOAST_DURATION.extended,
  })
}

async function archiveSession(id: string): Promise<void> {
  await checkResponse(await fetch(`/api/sessions/${id}/archive`, { method: 'POST' }))
}

async function unarchiveSession(id: string): Promise<void> {
  await checkResponse(await fetch(`/api/sessions/${id}/unarchive`, { method: 'POST' }))
}

/** Archive several sessions and return how many were archived; running ones are skipped. */
async function archiveSessionsBulk(ids: string[]): Promise<number> {
  const res = await fetch('/api/sessions/archive', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ ids }),
  })
  await checkResponse(res)
  const body: { archived_count: number } = await res.json()
  return body.archived_count
}

function invalidateSessionCaches(qc: ReturnType<typeof useQueryClient>) {
  qc.invalidateQueries({ queryKey: ['sessions'] })
  qc.invalidateQueries({ queryKey: ['sessions-infinite'] })
  qc.invalidateQueries({ queryKey: ['recent-sessions'] })
  qc.invalidateQueries({ queryKey: ['chat-sidebar-sessions'] })
}

export function useArchiveSession() {
  const qc = useQueryClient()

  const archive = useMutation({
    mutationFn: archiveSession,
    onSuccess: (_data, sessionId) => {
      invalidateSessionCaches(qc)
      toast('Session archived', {
        action: {
          label: 'Undo',
          onClick: () => unarchiveMutation.mutate(sessionId),
        },
        duration: TOAST_DURATION.standard,
      })
    },
    onError: (error) => toastError(error, 'Failed to archive session'),
  })

  const unarchiveMutation = useMutation({
    mutationFn: unarchiveSession,
    onSuccess: () => {
      invalidateSessionCaches(qc)
      toast.success('Session restored')
    },
    onError: (error) => toastError(error, 'Failed to restore session'),
  })

  const bulkArchive = useMutation({
    mutationFn: archiveSessionsBulk,
    onSuccess: (count, ids) => {
      invalidateSessionCaches(qc)
      const message =
        count === ids.length
          ? `${count} sessions archived`
          : `${count} of ${ids.length} sessions archived. Close running sessions before archiving.`
      toast(message, {
        action: {
          label: 'Undo',
          onClick: () => {
            Promise.all(ids.map(unarchiveSession))
              .then(() => {
                invalidateSessionCaches(qc)
                toast.success(`${count} sessions restored`)
              })
              .catch((error: unknown) => {
                console.error('Failed to archive session:', error)
                invalidateSessionCaches(qc)
                toast.error('Failed to restore some sessions', {
                  duration: TOAST_DURATION.extended,
                })
              })
          },
        },
        duration: TOAST_DURATION.standard,
      })
    },
    onError: () => toast.error('Failed to archive sessions', { duration: TOAST_DURATION.extended }),
  })

  return { archive, unarchive: unarchiveMutation, bulkArchive }
}

import { type ChildProcess, spawn, spawnSync } from 'node:child_process'
import { closeSync, openSync } from 'node:fs'
import {
  type ProcessResult,
  processAbort,
  LocalProcesses as Supervisor,
} from './harness/src/process-supervisor.mts'

export { allocatePort } from './harness/src/process-supervisor.mts'

export function localSignals() {
  const abort = processAbort()
  return { signal: abort.signal, dispose: abort.close }
}

const windows = process.platform === 'win32'

// Both starts take a shell command. Quote every argument and, outside Windows, replace the
// shell with the child so argv, exit status and the process group stay intact.
const shellQuote = (value: string) =>
  windows ? `"${value}"` : `'${value.replaceAll("'", "'\\''")}'`
const status = (result: ProcessResult) =>
  result.error?.message ?? result.signal ?? String(result.code)

export class LocalProcesses {
  private readonly supervisor: Supervisor
  private readonly signal: AbortSignal
  private readonly sharedEnv?: NodeJS.ProcessEnv
  private readonly windowsTrees = new Map<ChildProcess, Promise<string>>()

  constructor(signal: AbortSignal, sharedEnv?: NodeJS.ProcessEnv) {
    this.supervisor = new Supervisor(signal)
    this.signal = signal
    this.sharedEnv = sharedEnv
    if (windows) signal.addEventListener('abort', () => void this.stop(), { once: true })
  }

  start(command: string, args: string[], cwd: string, env: NodeJS.ProcessEnv, logPath: string) {
    const argv = [command, ...args].map(shellQuote).join(' ')
    const options = { cwd, env: { ...env, ...this.sharedEnv } }
    if (windows) return this.startWindows(argv, options, logPath)
    const child = this.supervisor.runLogged(`exec ${argv}`, { ...options, logPath })
    return { exited: child.exited.then(status), closed: child.result.then(status), logPath }
  }

  // The supervisor detaches its shell. On Windows the child then opens a console window of its
  // own, its output never reaches the log, and stopping the shell orphans it.
  private startWindows(
    argv: string,
    options: { cwd: string; env: NodeJS.ProcessEnv },
    logPath: string,
  ) {
    this.signal.throwIfAborted()
    const log = openSync(logPath, 'w') // Git Bash programs cannot write to an append-only handle
    const child = spawn(argv, {
      ...options,
      shell: true,
      windowsHide: true,
      stdio: ['ignore', log, log],
    })
    closeSync(log)
    const exited = new Promise<string>((resolve) => {
      child.once('error', (error) => resolve(error.message))
      child.once('exit', (code) => resolve(String(code)))
    })
    this.windowsTrees.set(child, exited)
    return { exited, closed: exited, logPath }
  }

  async stop() {
    for (const { pid, exitCode } of this.windowsTrees.keys()) {
      if (pid && exitCode === null) spawnSync('taskkill', ['/T', '/F', '/PID', String(pid)])
    }
    await Promise.all(this.windowsTrees.values())
    await this.supervisor.stop()
  }
}

export async function runLogged(
  processes: LocalProcesses,
  ...args: Parameters<LocalProcesses['start']>
) {
  const command = processes.start(...args)
  const result = await command.closed
  if (result !== '0') throw new Error(`${args[0]} exited with ${result}. See ${command.logPath}`)
}

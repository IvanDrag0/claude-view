// Runs a repository script with bash and passes on its exit code. On Windows it uses the bash that belongs to Git,
// because a plain `bash` there can be the WSL one.
// Usage:   node tools/bash.mts <script> [args...]
// Example: node tools/bash.mts scripts/cq check -p claude-view-core
import { spawn, spawnSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { constants } from 'node:os'
import { join } from 'node:path'

function findBash() {
  if (process.platform !== 'win32') return 'bash'
  const { stdout } = spawnSync('git', ['--exec-path'], { encoding: 'utf8' })
  const gitRoot = stdout?.trim().replace(/[\\/](?:mingw|clangarm)\w+[\\/].*$/, '')
  const bash = gitRoot && join(gitRoot, 'bin', 'bash.exe')
  if (bash && existsSync(bash)) return bash
  console.error('Git Bash not found. Install Git for Windows.')
  process.exit(1)
}

const child = spawn(findBash(), process.argv.slice(2), { stdio: 'inherit' })
// Ctrl+C already reaches the script through the terminal: wait for it to clean up.
process.on('SIGINT', () => {})
for (const signal of ['SIGTERM', 'SIGHUP'] as const) process.on(signal, () => child.kill(signal))
child.on('error', (error) => {
  console.error(error.message)
  process.exitCode = 1
})
child.on('exit', (code, signal) => {
  process.exitCode = code ?? 128 + (signal ? constants.signals[signal] : 0)
})

import { fileURLToPath } from 'node:url'
import { lintRepositoryAsync } from './harness/src/checks.mts'
import { git } from './harness/src/git.mts'
import { printLint } from './harness/src/verified-check.mts'

const root = fileURLToPath(new URL('../', import.meta.url))
const start = performance.now()
const result = await lintRepositoryAsync(root)
if (process.platform === 'win32') {
  // Windows files have no execute bit, so read the mode Git records for the hook.
  result.violations = result.violations.flatMap((violation) => {
    if (violation.message !== 'Git hook is not executable.') return [violation]
    if (git(root, ['ls-files', '-s', '--', violation.file]).startsWith('100755 ')) return []
    return [{ ...violation, fix: `Run git update-index --chmod=+x ${violation.file}.` }]
  })
}
process.exitCode = printLint(result, (performance.now() - start) / 1000)

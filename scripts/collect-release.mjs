import { copyFileSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs'
import { createHash } from 'node:crypto'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const projectRoot = fileURLToPath(new URL('../', import.meta.url))

export function collectRelease({ builtAfter = 0 } = {}) {
  const { version } = JSON.parse(readFileSync(path.join(projectRoot, 'package.json'), 'utf8'))
  const source = path.join(projectRoot, 'src-tauri', 'target', 'release', 'bundle', 'nsis')
  const installers = readdirSync(source).filter((name) =>
    name.startsWith(`MultiTerminals_${version}_`) && name.endsWith('-setup.exe') &&
    statSync(path.join(source, name)).isFile() &&
    statSync(path.join(source, name)).mtimeMs >= builtAfter)
  if (installers.length === 0) throw new Error(`No installer for ${version} in ${source}; run npm run build first.`)
  const output = path.join(projectRoot, 'release')
  mkdirSync(output, { recursive: true })
  const hashes = []
  for (const name of installers) {
    const destination = path.join(output, name)
    copyFileSync(path.join(source, name), destination)
    const hash = createHash('sha256').update(readFileSync(destination)).digest('hex')
    hashes.push(`${hash}  ${name}`)
    console.log(`Installer: ${destination} (${statSync(destination).size} bytes)`)
  }
  writeFileSync(path.join(output, `SHA256-${version}.txt`), `${hashes.join('\n')}\n`)
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  collectRelease()
}

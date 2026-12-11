// Copy only the transitive VC++ import closure; never loads a DLL.
import {readFile, copyFile, writeFile} from 'node:fs/promises'
import {execFileSync} from 'node:child_process'
import path from 'node:path'
import {inspectPe, nativeFiles} from './rust-release-readiness.mjs'
import {crtNames, sha256} from './rust-runtime-contract.mjs'
const [bundle, source] = process.argv.slice(2)
const build = JSON.parse(await readFile(path.join(bundle, 'build.json'), 'utf8'))
const minVersion = build?.vcRuntime?.minimumVersion || ''
function parseVer(v) { return String(v).split('.').map(n => Number.parseInt(n, 10) || 0) }
function versionLt(a, b) {
  const pa = parseVer(a), pb = parseVer(b)
  for (let i = 0; i < 4; i++) {
    if ((pa[i] || 0) !== (pb[i] || 0)) return (pa[i] || 0) < (pb[i] || 0)
  }
  return false
}
function dllFileVersion(filePath) {
  const out = execFileSync('pwsh', ['-NoProfile', '-Command', `(Get-Item -LiteralPath '${filePath.replace(/'/g, "''")}').VersionInfo.FileVersionRaw.ToString()`], {encoding: 'utf8', windowsHide: true}).trim()
  return out
}
const queue = nativeFiles.map(name => name === 'fuze-ui-lab.exe' && build.desktopExecutable === 'FUZE.exe' ? 'FUZE.exe' : name), seen = new Set(), hashes = {}
while (queue.length) {
  const name = queue.shift()
  if (seen.has(name)) continue
  seen.add(name)
  const runtime = crtNames.includes(name)
  const file = path.join(runtime ? source : bundle, name)
  const bytes = await readFile(file)
  const pe = inspectPe(bytes)
  if (pe.architecture !== 'x64') throw Error(`Expected x64: ${name}`)
  if (runtime) {
    if (minVersion) {
      const actual = dllFileVersion(file)
      if (!actual || versionLt(actual, minVersion)) {
        throw Error(`CRT ${name} version ${actual || 'unknown'} < required minimumVersion ${minVersion}`)
      }
    }
    await copyFile(file, path.join(bundle, name))
    hashes[name] = sha256(bytes)
  }
  for (const dependency of [...pe.imports, ...pe.delayImports]) {
    if (/^(msvcp|vcruntime|concrt)\d/.test(dependency)) {
      if (!crtNames.includes(dependency)) throw Error(`Unknown CRT import: ${dependency}`)
      queue.push(dependency)
    }
  }
}
if (!Object.keys(hashes).length) throw Error('No CRT imports found')
await writeFile(path.join(bundle, 'vc-runtime-files.json'), JSON.stringify(hashes,null,2))
console.log(JSON.stringify({appLocalRuntime:hashes}))

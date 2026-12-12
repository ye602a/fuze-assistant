import test from 'node:test'
import assert from 'node:assert/strict'
import {mkdtemp,readFile,rm} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import path from 'node:path'
import {execFileSync} from 'node:child_process'
import {createHash} from 'node:crypto'
import {inflateRawSync} from 'node:zlib'
import {fileURLToPath} from 'node:url'
import AdmZip from 'adm-zip'

test('update packager emits one description and an unchanged legacy manifest', async () => {
 const root=fileURLToPath(new URL('../../',import.meta.url))
 const directory=await mkdtemp(path.join(tmpdir(),'fuze-update-description-'))
 try {
  const revision=execFileSync('git',['rev-parse','--short=12','HEAD'],{cwd:root,encoding:'utf8',windowsHide:true}).trim()
  const zip=new AdmZip()
  zip.addFile('FUZE.exe',Buffer.from('inert desktop fixture'))
  zip.addFile('build.json',Buffer.from(JSON.stringify({revision,version:'0.7.99'})))
  zip.writeZip(path.join(directory,`fuze-rust-preview-${revision}.zip`))
  execFileSync(process.execPath,['scripts/package-rust-update.mjs'],{cwd:root,env:{...process.env,FUZE_RUST_PREVIEW_DIR:directory},windowsHide:true})
  const legacy=JSON.parse(await readFile(path.join(directory,'rust-update.json'),'utf8'))
  const described=JSON.parse(await readFile(path.join(directory,'rust-update-v2.json'),'utf8'))
  assert.deepEqual(Object.keys(legacy).sort(),['schema','channel','revision','sequence','archive','size','sha512','blockmap_sha256'].sort())
  assert.deepEqual(described.manifest,legacy)
  assert.equal(described.version,'0.7.99')
  assert.equal(described.notes,await readFile(path.join(root,'docs/RELEASE_NOTES.md'),'utf8'))
  const archive=await readFile(path.join(directory,legacy.archive))
  const companion=JSON.parse(await readFile(path.join(directory,`Fuze-Rust-${revision}.files.json`),'utf8'))
  let offset=12+archive.readUInt32LE(8)
  const index=JSON.parse(archive.subarray(12,offset))
  assert.deepEqual(index,{schema:1,revision,files:companion.files.map(({path,size,compressed})=>({path,size,compressed}))})
  assert.equal(companion.schema,1)
  assert.equal(companion.revision,revision)
  assert.equal(companion.archive_size,archive.length)
  assert.deepEqual(companion.files.map(f=>f.path),['build.json','fuze-ui-lab.exe'])
  for(const file of companion.files){
   assert.equal(file.offset,offset)
   const bytes=inflateRawSync(archive.subarray(offset,offset+file.compressed))
   assert.deepEqual(bytes,zip.readFile(file.path==='fuze-ui-lab.exe'?'FUZE.exe':file.path))
   assert.equal(file.size,bytes.length)
   assert.equal(file.sha256,createHash('sha256').update(bytes).digest('hex'))
   offset+=file.compressed
  }
  assert.equal(offset,archive.length)
 } finally {
  if(path.dirname(directory)!==path.resolve(tmpdir())||!path.basename(directory).startsWith('fuze-update-description-'))throw Error('Unexpected fixture directory')
  await rm(directory,{recursive:true,force:true})
 }
})

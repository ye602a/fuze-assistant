import {downloadReleaseAsset} from './download-release-asset.mjs';
import {releaseBody} from './release-body.mjs';
import {verifyBinaries} from './verify-binaries.mjs';
import {readFile,writeFile} from 'node:fs/promises';
import {createHash} from 'node:crypto';
import {inflateRawSync} from 'node:zlib';
import {updateEntries,updatePath} from '../rust-bundle-policy.mjs';
import {createRequire} from 'node:module';
import path from 'node:path';
const onlineOnly=process.env.FUZE_ONLINE_ONLY==='true';
const buildSetup=!onlineOnly&&process.env.FUZE_BUILD_SETUP!=='false';
const version=process.env.FUZE_RELEASE_VERSION;
if(!/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(version||''))throw Error('Release version required');
const source=process.env.SOURCE_SHA,revision=source?.slice(0,12),root=process.cwd();
if(!/^[a-f0-9]{40}$/.test(source||''))throw Error('Source SHA required');
const require=createRequire(path.join(root,'package.json')),AdmZip=require('adm-zip');
const directory=path.join(root,'rust/artifacts/preview'),api='https://api.github.com/repos/ye602a/fuze-assistant';
const hash=(b,a='sha256')=>createHash(a).update(b).digest('hex');
async function request(url,method='GET',body,raw=false){
 const response=await fetch(url,{method,headers:{Authorization:`Bearer ${process.env.GH_TOKEN}`,Accept:'application/vnd.github+json','User-Agent':'FUZE-preview-publisher',...(body?{'Content-Type':raw?'application/octet-stream':'application/json'}:{})},body:body?(raw?body:JSON.stringify(body)):undefined,signal:AbortSignal.timeout(180000)});
 if(!response.ok)throw Error(`GitHub ${response.status}: ${await response.text()}`);
 return response.json();
}
const master=await request(`${api}/git/ref/heads/master`);if(master.object.sha!==source)throw Error('Master moved since build');
const name=`fuze-rust-preview-${revision}.zip`,zipBytes=await readFile(path.join(directory,name)),zip=new AdmZip(zipBytes),build=JSON.parse(zip.readAsText('build.json'));
if(build.revision!==revision||build.version!==version||build.uiFrontend!=='slint')throw Error('Wrong ZIP identity');
const receipt=JSON.parse(await readFile('rust/target/release/fuze-build-evidence.json','utf8'));
if(!receipt.completed||!receipt.sourceClean||receipt.revision!==revision)throw Error('Missing clean build receipt');
verifyBinaries(zip,build,receipt.binaries);
const crt=JSON.parse(zip.readAsText('vc-runtime-files.json'));for(const [file,digest]of Object.entries(crt))if(hash(zip.readFile(file))!==digest)throw Error('CRT mismatch');
const manifestBytes=await readFile(path.join(directory,'rust-update.json')),manifest=JSON.parse(manifestBytes),fuz=await readFile(path.join(directory,manifest.archive)),map=await readFile(path.join(directory,manifest.archive+'.blockmap'));
if(manifest.revision!==revision||manifest.sequence!==build.sequence||manifest.size!==fuz.length||manifest.sha512!==hash(fuz,'sha512')||manifest.blockmap_sha256!==hash(map))throw Error('Update integrity mismatch');
const filesName=`Fuze-Rust-${revision}.files.json`,filesBytes=await readFile(path.join(directory,filesName));
if(filesBytes.length>2*1024*1024||fuz.toString('ascii',0,8)!=='FUZEUP01')throw Error('Invalid update file manifest');
const companion=JSON.parse(filesBytes),entries=updateEntries(zip.getEntries());
let offset=12+fuz.readUInt32LE(8);
const index=JSON.parse(fuz.subarray(12,offset));
if(companion.schema!==1||companion.revision!==revision||companion.archive_size!==fuz.length||
   index.schema!==1||index.revision!==revision||index.files.length!==entries.length||companion.files.length!==entries.length)throw Error('Update index mismatch');
for(const [i,entry] of entries.entries()){
 const file=companion.files[i],legacy=index.files[i],end=offset+file.compressed;
 if(file.path!==updatePath(entry.entryName)||file.size!==entry.header.size||file.offset!==offset||
    !Number.isSafeInteger(file.compressed)||file.compressed<=0||end>fuz.length||
    legacy.path!==file.path||legacy.size!==file.size||legacy.compressed!==file.compressed)throw Error('Update file range mismatch');
 const data=inflateRawSync(fuz.subarray(offset,end),{maxOutputLength:file.size+1});
 if(data.length!==file.size||hash(data)!==file.sha256||!data.equals(entry.getData()))throw Error('Update file integrity mismatch');
 offset=end;
}
if(offset!==fuz.length)throw Error('Incomplete update file manifest');
const describedBytes=await readFile(path.join(directory,'rust-update-v2.json')),described=JSON.parse(describedBytes);
if(describedBytes.length>16384||described.version!==version||described.notes!==await readFile('docs/RELEASE_NOTES.md','utf8')||JSON.stringify(described.manifest)!==JSON.stringify(manifest))throw Error('Update description mismatch');
const validation=JSON.parse(await readFile('rust/artifacts/update-validation.json','utf8'));if(!validation.in_place_replacement||!validation.in_place_hidden_launch||!validation.installed||!validation.health_failure_rollback||!validation.repeat_launch||!validation.uninstall)throw Error('Package lifecycle validation absent');
const preview=await request(`${api}/releases/tags/rust-preview`);if(!preview.prerelease||preview.draft)throw Error('Not a public prerelease');
async function upload(name,bytes){
 const existing=preview.assets.find(a=>a.name===name);
 const asset=existing||await request(`https://uploads.github.com/repos/ye602a/fuze-assistant/releases/${preview.id}/assets?name=${encodeURIComponent(name)}`,'POST',bytes,true);
 if(asset.size!==bytes.length||asset.digest!==`sha256:${hash(bytes)}`)throw Error(`Asset collision or integrity: ${name}`);
 console.log(`Uploaded and verified: ${name}`);
}
const setupName=`FUZE-Setup-${version}-preview-${revision}-windows-x64.exe`,setup=buildSetup?await readFile(path.join(directory,setupName)):null;
const evidence={source,revision,version:version,sequence:manifest.sequence,onlineOnly,zipSha256:hash(zipBytes),setupSha256:setup?hash(setup):null,signed:false,buildRun:Number(process.env.GITHUB_RUN_ID),buildEvidence:receipt,appLocalRuntime:crt,updateValidation:validation};
await writeFile(path.join(directory,`build-evidence-${revision}.json`),JSON.stringify(evidence,null,2));
for(const [file,bytes]of [...(onlineOnly?[]:[[name,zipBytes],[name+'.sha256',Buffer.from(`${hash(zipBytes)}  ${name}\n`)]]),[manifest.archive,fuz],[manifest.archive+'.blockmap',map],[filesName,filesBytes],...(setup?[[setupName,setup],[setupName+'.sha256',Buffer.from(`${hash(setup)}  ${setupName}\n`)]]:[]),[`build-evidence-${revision}.json`,Buffer.from(JSON.stringify(evidence,null,2))]])await upload(file,bytes);
const old=preview.assets.find(a=>a.name==='rust-update.json');if(!old)throw Error('Missing current update manifest');
const previous=JSON.parse(await downloadReleaseAsset(api,old,60000));
if(previous.revision!==revision){
 if(previous.sequence>=manifest.sequence)throw Error('Non-monotonic update');
 const backup=`rust-update-before-${revision}.json`;if(preview.assets.some(a=>a.name===backup))throw Error('Manifest backup collision');
 await request(`${api}/releases/assets/${old.id}`,'PATCH',{name:backup});
 preview.assets=preview.assets.filter(a=>a.id!==old.id);
 try{await upload('rust-update.json',manifestBytes);}catch(error){await request(`${api}/releases/assets/${old.id}`,'PATCH',{name:'rust-update.json'});throw error;}
}else if(previous.sha512!==manifest.sha512)throw Error('Published revision has different payload');
// Old updaters keep their strict manifest; new clients read one complete description.
const oldDescription=preview.assets.find(a=>a.name==='rust-update-v2.json');
if(oldDescription?.digest!==`sha256:${hash(describedBytes)}`){
 if(oldDescription){
  const backup=`rust-update-v2-before-${revision}.json`;
  if(preview.assets.some(a=>a.name===backup))throw Error('Description backup collision');
  await request(`${api}/releases/assets/${oldDescription.id}`,'PATCH',{name:backup});
  preview.assets=preview.assets.filter(a=>a.id!==oldDescription.id);
 }
 try{await upload('rust-update-v2.json',describedBytes);}catch(error){
  if(oldDescription)await request(`${api}/releases/assets/${oldDescription.id}`,'PATCH',{name:'rust-update-v2.json'});
  throw error;
 }
}
const body=releaseBody({version,source,notes:await readFile('docs/RELEASE_NOTES.md','utf8'),buildRun:process.env.GITHUB_RUN_ID,buildSetup,updateChannel:true,onlineOnly});
await request(`${api}/releases/${preview.id}`,'PATCH',{name:'FUZE 在线更新文件',body,prerelease:true,make_latest:'false'});
console.log(JSON.stringify({published:true,source,revision,version:version,previous:previous.revision,onlineOnly,zip:onlineOnly?null:name,setup:setup?setupName:null}));

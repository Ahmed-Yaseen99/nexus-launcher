# Inert test-only managed runtime output. No game or Wine binary is executed.
import hashlib,io,json,os,pathlib,sys,tarfile
source=pathlib.Path(sys.argv[1]);family=sys.argv[2] if len(sys.argv)>2 else 'nexus';marker=sys.argv[3] if len(sys.argv)>3 else 'first'
source.mkdir(mode=0o700,parents=True,exist_ok=True)
repository='domsvoboda/nexus-runtime'+('-cachyos' if family=='nexus-cachyos' else '')
prefix='nexus-runtime-'+('cachyos-' if family=='nexus-cachyos' else '')
base=prefix+'11.0-gaaaaaaaa';payload=source/'build-payload';payload.mkdir(mode=0o755)
graph={'proton':'a'*40,'wine':'b'*40,'xgameruntime':'c'*40};lock='d'*64
backend='0.3.0' if marker=='new-sdk' else '0.2.15'
metadata={'schema':1,'sourceGraph':graph,'sourceLockSha256':lock,'requiresLauncherVersion':'0.5.1','requiresBackendVersion':backend}
files={}
critical=['proton','files/bin/wine','files/bin/wineserver','files/bin/wine.nexus-original','files/share/xodus-nexus/compat/PlayFabGameSave.dll','files/share/xodus-nexus/compat/gaming-services-version.exe','files/share/xodus-nexus/compat/package-registration.exe']
critical += ['files/lib/wine/'+arch+'-windows/'+name for arch in ['x86_64','i386'] for name in ['xgameruntime.dll','winhttp.dll','libnghttp2.dll']]
for name in critical:
 p=payload/name;p.parent.mkdir(mode=0o755,parents=True,exist_ok=True);p.write_bytes((('#!/bin/sh\nexit 77\n' if name in ['proton','files/bin/wine','files/bin/wineserver'] else 'inert fixture '+marker)+'\n').encode());p.chmod(0o755 if name in ['proton','files/bin/wine','files/bin/wineserver'] else 0o644);files[name]=hashlib.sha256(p.read_bytes()).hexdigest()
p=payload/'XODUS_NEXUS_PATCH.json';p.write_text(json.dumps(metadata));files[p.name]=hashlib.sha256(p.read_bytes()).hexdigest()
z=payload/'files/share/default_pfx/dosdevices/z:';z.parent.mkdir(mode=0o755,parents=True,exist_ok=True);z.symlink_to('/')
if marker in ['automatic-cache-old','automatic-cache-new']:
 name='files/share/default_pfx/drive_c/windows/Installer/'+('aec3.msi' if marker.endswith('old') else '6f0.msi')
 p=payload/name;p.parent.mkdir(mode=0o755,parents=True,exist_ok=True);p.write_bytes(b'Inert template installer cache')
 files[name]=hashlib.sha256(p.read_bytes()).hexdigest()
manifest={'schema':1,'family':family,'sourceRepository':repository,'sourceCommit':graph['proton'],'arch':'x64','prefixSchema':1,'sourceLockSha256':lock,'files':files,'symlinks':{'files/share/default_pfx/dosdevices/z:':'/'}}
manifest['buildId']=hashlib.sha256(json.dumps(manifest,ensure_ascii=False,separators=(',',':')).encode()).hexdigest();(payload/'nexus-family.json').write_text(json.dumps(dict(manifest,buildId='f'*64) if marker=='bad-build-id' else manifest,indent=2))
binary=base+'-x86_64.tar.xz'
with tarfile.open(source/binary,'w:xz') as archive:archive.add(payload,arcname=base)
with tarfile.open(source/(base+'-source.tar.xz'),'w:xz') as archive:
 data=b'inert corresponding source';info=tarfile.TarInfo('fixture-source.txt');info.size=len(data);archive.addfile(info,io.BytesIO(data))
for suffix in ['-x86_64','-source']:
 archive=base+suffix+'.tar.xz';(source/(base+suffix+'.sha512sum')).write_text(hashlib.sha512((source/archive).read_bytes()).hexdigest()+'  '+archive+'\n')
records=[]
for name in [binary,base+'-x86_64.sha512sum',base+'-source.tar.xz',base+'-source.sha512sum']:
 raw=(source/name).read_bytes();records.append({'name':name,'size':len(raw),'sha256':hashlib.sha256(raw).hexdigest()})
candidate={'schema':1,'kind':'runtime','repository':repository,'ref':'refs/heads/main','arch':'x64','commit':graph['proton'],'localBuild':True,'diagnosticOnly':True,'promotable':False,'localBuildId':'fixture-'+marker,'sourceGraph':graph,'requiresLauncherVersion':'0.5.1','requiresBackendVersion':backend,'files':records,'validation':{'nativeGateCount':12,'treeSha256':'e'*64,'resultsSha256':'f'*64,'realGameTest':False,'stableApproved':False}}
(source/'candidate.json').write_text(json.dumps(candidate,indent=2))
print(json.dumps({'buildId':manifest['buildId'],'archive':binary}))

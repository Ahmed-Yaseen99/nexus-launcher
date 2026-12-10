//! Explicit, family-scoped reclamation. Prefixes are never removed. Files that
//! cannot be proved to be generated runtime links remain exactly as they are.
use super::*;
use super::super::{lock_runtime_root, Work};
use crate::core::{private_game_data, owned_game_data};
use serde_json::json;
use std::{collections::{BTreeMap, VecDeque},os::{fd::AsRawFd,unix::fs::PermissionsExt}};

const MAX_SCAN:usize=4_000_000;
const MAX_MOVES:usize=150_000;
const INCOMPLETE:&str="The prefix scan could not verify every directory. No old runtime was removed.";
const IN_USE:&str="Some prefixes still use older runtime files.";
const UNVERIFIED:&str="Some runtime releases could not be verified and were kept.";
const ACTIVE:&str="A runtime or launcher session is still active.";
const STOPPED:&str="Cleanup stopped before all old releases could be removed.";

#[derive(Default)]
pub(in crate::core_runtime_import) struct Report {removed:usize,rebased:usize,remaining:usize,blockers:BTreeSet<&'static str>}
impl Report {
    pub(in crate::core_runtime_import) fn view(&self,family:&str,error:Option<&str>)->Value {
        json!({"family":family,"success":error.is_none(),"removed":self.removed,"rebased":self.rebased,
            "remaining":self.remaining,"blockers":self.blockers,"error":error,"committed":false})
    }
    pub(in crate::core_runtime_import) fn update_status(&self,failed:bool)->Option<&'static str> {
        if !failed && self.remaining==0 && self.blockers.is_empty() {return None;}
        Some(if self.blockers.contains(INCOMPLETE) {"incomplete"}
        else if self.blockers.contains(STOPPED) {"stopped"}
        else if failed {"incomplete"}
        else if self.blockers.contains(UNVERIFIED) {"unverified"}
        else if self.blockers.contains(IN_USE) {"referenced"}
        else {"incomplete"})
    }
}

#[cfg(test)]
#[test]
fn automatic_runtime_cleanup_keeps_quarantine_failures_visible_even_when_no_named_builds_remain() {
    let mut report=Report::default();
    assert_eq!(report.update_status(false),None);
    report.blockers.insert(STOPPED);
    assert_eq!(report.update_status(false),Some("stopped"));
}

struct Rewrite {
    data:PathBuf, compat:PathBuf, parent:PathBuf, name:std::ffi::OsString,
    old:PathBuf, new:PathBuf, stamp:(u64,u64,u64,i64,i64,i64,i64,u32), parent_id:(u64,u64),
    old_file:PathBuf, old_file_stamp:(u64,u64,u64,i64,i64,i64,i64,u32),
    new_file:PathBuf, new_file_stamp:(u64,u64,u64,i64,i64,i64,i64,u32),
}
fn identity(m:&fs::Metadata)->(u64,u64){(m.dev(),m.ino())}

fn data_dir(path:&Path,uid:u32)->io::Result<(File,bool)> {
    let m=fs::symlink_metadata(path)?;
    if path.canonicalize()?!=path || !m.is_dir() || !owned_game_data(&m,uid){return Err(invalid(INCOMPLETE));}
    let fd=directory(path)?;
    if identity(&m)!=identity(&fd.metadata()?){return Err(invalid(INCOMPLETE));}
    // A real, same-mount private ancestor makes a permissive cache mode
    // harmless to other users. Do not apply this exception to runtimes.
    let private=m.mode()&0o077==0 || private_game_data(path,uid).is_ok();
    Ok((fd,private))
}
fn child(parent:&File,name:&OsStr,mount:u64,uid:u32,private:bool)->io::Result<(File,bool)> {
    let path=beneath(parent).join(name);
    let meta=fs::symlink_metadata(&path)?;
    if !meta.is_dir() || meta.uid()!=uid || (!private && meta.mode()&0o002!=0){return Err(invalid(INCOMPLETE));}
    let fd=directory(&path)?;
    if stamp(&meta)!=stamp(&fd.metadata()?) || crate::core_install_state::evidence::mount_id(&fd)?!=mount {
        return Err(invalid(INCOMPLETE));
    }
    Ok((fd,private || meta.mode()&0o077==0))
}
fn open_parent(data:&Path,rel:&Path,uid:u32)->io::Result<File> {
    let (mut dir,mut private)=data_dir(data,uid)?;
    let mount=crate::core_install_state::evidence::mount_id(&dir)?;
    for c in rel.components() {
        let Component::Normal(name)=c else{return Err(invalid(INCOMPLETE));};
        (dir,private)=child(&dir,name,mount,uid,private)?;
    }
    Ok(dir)
}

fn pfx_slot(path:&Path)->Option<(&Path,&Path)> {
    let mut parts=path.components();
    let first=parts.next()?;
    if first==Component::Normal("compatdata".as_ref()) {
        if !matches!(parts.next(),Some(Component::Normal(_))){return None;}
    }else if first==Component::Normal("runtime-prefixes".as_ref()) {
        if !matches!(parts.next(),Some(Component::Normal(f)) if f.to_str().is_some_and(|f|FAMILIES.contains(&f)))
            || !matches!(parts.next(),Some(Component::Normal(g)) if g=="prefixes"||g.to_str().is_some_and(build_id))
            || !matches!(parts.next(),Some(Component::Normal(_))) {return None;}
        if parts.next()!=Some(Component::Normal("compatdata".as_ref())) {return None;}
    }else{return None;}
    let tail=parts.as_path();
    if parts.next()!=Some(Component::Normal("pfx".as_ref())){return None;}
    // Components doesn't expose its consumed slice; count the fixed layout
    // to return the compatibility directory without accepting arbitrary pfx.
    let count=if first==Component::Normal("compatdata".as_ref()){2}else{5};
    let mut compat=path;
    for _ in count..path.components().count(){compat=compat.parent()?;}
    debug_assert!(tail.starts_with("pfx"));
    Some((compat,parts.as_path()))
}
fn same_slot(slot:&Path,suffix:&Path)->bool {
    if !crate::core_save_import::runtime_component(slot,suffix).is_some_and(|mapped|mapped==suffix){return false;}
    let abi=if slot.parent()==Some(Path::new("drive_c/windows/system32")){"x86_64-windows"}
        else if slot.parent()==Some(Path::new("drive_c/windows/syswow64")){"i386-windows"}
        else {return slot.parent()==Some(Path::new("drive_c/windows/Fonts"));};
    suffix.components().any(|part|part==Component::Normal(abi.as_ref()))
}

fn manifest_slot(runtime:&Path,manifest:&Value,slot:&Path,suffix:&Path)->bool {
    if same_slot(slot,suffix){return true;}
    // The verified Wine template also declares generated slots outside the
    // top-level ABI folders, e.g. .NET, drivers, ADO and WinSxS. Require the
    // exact slot and the exact declared endpoint, not a path-prefix pattern.
    let template=Path::new("files/share/default_pfx").join(slot);
    let Some(target)=template.to_str().and_then(|key|manifest["symlinks"][key].as_str())else{return false;};
    let target=Path::new(target);
    if target.is_absolute()||slot.file_name()!=suffix.file_name(){return false;}
    let path=runtime.join(&template);
    let expected=runtime.join("files").join(suffix);
    lexical(&path.parent().unwrap().join(target))==expected
        && fs::read_link(path).is_ok_and(|actual|actual==target)
}

struct Scan<'a> {
    work:&'a Work,uid:u32,current:&'a crate::core_runtime::Resolved,manifest:&'a Value,
    runtime:&'a Path,releases:&'a Path,alias:&'a Path,anchor:Option<&'a str>,
    visited:usize,keep:HashSet<String>,alias_used:bool,alias_blocked:bool,store_used:bool,rewrites:BTreeMap<PathBuf,Rewrite>,plan:bool,
    old_builds:BTreeMap<String,Option<(crate::core_runtime::Resolved,Value)>>,
}
impl Scan<'_> {
    fn note_path(&mut self,path:&Path) {
        noted(path,self.releases,&mut self.keep);
        if path.starts_with(self.alias){self.alias_used=true;}
    }
    /// Record every intermediate path, not only the final canonical target.
    /// In particular `old/../current` still needs the old directory to exist.
    fn trace(&mut self,joined:&Path)->io::Result<(bool,Option<PathBuf>)> {
        fn parts(path:&Path)->VecDeque<std::ffi::OsString>{
            path.components().filter_map(|c|match c {
                Component::Normal(n)=>Some(n.to_owned()),Component::ParentDir=>Some("..".into()),_=>None,
            }).collect()
        }
        let mut path=PathBuf::from("/");
        let mut to_visit=parts(joined);
        let mut hops=0;
        let mut alias_seen=false;
        let mut suffix=None;
        while let Some(part)=to_visit.pop_front() {
            self.work.check()?;
            if part==".."{path.pop();if path.as_os_str().is_empty(){path.push("/");}continue;}
            path.push(&part);self.note_path(&path);
            let m=match path.symlink_metadata(){
                Ok(m)=>m,
                Err(e) if matches!(e.kind(),io::ErrorKind::NotFound|io::ErrorKind::NotADirectory)=>return Ok((alias_seen,None)),
                Err(e)=>return Err(e),
            };
            if m.is_symlink() {
                hops+=1;
                if hops>40{return Ok((alias_seen,None));} // the kernel cannot resolve this link either
                if path==self.alias {
                    if alias_seen{return Ok((true,None));}
                    alias_seen=true;
                    if !to_visit.is_empty()&&!to_visit.iter().any(|c|c=="..") {suffix=Some(to_visit.iter().collect());}
                }else if alias_seen {
                    // A declared leaf may itself be a link. External or
                    // intermediate targets never qualify for alias cutover.
                    if !to_visit.is_empty(){suffix=None;}
                }
                let target=fs::read_link(&path)?;
                path.pop();if target.is_absolute(){path=PathBuf::from("/");}
                let mut next=parts(&target);next.append(&mut to_visit);to_visit=next;
            }
        }
        Ok((alias_seen,suffix))
    }
    fn walk(&mut self,root:&Path,path:&Path,dir:&File,private:bool,mount:u64,depth:usize,pending:bool)->io::Result<()> {
        self.work.check()?;
        if depth>64{return Err(invalid(INCOMPLETE));}
        let before=dir.metadata()?;
        for entry in fs::read_dir(beneath(dir))? {
            self.work.check()?;
            self.visited+=1;
            if self.visited>MAX_SCAN {return Err(invalid(INCOMPLETE));}
            let entry=entry?;let name=entry.file_name();let rel=path.join(&name);
            let meta=fs::symlink_metadata(entry.path())?;
            if meta.is_dir() {
                let (sub,inside)=child(dir,&name,mount,self.uid,private)?;
                let mut pending=pending;
                if name==".nexus-pending-pfx" && path.starts_with("compatdata") && path.components().count()==2 {
                    let name=path.file_name().and_then(OsStr::to_str).ok_or_else(||invalid(INCOMPLETE))?;
                    let trusted=crate::core_prefix::inspect_named_pending(dir,name,self.uid)?.ok_or_else(||invalid(INCOMPLETE))?;
                    if identity(&trusted.metadata()?)!=identity(&sub.metadata()?) {return Err(invalid(INCOMPLETE));}
                    pending=true;
                }
                self.walk(root,&rel,&sub,inside,mount,depth+1,pending)?;
            }else if meta.is_symlink() {
                let original=fs::read_link(entry.path())?;
                let joined=if original.is_absolute(){original.clone()}else{root.join(path).join(&original)};
                let resolved=joined.canonicalize().ok();
                let in_legacy_prefix=rel.starts_with("prefixes")&&rel.components().count()>2
                    || rel.starts_with("runtime-prefixes") && rel.components().nth(4)==Some(Component::Normal("wine".as_ref()))
                        && rel.components().count()>5;
                if pfx_slot(&rel).is_none_or(|(_,slot)|slot.as_os_str().is_empty()) && !in_legacy_prefix && !pending
                    && (resolved.as_ref().is_some_and(|p|p.is_dir()) || rel.file_name()==Some(OsStr::new("pfx")))
                    && !resolved.as_ref().is_some_and(|p|p.starts_with(self.releases)) {
                    return Err(invalid(INCOMPLETE)); // an opaque prefix root rather than a user-folder link in a prefix
                }
                self.link(root,path,rel,name,original,joined,resolved,meta,&before)?;
            }
        }
        if stamp(&before)!=stamp(&dir.metadata()?){return Err(invalid(INCOMPLETE));}
        Ok(())
    }
    fn link(&mut self,data:&Path,parent:&Path,relative:PathBuf,name:std::ffi::OsString,old:PathBuf,joined:PathBuf,
        resolved:Option<PathBuf>,meta:fs::Metadata,parent_meta:&fs::Metadata)->io::Result<()> {
        let normalized=lexical(&joined);
        self.note_path(&normalized);
        if let Some(resolved)=&resolved {self.note_path(resolved);}
        if normalized==self.releases || resolved.as_deref()==Some(self.releases){self.store_used=true;}
        let (via_alias,alias_suffix)=self.trace(&joined)?;
        if via_alias||normalized.starts_with(self.alias) {
            self.alias_used=true;
            if self.anchor!=self.current.build_id.as_deref() {
                let valid=if let (Some(suffix),Some((_,slot)),Some(endpoint),Some(anchor))=(alias_suffix,pfx_slot(&relative),resolved,self.anchor) {
                    let old_valid=if meta.uid()!=self.uid || !suffix.components().all(|c|matches!(c,Component::Normal(_))) {false}
                    else if let Some((old,manifest))=self.verified_old(anchor) {
                        manifest_slot(&old.root,manifest,slot,&suffix)
                            && crate::core_save_import::activation_target(&old.root,manifest,slot,&suffix).ok().flatten()
                                .and_then(|path|path.canonicalize().ok()).as_ref()==Some(&endpoint)
                    }else{false};
                    old_valid&&crate::core_save_import::activation_target(&self.current.root,self.manifest,slot,&suffix).ok().flatten().is_some()
                }else{false};
                if !valid{self.alias_blocked=true;}
            }
            return Ok(()); // shared alias is moved once, not one link at a time
        }
        if !self.plan || meta.uid()!=self.uid || !old.is_absolute(){return Ok(());}
        let candidate=(|| {
            let mut pieces=joined.strip_prefix(self.releases).ok()?.components();
            let Some(Component::Normal(id))=pieces.next() else{return None;};
            let id=id.to_str().filter(|id|build_id(id)&&self.current.build_id.as_deref()!=Some(id))?;
            if pieces.next()!=Some(Component::Normal("files".as_ref()))
                {return None;}
            Some((id,pieces.as_path()))
        })();
        let (Some((id,suffix)),Some((compat,slot)),Some(old_file))=(candidate,pfx_slot(&relative),resolved)else{return Ok(());};
        if self.current.build_id.as_deref()==Some(id){return Ok(());}
        let Some((old_build,manifest))=self.verified_old(id) else{return Ok(());};
        if !manifest_slot(&old_build.root,manifest,slot,suffix){return Ok(());}
        let Ok(Some(verified_old))=crate::core_save_import::activation_target(&old_build.root,manifest,slot,suffix) else{return Ok(());};
        if verified_old.canonicalize().ok().as_ref()!=Some(&old_file){return Ok(());}
        let old_file_stamp=stamp(&old_file.symlink_metadata()?);
        let Ok(Some(new))=crate::core_save_import::activation_target(&self.current.root,self.manifest,slot,suffix) else{return Ok(());};
        let new_file=new.canonicalize()?;
        let new_file_stamp=stamp(&new_file.symlink_metadata()?);
        if self.rewrites.len()>=MAX_MOVES{return Err(invalid(INCOMPLETE));}
        self.rewrites.insert(data.join(&relative),Rewrite{data:data.into(),compat:compat.into(),parent:parent.into(),name,old,new,
            stamp:stamp(&meta),parent_id:identity(parent_meta),old_file,old_file_stamp,new_file,new_file_stamp});
        Ok(())
    }
    fn verified_old(&mut self,id:&str)->Option<&(crate::core_runtime::Resolved,Value)> {
        self.old_builds.entry(id.to_owned()).or_insert_with(|| {
            let receipts=Dir::capture(self.releases.parent()?.join("receipts").as_path()).ok()?;
            let receipt:Value=serde_json::from_slice(&receipts.read(&format!("{id}.json"),64*1024).ok()?).ok()?;
            if receipt["buildId"]!=id{return None;}
            let old=crate::core_runtime::verify_managed_build(self.runtime,&self.current.family,&receipt,true).ok()?;
            let manifest=old.captured_manifest().ok()?;
            Some((old,manifest))
        }).as_ref()
    }
    fn roots(&mut self,roots:&BTreeSet<PathBuf>)->io::Result<()> {
        for root in roots {
            let (dir,private)=match data_dir(root,self.uid) {
                Ok(pair)=>pair,Err(e) if e.kind()==io::ErrorKind::NotFound && root.symlink_metadata().is_err_and(|e|e.kind()==io::ErrorKind::NotFound)=>continue,
                Err(e)=>return Err(e),
            };
            let mount=crate::core_install_state::evidence::mount_id(&dir)?;
            for name in ["compatdata","prefixes","runtime-prefixes"] {
                let leaf=beneath(&dir).join(name);
                match leaf.symlink_metadata(){
                    Ok(_)=>{let (tree,inside)=child(&dir,OsStr::new(name),mount,self.uid,private)?;
                        self.walk(root,Path::new(name),&tree,inside,mount,0,false)?;},
                    Err(e) if e.kind()==io::ErrorKind::NotFound=>(),
                    Err(e)=>return Err(e),
                }
            }
            if identity(&dir.metadata()?)!=identity(&root.symlink_metadata()?){return Err(invalid(INCOMPLETE));}
        }
        Ok(())
    }
}

fn replace_link(change:Rewrite,uid:u32,compat:&File,rebased:&mut usize)->io::Result<()> {
    let parent=open_parent(&change.data,&change.parent,uid)?;
    let path=beneath(&parent).join(&change.name);
    let revalidate=||->io::Result<()> {
        let bound=open_parent(&change.data,&change.parent,uid)?;
        let current_compat=open_parent(&change.data,&change.compat,uid)?;
        let meta=path.symlink_metadata()?;
        if identity(&bound.metadata()?)!=change.parent_id||identity(&parent.metadata()?)!=change.parent_id
            || identity(&current_compat.metadata()?)!=identity(&compat.metadata()?)
            || change.old.canonicalize().ok().as_ref()!=Some(&change.old_file)
            || stamp(&change.old_file.symlink_metadata()?)!=change.old_file_stamp
            || change.new.canonicalize().ok().as_ref()!=Some(&change.new_file)
            || stamp(&change.new_file.symlink_metadata()?)!=change.new_file_stamp
            || !meta.is_symlink()||meta.uid()!=uid||stamp(&meta)!=change.stamp||fs::read_link(&path)?!=change.old {
            return Err(invalid(INCOMPLETE));
        }
        Ok(())
    };
    revalidate()?;
    let temp=tempfile::Builder::new().prefix(".nexus-runtime-link-").permissions(std::fs::Permissions::from_mode(0o700)).tempdir_in(beneath(compat))?;
    let holder=directory(temp.path())?;
    let link=temp.path().join("link");symlink(&change.new,&link)?;
    let staged=identity(&link.symlink_metadata()?);
    let name=CString::new(change.name.as_bytes())?;
    let exchange=||->io::Result<()> {
        // A regular file racing the last check must never be destroyed.
        // Exchange atomically, then check precisely what was displaced.
        let value=unsafe{nix::libc::renameat2(holder.as_raw_fd(),c"link".as_ptr(),parent.as_raw_fd(),name.as_ptr(),nix::libc::RENAME_EXCHANGE)};
        if value!=0 {return Err(io::Error::last_os_error());}
        Ok(())
    };
    revalidate()?;exchange()?;
    let displaced=link.symlink_metadata().is_ok_and(|m|m.is_symlink()&&identity(&m)==(change.stamp.0,change.stamp.1))
        && fs::read_link(&link).is_ok_and(|v|v==change.old);
    if !displaced {
        let restored=path.symlink_metadata().is_ok_and(|m|identity(&m)==staged) && exchange().is_ok()
            && link.symlink_metadata().is_ok_and(|m|m.is_symlink()&&identity(&m)==staged)
            && fs::read_link(&link).is_ok_and(|v|v==change.new);
        if !restored {
            let _retained=temp.keep();
            compat.sync_all()?;
        }
        return Err(invalid(INCOMPLETE));
    }
    *rebased+=1;
    parent.sync_all()
}

fn redirect(family:&Dir,expected:&(String,bool),current:&str)->io::Result<()> {
    if read_alias(family)?.as_ref()!=Some(expected){return Err(deferred());}
    let files=family.path.join(expected_target(current));
    Dir::capture(&files)?;
    let temp=tempfile::Builder::new().prefix(".nexus-runtime-link-").tempdir_in(family.base())?;
    let link=temp.path().join("link");
    symlink(if expected.1{pinned_target(current)}else{expected_target(current)},&link)?;
    if read_alias(family)?.as_ref()!=Some(expected){return Err(deferred());}
    fs::rename(link,family.base().join(SHARED))?;family.fd.sync_all()
}

pub(in crate::core_runtime_import) fn apply(profile:&Path,runtime_root:&Path,id:&str,expected:&str,expected_raw:&[u8],work:&Work,report:&mut Report)->io::Result<()> {
    let uid=owner()?;
    let lease=profile_directory(profile,uid)?;
    lease.try_lock().map_err(|_|invalid(ACTIVE))?;
    let runtime=Dir::capture(runtime_root)?;
    let _lock=lock_runtime_root(&runtime)?;
    let family=Dir::capture(&runtime.path.join("variants").join(id))?;
    let releases_dir=Dir::capture(&family.path.join("releases"))?;
    let receipts_dir=Dir::capture(&family.path.join("receipts"))?;
    let mount=crate::core_install_state::evidence::mount_id(&runtime.fd)?;
    for dir in [&family,&releases_dir,&receipts_dir] {
        if crate::core_install_state::evidence::mount_id(&dir.fd)?!=mount{return Err(invalid("Old runtime versions are on a separate mount. No release was removed."));}
    }
    let (raw,pointer)=crate::core_runtime::update_pointer(runtime_root,id)?;
    if pointer["buildId"]!=expected || raw!=expected_raw{return Err(invalid("The active runtime changed. Open Settings and review cleanup again."));}
    let bound=||->io::Result<()> {
        work.check()?;runtime.check()?;family.check()?;releases_dir.check()?;receipts_dir.check()?;
        crate::core_entitlements::lease_owner(profile,&lease).map_err(|_|invalid("The launcher profile changed."))?;
        if crate::app_paths::APPIMAGE && !cfg!(test){crate::app_paths::check_retention_profile(profile,uid)?;}
        if crate::core_runtime::configured_root(&crate::core::snapshot(profile)?)?!=runtime_root
            || family.pointer()?.as_deref()!=Some(&raw){return Err(invalid("The active runtime changed. Open Settings and review cleanup again."));}
        Ok(())
    };
    bound()?;active_processes(runtime_root).map_err(|_|invalid(ACTIVE))?;
    work.phase("Verifying the current runtime before cleanup");
    let current=crate::core_runtime::verify_managed_build(runtime_root,id,&pointer,true)?;
    let manifest=current.captured_manifest()?;
    let releases=family.path.join("releases");
    let installed=||->io::Result<HashSet<String>> {
        let releases=Dir::capture(&releases)?;
        let mut builds=HashSet::new();
        for entry in fs::read_dir(releases.base())? {
            work.check()?;
            let name=entry?.file_name();
            if let Some(id)=name.to_str().filter(|id|build_id(id)&&*id!=expected){builds.insert(id.to_owned());}
        }
        Ok(builds)
    };
    report.remaining=installed()?.len();
    if report.remaining==0{return Ok(());}
    let alias=family.path.join(SHARED);
    let anchor=read_alias(&family)?;
    if let Some((id,_))=&anchor {checked_alias_files(&family,id)?;}
    let (mut roots,_leases)=prefix_roots(&runtime,profile).map_err(|_|invalid(INCOMPLETE))?;
    configured_roots(&crate::core::snapshot(profile)?,&mut roots).map_err(|_|invalid(INCOMPLETE))?;
    let scan=|plan|Scan{work,uid,current:&current,manifest:&manifest,runtime:runtime_root,releases:&releases,
        alias:&alias,anchor:anchor.as_ref().map(|(id,_)|id.as_str()),visited:0,keep:HashSet::new(),alias_used:false,alias_blocked:false,store_used:false,
        rewrites:BTreeMap::new(),plan,old_builds:BTreeMap::new()};
    work.phase("Checking existing runtime links");
    let mut before=scan(true);
    if before.roots(&roots).is_err(){report.blockers.insert(INCOMPLETE);return work.check();}
    bound()?;active_processes(runtime_root).map_err(|_|invalid(ACTIVE))?;
    let mut prefix_locks=BTreeMap::new();
    for (data,compat) in before.rewrites.values().map(|r|(&r.data,&r.compat)) {
        work.check()?;
        let path=data.join(compat);
        if let std::collections::btree_map::Entry::Vacant(slot)=prefix_locks.entry(path) {
            let fd=open_parent(data,compat,uid)?;
            let meta=fd.metadata()?;
            if meta.uid()!=uid || meta.mode()&0o077!=0{return Err(invalid(INCOMPLETE));}
            fd.try_lock().map_err(|_|invalid(ACTIVE))?;
            slot.insert(fd);
        }
    }
    work.phase("Reconnecting verified prefix files");
    for change in before.rewrites.into_values() {
        work.check()?;
        let lease=&prefix_locks[&change.data.join(&change.compat)];
        if replace_link(change,uid,lease,&mut report.rebased).is_err(){report.blockers.insert(STOPPED);return Ok(());}
    }
    work.phase("Rechecking prefix dependencies before removal");
    let mut after=scan(false);
    if after.roots(&roots).is_err(){report.blockers.insert(INCOMPLETE);return work.check();}
    bound()?;active_processes(runtime_root).map_err(|_|invalid(ACTIVE))?;
    if after.store_used{report.blockers.insert(IN_USE);return Ok(());}
    if let Some(anchor)=&anchor {
        if read_alias(&family)?.as_ref()!=Some(anchor){return Err(deferred());}
        if after.alias_blocked {after.keep.insert(anchor.0.clone());}
        else if anchor.0!=expected {
            redirect(&family,anchor,expected)?;
            if after.alias_used {
                // Discard the pre-cutover dependency set. A fresh pass must
                // still find independent direct and intermediate old paths.
                after=scan(false);
                after.anchor=Some(expected);
                if after.roots(&roots).is_err(){report.blockers.insert(INCOMPLETE);return work.check();}
                bound()?;active_processes(runtime_root).map_err(|_|invalid(ACTIVE))?;
            }
        }
    }
    after.keep.insert(expected.to_owned());
    let before=installed()?;
    if before.iter().any(|id|after.keep.contains(id)){report.blockers.insert(IN_USE);}
    work.phase("Removing verified unused runtime versions");
    let result=prune(&runtime,&family,id,&after.keep,&work.cancel,Some((work,&bound)),&mut report.removed);
    report.remaining=installed().map(|v|v.len()).unwrap_or(before.len().saturating_sub(report.removed));
    if result.is_err(){report.blockers.insert(STOPPED);return work.check();}
    if report.remaining>before.iter().filter(|id|after.keep.contains(*id)).count(){report.blockers.insert(UNVERIFIED);}
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore = "explicit read-only prefix plan probe; no relinking or deletion"]
fn runtime_cleanup_plan_read_only_probe() {
    let runtime=PathBuf::from(std::env::var_os("NEXUS_CLEANUP_AUDIT_RUNTIME").unwrap());
    let roots:BTreeSet<_>=std::env::split_paths(&std::env::var_os("NEXUS_CLEANUP_AUDIT_ROOTS").unwrap()).collect();
    let uid=owner().unwrap();
    let work=Work{cancel:std::sync::Arc::new(AtomicBool::new(false)),phase:Default::default(),deadline:std::time::Instant::now()+std::time::Duration::from_secs(540)};
    for id in FAMILIES {
        let family=Dir::capture(&runtime.join("variants").join(id)).unwrap();
        let (_,pointer)=crate::core_runtime::update_pointer(&runtime,id).unwrap();
        let current=crate::core_runtime::verify_managed_build(&runtime,id,&pointer,true).unwrap();
        let manifest=current.captured_manifest().unwrap();
        let releases=family.path.join("releases");let alias=family.path.join(SHARED);
        let anchor=read_alias(&family).unwrap();
        let mut scan=Scan{work:&work,uid,current:&current,manifest:&manifest,runtime:&runtime,releases:&releases,alias:&alias,
            anchor:anchor.as_ref().map(|(id,_)|id.as_str()),visited:0,keep:HashSet::new(),alias_used:false,alias_blocked:false,store_used:false,
            rewrites:BTreeMap::new(),plan:true,old_builds:BTreeMap::new()};
        scan.roots(&roots).unwrap_or_else(|e|panic!("{id} at {} entries: {e}",scan.visited));
        eprintln!("{id}: {} entries, {} verified direct rewrites, alias seen={}, alias blocked={}, release-root reference={}",
            scan.visited,scan.rewrites.len(),scan.alias_used,scan.alias_blocked,scan.store_used);
    }
}

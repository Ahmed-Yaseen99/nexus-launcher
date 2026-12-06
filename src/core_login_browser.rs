//! Installed sign-in browsers and a profile-local choice. No bundled fallback,
//! user-supplied command, shell parsing, or access to an ordinary browser profile.
use std::{fs::{self,File,OpenOptions},io::{self,Read,Write},os::unix::fs::{MetadataExt,OpenOptionsExt},path::{Path,PathBuf}};
use nix::fcntl::OFlag;
use serde_json::{json,Value};
use crate::core::{beneath,invalid,profile_directory};
const PREF:&str=".nexus-signin-browser-v1";
#[derive(Clone,Debug,PartialEq,Eq)]
pub(crate) enum Launch {Native(PathBuf),Flatpak(crate::core_browser_flatpak::Flatpak),Snap(&'static Snap)}
impl From<PathBuf> for Launch {fn from(path:PathBuf)->Self {Self::Native(path)}}
impl Launch {
 pub(crate) fn is_firefox(&self)->bool {
  match self {
   Self::Flatpak(app)=>crate::core_browser_flatpak::firefox(&app.app),
   Self::Snap(app)=>app.key==SNAP_FIREFOX,
   Self::Native(path)=>BROWSERS.iter().filter(|b|matches!(b.id,"firefox"|"librewolf"|"zen"|"floorp"|"waterfox"))
    .any(|b|b.paths.iter().any(|raw|Path::new(raw)==path||Path::new(raw).canonicalize().ok().as_ref()==Some(path))),
  }
 }
}
fn native_key(key:&str)->Option<(&'static Browser,Option<usize>)> {
 if let Some(tail)=key.strip_prefix("native:") {
  let (id,index)=tail.split_once(':')?;let index=index.parse::<usize>().ok()?;
  let browser=BROWSERS.iter().find(|b|b.id==id)?;
  (index<browser.paths.len()).then_some((browser,Some(index)))
 }else{BROWSERS.iter().find(|b|b.id==key).map(|b|(b,None))}
}
pub(crate) const SNAP_FIREFOX:&str="snap:firefox";
#[derive(Debug,PartialEq,Eq)]
pub(crate) struct Snap { key:&'static str, label:&'static str, pub(crate) package:&'static str, pub(crate) command:&'static str, pub(crate) binary:&'static str }
const SNAPS:&[Snap]=&[
 Snap{key:SNAP_FIREFOX,label:"Firefox (Snap)",package:"firefox",command:"firefox",binary:"usr/lib/firefox/firefox"},
 Snap{key:"snap:chromium",label:"Chromium (Snap)",package:"chromium",command:"chromium",binary:"usr/lib/chromium-browser/chrome"},
 Snap{key:"snap:brave",label:"Brave (Snap)",package:"brave",command:"brave",binary:"opt/brave.com/brave/brave"},
 Snap{key:"snap:vivaldi",label:"Vivaldi (Snap)",package:"vivaldi",command:"vivaldi.vivaldi-stable",binary:"opt/vivaldi/vivaldi"},
 Snap{key:"snap:opera",label:"Opera (Snap)",package:"opera",command:"opera",binary:"usr/bin/opera"},
];
fn snap_installed(app:&Snap)->bool {
 let cli=Path::new("/usr/bin/snap");
 let trusted=|path:&Path|path.metadata().is_ok_and(|m|m.is_file()&&m.uid()==0&&m.mode()&0o022==0&&m.mode()&0o111!=0);
 let Ok(binary)=cli.canonicalize() else{return false};
 trusted(&binary)&&["/snap","/var/lib/snapd/snap"].iter().map(Path::new).any(|root|
  root.join("bin").join(app.command).canonicalize().is_ok_and(|p|p==binary)&&trusted(&root.join(app.package).join("current").join(app.binary)))
}
pub(crate) fn known_key(key:&str)->bool {SNAPS.iter().any(|a|a.key==key)||native_key(key).is_some()||crate::core_browser_flatpak::key_parts(key).is_some()}
fn resolve_key(key:&str)->io::Result<Launch> {
 if let Some(app)=SNAPS.iter().find(|a|a.key==key){return snap_installed(app).then_some(Launch::Snap(app)).ok_or_else(||invalid("The selected Snap browser is not installed"));}
 if key.starts_with("flatpak:") {
  crate::core_browser_flatpak::key_parts(key).ok_or_else(||invalid("Invalid Flatpak browser"))?;

  return crate::core_browser_flatpak::resolve(key).map(Launch::Flatpak);
 }
 let (browser,index)=native_key(key).filter(|(b,_)|b.supported).ok_or_else(||invalid("Unsupported sign-in browser"))?;
 let path=match index {Some(index)=>candidate(browser.paths[index]),None=>executable(browser)};
 path.map(Launch::Native).ok_or_else(||invalid("The selected browser is not installed"))
}
struct Browser {id:&'static str,label:&'static str,paths:&'static [&'static str],supported:bool}
const BROWSERS:&[Browser]=&[
 Browser{id:"chromium",label:"Chromium",paths:&["/usr/bin/chromium","/usr/bin/chromium-browser"],supported:true},
 Browser{id:"chrome",label:"Google Chrome",paths:&["/usr/bin/google-chrome-stable","/usr/bin/google-chrome"],supported:true},
 Browser{id:"brave",label:"Brave",paths:&["/usr/bin/brave-browser","/usr/bin/brave"],supported:true},
 Browser{id:"edge",label:"Microsoft Edge",paths:&["/usr/bin/microsoft-edge-stable","/usr/bin/microsoft-edge"],supported:true},
 Browser{id:"vivaldi",label:"Vivaldi",paths:&["/usr/bin/vivaldi-stable","/usr/bin/vivaldi"],supported:true},
 Browser{id:"opera",label:"Opera",paths:&["/usr/bin/opera","/usr/lib/opera/opera"],supported:true},
 Browser{id:"chrome-beta",label:"Google Chrome Beta",paths:&["/usr/bin/google-chrome-beta"],supported:true},
 Browser{id:"chrome-dev",label:"Google Chrome Dev",paths:&["/usr/bin/google-chrome-unstable"],supported:true},
 Browser{id:"edge-beta",label:"Microsoft Edge Beta",paths:&["/usr/bin/microsoft-edge-beta"],supported:true},
 Browser{id:"edge-dev",label:"Microsoft Edge Dev",paths:&["/usr/bin/microsoft-edge-dev"],supported:true},
 Browser{id:"firefox",label:"Firefox",paths:&["/usr/bin/firefox","/usr/lib/firefox/firefox","/opt/firefox/firefox"],supported:true},
 Browser{id:"librewolf",label:"LibreWolf",paths:&["/usr/bin/librewolf"],supported:true},
 Browser{id:"zen",label:"Zen Browser",paths:&["/usr/bin/zen-browser","/usr/bin/zen"],supported:true},
 Browser{id:"floorp",label:"Floorp",paths:&["/usr/bin/floorp"],supported:true},
 Browser{id:"waterfox",label:"Waterfox",paths:&["/usr/bin/waterfox"],supported:true},
];
fn candidate(raw:&str)->Option<PathBuf> {
 let path=Path::new(raw).canonicalize().ok()?;let m=fs::metadata(&path).ok()?;
 if !m.is_file()||m.mode()&0o111==0||m.mode()&0o022!=0||(m.uid()!=0&&m.uid()!=fs::metadata("/proc/self").ok()?.uid()){return None;}
 if path.starts_with("/snap") || path.starts_with("/var/lib/snapd") || path==Path::new("/usr/bin/snap") || path.starts_with("/usr/lib/snapd"){return None;}
 // Ubuntu's transitional packages can install a shell wrapper at the native
 // path. The confined browser cannot use the native adapter's private profile.
 let mut file=File::open(&path).ok()?;let mut magic=[0;2];file.read_exact(&mut magic).ok()?;
 if magic==*b"#!" {let mut script=String::new();file.take(16384).read_to_string(&mut script).ok()?;
  if script.contains("/snap/bin/")||script.contains("/snapd/snap/bin/")||script.contains("snap run "){return None;}
 }
 Some(path)
}
fn executable(browser:&Browser)->Option<PathBuf> {
 browser.paths.iter().find_map(|raw|candidate(raw))
}

/// Enumerate only installed identities understood by the same resolver used
/// to save the preference. Never execute a desktop entry's Exec line.
pub(crate) fn picker_options()->Vec<(String,String)> {
 let mut rows=Vec::new();
 for app in SNAPS.iter().filter(|a|snap_installed(a)){rows.push((app.label.into(),app.key.into()));}
 for b in BROWSERS.iter().filter(|b|b.supported) {
  let mut seen=std::collections::HashSet::new();
  for (i,raw) in b.paths.iter().enumerate() {
   if candidate(raw).is_some_and(|p|seen.insert(p)) {
    rows.push((format!("{} ({raw})",b.label),format!("native:{}:{i}",b.id)));
   }
  }
 }
 if crate::core_browser_flatpak::binary().is_some(){
  let user=std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(||std::env::var_os("HOME").map(|h|PathBuf::from(h).join(".local/share")));
  for base in user.into_iter().chain([PathBuf::from("/var/lib")]) {
   for &(app,label) in crate::core_browser_flatpak::APPS {
    let desktop=base.join("flatpak/exports/share/applications").join(format!("{app}.desktop"));
    if let Some(key)=desktop.to_str().and_then(|d|crate::core_browser_flatpak::application_key(app,d).ok()) {
     if !rows.iter().any(|(_,id)|id==&key) && resolve_key(&key).is_ok() {
      let (install,_,_,branch)=crate::core_browser_flatpak::key_parts(&key).unwrap();
      rows.push((format!("{label} (Flatpak, {install}, {branch})"),key));
     }
    }
   }
  }
 }
 rows
}
fn read_choice(dir:&File,owner:u32)->io::Result<Option<String>> {
 let file=match OpenOptions::new().read(true).custom_flags((OFlag::O_NOFOLLOW|OFlag::O_NONBLOCK).bits()).open(beneath(dir).join(PREF)) {
  Ok(f)=>f,Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(None),Err(e)=>return Err(e),
 };
 let m=file.metadata()?;
 if !m.is_file()||m.uid()!=owner||m.mode()&0o077!=0||m.nlink()!=1||m.len()>160{return Err(invalid("Unsafe browser preference"));}
 let mut s=String::new();file.take(161).read_to_string(&mut s)?;
 if !known_key(&s){return Err(invalid("Unknown browser preference"));}
 Ok(Some(s))
}
pub(crate) fn choice(profile:&Path)->Option<String> {
 let owner=fs::metadata("/proc/self").ok()?.uid();let dir=profile_directory(profile,owner).ok()?;
 read_choice(&dir,owner).ok().flatten()
}
pub(crate) fn any_supported()->bool {BROWSERS.iter().any(|b|b.supported&&executable(b).is_some())||SNAPS.iter().any(snap_installed)||crate::core_browser_flatpak::binary().is_some()}
#[cfg(test)]
pub(crate) fn test_snap(key:&str)->Launch {Launch::Snap(SNAPS.iter().find(|a|a.key==key).unwrap())}
#[cfg(test)]
pub(crate) fn test_native_firefox()->Launch {resolve_key("firefox").expect("requires a supported native Firefox installation, not a Snap wrapper")}
#[cfg(test)]
pub(crate) fn test_browser()->Option<PathBuf> {BROWSERS.iter().filter(|b|b.supported).find_map(executable)}
pub(crate) fn resolve(profile:&Path)->io::Result<Launch> {
 let id=choice(profile).ok_or_else(||invalid("Choose an installed sign-in browser"))?;
 resolve_key(&id)
}
pub(crate) fn projection(profile:&Path)->Value {
 let selected=choice(profile);
 let mut choices:Vec<_>=BROWSERS.iter().filter(|b|executable(b).is_some())
   .map(|b|json!({"id":b.id,"label":b.label,"supported":b.supported})).collect();
 for app in SNAPS.iter().filter(|a|snap_installed(a)){choices.push(json!({"id":app.key,"label":app.label,"supported":true}));}
 let ready=resolve(profile).is_ok();
 let label=selected.as_deref().and_then(|id|SNAPS.iter().find(|a|a.key==id).map(|a|a.label).or_else(||native_key(id).map(|(b,_)|b.label)));
 json!({"selected":selected,"label":label,"ready":ready,"choices":choices})
}
pub(crate) fn save(profile:&Path,id:&str)->io::Result<Value> {
 resolve_key(id)?;
 let owner=fs::metadata("/proc/self")?.uid();let dir=crate::core::ensure_profile_directory(profile,owner)?;
 dir.try_lock().map_err(|_|io::Error::new(io::ErrorKind::WouldBlock,"Profile is busy"))?;
 read_choice(&dir,owner)?; // Never replace an unsafe linked/shared preference.
 let mut tmp=tempfile::NamedTempFile::new_in(beneath(&dir))?;tmp.write_all(id.as_bytes())?;tmp.as_file().sync_all()?;
 tmp.persist(beneath(&dir).join(PREF)).map_err(|e|e.error)?;dir.sync_all()?;Ok(projection(profile))
}
#[cfg(test)]
mod tests {
 use super::*;
 #[test]
 fn snap_identity_is_exact_and_never_resolves_to_native() {
  for bad in ["snap", "snap:chrome", "snap:chromium --user-data-dir=/tmp", "snap:firefox --profile", "snap:firefox:beta", "/snap/bin/firefox"] {assert!(!known_key(bad));assert!(resolve_key(bad).is_err());}
  for app in SNAPS {assert!(known_key(app.key));let actual=resolve_key(app.key);assert_eq!(actual.is_ok(),snap_installed(app));
   if let Ok(launch)=actual{assert_eq!(launch,Launch::Snap(app));assert_eq!(launch.is_firefox(),app.key==SNAP_FIREFOX);}}
 }
 #[test]
 fn snap_wrapper_is_not_a_native_adapter_even_through_an_alias() {
  use std::os::unix::fs::{symlink,PermissionsExt};
  let dir=tempfile::tempdir().unwrap();let target=dir.path().join("firefox");let alias=dir.path().join("firefox-alias");
  fs::write(&target,b"#!/bin/sh\nexec /snap/bin/firefox \"$@\"\n").unwrap();
  fs::set_permissions(&target,fs::Permissions::from_mode(0o755)).unwrap();symlink(&target,&alias).unwrap();
  for path in [&target,&alias] {assert!(candidate(path.to_str().unwrap()).is_none());}
  fs::write(&target,b"#!/bin/sh\nexec /usr/lib/firefox/firefox \"$@\"\n").unwrap();
  assert_eq!(candidate(alias.to_str().unwrap()),Some(target));
 }
 #[test]
 fn native_application_identity_cannot_become_a_command_or_another_browser() {
  for value in ["/bin/sh", "sh -c google-chrome", "google-chrome --profile=/home/user", "flatpak", "unknown-browser"] {
   assert!(!known_key(value));assert!(resolve_key(value).is_err());
  }
  for (_,key) in picker_options(){assert!(known_key(&key));assert!(resolve_key(&key).is_ok());}
  assert!(native_key("native:chrome:999").is_none());assert!(native_key("native:unknown:0").is_none());
  let (browser,index)=native_key("native:chrome:1").unwrap();assert_eq!(index,Some(1));
  if candidate(browser.paths[1]).is_none()&&executable(browser).is_some(){assert!(resolve_key("native:chrome:1").is_err());}
  for (i,raw) in browser.paths.iter().enumerate(){if let Some(path)=candidate(raw){assert_eq!(resolve_key(&format!("native:chrome:{i}")).unwrap(),Launch::Native(path));}}
 }
 #[test]
 fn selection_is_explicit_fixed_and_never_uses_the_bundle_or_a_foreign_command() {
  let slot=tempfile::Builder::new().prefix("browser-choice-").tempdir_in(crate::core::profiles_root()).unwrap();let p=slot.path().join("service");
  assert!(choice(&p).is_none()&&resolve(&p).is_err());assert!(!p.exists());
  assert!(save(&p,"/bin/sh").is_err()&&save(&p,"chrome --user-data-dir=/home").is_err()&&save(&p,"unknown-browser").is_err());assert!(!p.exists());
  let Some(browser)=BROWSERS.iter().find(|b|b.supported&&executable(b).is_some()) else {return};
  save(&p,browser.id).unwrap();assert_eq!(choice(&p).as_deref(),Some(browser.id));assert_eq!(resolve(&p).unwrap(),Launch::Native(executable(browser).unwrap()));
  assert!(!p.join("portable-sdk").exists()&&!p.join(".nexus-setup-v1").exists());
  let pref=p.join(PREF);fs::remove_file(&pref).unwrap();let outside=slot.path().join("outside");fs::write(&outside,b"untouched").unwrap();
  std::os::unix::fs::symlink(&outside,&pref).unwrap();assert!(save(&p,browser.id).is_err());assert_eq!(fs::read(outside).unwrap(),b"untouched");
 }
}

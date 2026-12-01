//! Installed sign-in browsers and a profile-local choice. No bundled fallback,
//! user-supplied command, shell parsing, or access to an ordinary browser profile.
use std::{fs::{self,File,OpenOptions},io::{self,Read,Write},os::unix::fs::{MetadataExt,OpenOptionsExt},path::{Path,PathBuf}};
use nix::fcntl::OFlag;
use serde_json::{json,Value};
use crate::core::{beneath,invalid,profile_directory};
const PREF:&str=".nexus-signin-browser-v1";
#[derive(Clone,Debug,PartialEq,Eq)]
pub(crate) enum Launch {Native(PathBuf),Flatpak(crate::core_browser_flatpak::Flatpak)}
impl From<PathBuf> for Launch {fn from(path:PathBuf)->Self {Self::Native(path)}}
impl Launch {
 pub(crate) fn is_firefox(&self)->bool {
  match self {
   Self::Flatpak(app)=>crate::core_browser_flatpak::firefox(&app.app),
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
fn known_key(key:&str)->bool {native_key(key).is_some()||crate::core_browser_flatpak::key_parts(key).is_some()}
fn resolve_key(key:&str)->io::Result<Launch> {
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
 (m.is_file()&&m.mode()&0o111!=0&&m.mode()&0o022==0&&(m.uid()==0||m.uid()==fs::metadata("/proc/self").ok()?.uid())).then_some(path)
}
fn executable(browser:&Browser)->Option<PathBuf> {
 browser.paths.iter().find_map(|raw|{
  let path=Path::new(raw).canonicalize().ok()?;let m=fs::metadata(&path).ok()?;
  // Only fixed installed candidates. Resolve package-maintained symlinks, but
  // never take an executable/argument/profile path from IPC or saved settings.
  (m.is_file()&&m.mode()&0o111!=0&&m.mode()&0o022==0&&(m.uid()==0||m.uid()==fs::metadata("/proc/self").ok()?.uid()))
    .then_some(path)
 })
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
pub(crate) fn from_choice(choice:&crate::platform::browser_chooser::Choice)->Result<String,&'static str> {
 if let Some(app)=choice.flatpak.as_deref() {

  return crate::core_browser_flatpak::application_key(app,choice.desktop.as_deref().ok_or("The Flatpak desktop identity is missing.")?);
 }
 if !Path::new(&choice.executable).is_absolute(){return Err("The selected application's executable could not be resolved.");}
 let executable=Path::new(&choice.executable).canonicalize().map_err(|_|"The selected application is unavailable.")?;
 from_application(executable.to_str().ok_or("The selected executable path is invalid.")?)
}
pub(crate) fn from_application(exe:&str)->Result<String,&'static str> {
 for browser in BROWSERS {
  let index=browser.paths.iter().position(|raw| {
   exe==*raw || Path::new(raw).file_name().and_then(|s|s.to_str())==Some(exe)
    || Path::new(raw).canonicalize().ok().as_deref()==Some(Path::new(exe))
  });
  let Some(index)=index else {continue;};
  if !browser.supported {return Err("The selected browser's sign-in adapter is not implemented. No other browser was opened.");}
  if candidate(browser.paths[index]).is_none(){return Err("The selected browser is no longer installed.");}
  return Ok(format!("native:{}:{index}",browser.id));
 }
 Err("This application has no supported sign-in adapter. No other browser was selected.")
}
pub(crate) fn any_supported()->bool {BROWSERS.iter().any(|b|b.supported&&executable(b).is_some())||crate::core_browser_flatpak::binary().is_some()}
#[cfg(test)]
pub(crate) fn test_browser()->Option<PathBuf> {BROWSERS.iter().filter(|b|b.supported).find_map(executable)}
pub(crate) fn resolve(profile:&Path)->io::Result<Launch> {
 let id=choice(profile).ok_or_else(||invalid("Choose an installed sign-in browser"))?;
 resolve_key(&id)
}
pub(crate) fn projection(profile:&Path)->Value {
 let selected=choice(profile);
 let choices:Vec<_>=BROWSERS.iter().filter(|b|executable(b).is_some())
  .map(|b|json!({"id":b.id,"label":b.label,"supported":b.supported})).collect();
 let ready=resolve(profile).is_ok();
 let label=selected.as_deref().and_then(|id|BROWSERS.iter().find(|b|b.id==id)).map(|b|b.label);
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
 fn native_application_identity_cannot_become_a_command_or_another_browser() {
  for value in ["/bin/sh", "sh -c google-chrome", "google-chrome --profile=/home/user", "flatpak", "unknown-browser"] {
   assert!(from_application(value).is_err());
  }
  if candidate("/usr/bin/google-chrome-stable").is_some() {assert_eq!(from_application("google-chrome-stable"),Ok("native:chrome:0".into()));}
  assert!(native_key("native:chrome:999").is_none());assert!(native_key("native:unknown:0").is_none());
  let (browser,index)=native_key("native:chrome:1").unwrap();assert_eq!(index,Some(1));
  if candidate(browser.paths[1]).is_none()&&executable(browser).is_some(){assert!(resolve_key("native:chrome:1").is_err());}
  for raw in browser.paths {if let Some(path)=candidate(raw){let key=from_application(raw).unwrap();assert_eq!(resolve_key(&key).unwrap(),Launch::Native(path));}}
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

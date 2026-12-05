//! A selected exported Flatpak desktop entry, never a native-browser fallback.
use std::{io,path::{Path,PathBuf},process::{Command,Stdio},time::Duration};
use std::os::unix::fs::MetadataExt;
use crate::core::invalid;
#[derive(Clone,Debug,PartialEq,Eq)]
pub(crate) struct Flatpak {pub binary:PathBuf,pub installation:String,pub app:String,pub arch:String,pub branch:String,pub command:String}
pub(crate) const APPS:&[(&str,&str)]=&[
 ("com.google.Chrome","Google Chrome"),("org.chromium.Chromium","Chromium"),("com.brave.Browser","Brave"),
 ("com.microsoft.Edge","Microsoft Edge"),("com.vivaldi.Vivaldi","Vivaldi"),("com.opera.Opera","Opera"),
 ("org.mozilla.firefox","Firefox"),("io.gitlab.librewolf-community","LibreWolf"),("app.zen_browser.zen","Zen Browser"),("io.github.zen_browser.zen","Zen Browser"),("org.floorp.Floorp","Floorp"),("one.ablaze.floorp","Floorp"),("net.waterfox.waterfox","Waterfox"),
];
pub(crate) fn firefox(app:&str)->bool {matches!(app,"org.mozilla.firefox"|"io.gitlab.librewolf-community"|"app.zen_browser.zen"|"io.github.zen_browser.zen"|"org.floorp.Floorp"|"one.ablaze.floorp"|"net.waterfox.waterfox")}
pub(crate) fn binary()->Option<PathBuf> {
 let p=Path::new("/usr/bin/flatpak").canonicalize().ok()?;let m=p.metadata().ok()?;
 (m.is_file()&&m.uid()==0&&m.mode()&0o022==0&&m.mode()&0o111!=0).then_some(p)
}
fn token(s:&str)->bool {!s.is_empty()&&s.len()<=64&&s.bytes().all(|b|b.is_ascii_alphanumeric()||b"._-".contains(&b))}
pub(crate) fn key_parts(key:&str)->Option<(&str,&str,&str,&str)> {
 let mut p=key.split(':');if p.next()!=Some("flatpak"){return None;}
 let (installation,app,arch,branch)=(p.next()?,p.next()?,p.next()?,p.next()?);
 (p.next().is_none()&&matches!(installation,"user"|"system")&&APPS.iter().any(|(id,_)|*id==app)
  &&matches!(arch,"x86_64"|"aarch64")&&token(branch)).then_some((installation,app,arch,branch))
}
pub(crate) fn application_key(app:&str,desktop:&str)->Result<String,&'static str> {
 if !APPS.iter().any(|(id,_)|*id==app){return Err("This Flatpak browser has no sign-in adapter. No native browser was substituted.");}
 let path=Path::new(desktop).canonicalize().map_err(|_|"The selected Flatpak desktop entry is unavailable.")?;
 let parts:Vec<_>=path.iter().filter_map(|s|s.to_str()).collect();
 let index=parts.windows(2).position(|p|p==["flatpak","app"]).ok_or("The selected Flatpak installation could not be identified.")?;
 if parts.get(index+2)!=Some(&app){return Err("The selected Flatpak identity does not match its exported desktop entry.");}
 let arch=*parts.get(index+3).ok_or("The Flatpak architecture is unavailable.")?;
 let branch=*parts.get(index+4).ok_or("The Flatpak branch is unavailable.")?;
 let installation=if path.starts_with("/var/lib/flatpak/"){"system"}else{
  let base=std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(||std::env::var_os("HOME").map(|s|PathBuf::from(s).join(".local/share"))).ok_or("The user Flatpak installation is unavailable.")?;
  let root=base.join("flatpak").canonicalize().map_err(|_|"The user Flatpak installation is unavailable.")?;
  if !path.starts_with(root){return Err("This named Flatpak installation is not supported yet.");}"user"
 };
 let key=format!("flatpak:{installation}:{app}:{arch}:{branch}");
 key_parts(&key).ok_or("The selected Flatpak reference is invalid.")?;Ok(key)
}
pub(crate) fn resolve(key:&str)->io::Result<Flatpak> {
 let (installation,app,arch,branch)=key_parts(key).ok_or_else(||invalid("Invalid Flatpak browser"))?;
 let binary=binary().ok_or_else(||invalid("Flatpak is not available"))?;
 let mut query=Command::new(&binary);
 query.args(["info",&format!("--{installation}"),&format!("--arch={arch}"),"--show-metadata",app,branch])
  .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
 let raw=crate::core_account::read_bounded(&mut query,65536,Duration::from_secs(3))?;
 let raw=String::from_utf8(raw).map_err(|_|invalid("Invalid Flatpak metadata"))?;
 let mut application=false;let mut command=None;let mut identity=false;
 for line in raw.lines() {
  if line.starts_with('['){application=line=="[Application]";continue;}
  if !application{continue;}
  if line.strip_prefix("name=")==Some(app){identity=true;}
  if let Some(s)=line.strip_prefix("command="){command=Some(s);}
 }
 let command=command.filter(|s|!s.is_empty()&&s.len()<=256&&!s.starts_with('-')&&!s.chars().any(|c|c.is_whitespace()||c.is_control()))
  .filter(|s|!s.contains('/')||s.starts_with("/app/")).ok_or_else(||invalid("Unsupported Flatpak browser entry point"))?;
 if !identity{return Err(invalid("Unexpected Flatpak application identity"));}
 Ok(Flatpak{binary,installation:installation.into(),app:app.into(),arch:arch.into(),branch:branch.into(),command:command.into()})
}
#[cfg(test)]
mod tests {
 use super::*;
 #[test] fn references_are_exact_and_cannot_be_commands(){
  assert!(key_parts("flatpak:user:com.google.Chrome:x86_64:stable").is_some());
  for s in ["flatpak:other:com.google.Chrome:x86_64:stable","flatpak:user:org.other.App:x86_64:stable","flatpak:user:com.google.Chrome:x86_64:stable;sh","flatpak:user:com.google.Chrome:x86_64:../../home"]{assert!(key_parts(s).is_none());}
 }
}

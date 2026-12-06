//! Native GTK picker for installed sign-in adapters. No desktop Exec commands.
use std::{ffi::{CString,c_char,c_void},io::{self,Read},process::{Child,Command,Stdio}};
use serde_json::{json,Value};

pub(crate) struct Chooser {child:Child}
impl Chooser {
    pub(crate) fn start()->io::Result<Self> {
        let mut command=Command::new(std::env::current_exe()?);
        command.arg("--native-browser-picker").env_clear().env("PATH",std::env::var_os("PATH").unwrap_or_else(||"/usr/bin:/bin".into()))
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        // Desktop application metadata is needed by the system chooser, not a
        // browser profile. No selected desktop Exec line will ever be executed.
        for key in ["DISPLAY","WAYLAND_DISPLAY","XAUTHORITY","XDG_RUNTIME_DIR","DBUS_SESSION_BUS_ADDRESS","HOME",
            "XDG_CONFIG_HOME","XDG_DATA_HOME","XDG_DATA_DIRS","XDG_CURRENT_DESKTOP","LANG","LC_MESSAGES"] {
            if let Some(value)=std::env::var_os(key){command.env(key,value);}
        }
        Ok(Self{child:command.spawn()?})
    }
    pub(crate) fn poll(&mut self)->Option<Result<Option<String>,&'static str>> {
        let status=match self.child.try_wait(){Ok(Some(s))=>s,Ok(None)=>return None,Err(_)=>return Some(Err("The native browser chooser could not be observed."))};
        Some((||{
            if !status.success(){return Err("The native application chooser is unavailable on this desktop.");}
            let mut raw=Vec::new();self.child.stdout.take().ok_or("The native chooser returned no result.")?
                .take(16385).read_to_end(&mut raw).map_err(|_|"The native chooser result could not be read.")?;
            if raw.len()>16384{return Err("The native chooser returned an invalid result.");}
            let reply:Value=serde_json::from_slice(&raw).map_err(|_|"The native chooser returned an invalid result.")?;
            if reply["cancelled"]==true{return Ok(None);}
            let id=reply["selected"].as_str().filter(|s|s.len()<=160&&crate::core_login_browser::known_key(s))
                .ok_or("The native chooser returned an invalid browser identity.")?;
            Ok(Some(id.to_owned()))
        })())
    }
}
impl Drop for Chooser {
    fn drop(&mut self){if self.child.try_wait().ok().flatten().is_none(){let _=self.child.kill();}let _=self.child.wait();}
}

pub(crate) fn entry()->i32 {
    match unsafe{native()} {
        Ok(Some(id))=>{println!("{}",json!({"selected":id}));0},
        Ok(None)=>{println!("{}",json!({"cancelled":true}));0},
        Err(())=>{println!("{}",json!({"error":"native-chooser-unavailable"}));2},
    }
}

// GTK is optional and dynamically loaded from the installed system. Keeping it
// in a separate process avoids mixing GTK and Slint event loops or bundling GTK.
unsafe fn native()->Result<Option<String>,()> {
    // GTK registers GLib types/callbacks: retain it until this helper exits.
    let lib=std::mem::ManuallyDrop::new(libloading::Library::new("libgtk-3.so.0").map_err(|_|())?);
    macro_rules! symbol {($name:literal,$ty:ty)=>{*lib.get::<$ty>(concat!($name,"\0").as_bytes()).map_err(|_|())?};}
    let init=symbol!("gtk_init_check",unsafe extern "C" fn(*mut i32,*mut *mut *mut c_char)->i32);
    let create=symbol!("gtk_dialog_new",unsafe extern "C" fn()->*mut c_void);
    let create_chooser=symbol!("gtk_combo_box_text_new",unsafe extern "C" fn()->*mut c_void);
    let append=symbol!("gtk_combo_box_text_append_text",unsafe extern "C" fn(*mut c_void,*const c_char));
    let active=symbol!("gtk_combo_box_get_active",unsafe extern "C" fn(*mut c_void)->i32);
    let set_active=symbol!("gtk_combo_box_set_active",unsafe extern "C" fn(*mut c_void,i32));
    let title=symbol!("gtk_window_set_title",unsafe extern "C" fn(*mut c_void,*const c_char));
    let modal=symbol!("gtk_window_set_modal",unsafe extern "C" fn(*mut c_void,i32));
    let size=symbol!("gtk_window_set_default_size",unsafe extern "C" fn(*mut c_void,i32,i32));
    let content=symbol!("gtk_dialog_get_content_area",unsafe extern "C" fn(*mut c_void)->*mut c_void);
    let pack=symbol!("gtk_box_pack_start",unsafe extern "C" fn(*mut c_void,*mut c_void,i32,i32,u32));
    let label=symbol!("gtk_label_new",unsafe extern "C" fn(*const c_char)->*mut c_void);
    let button=symbol!("gtk_dialog_add_button",unsafe extern "C" fn(*mut c_void,*const c_char,i32)->*mut c_void);
    let show_all=symbol!("gtk_widget_show_all",unsafe extern "C" fn(*mut c_void));
    let run=symbol!("gtk_dialog_run",unsafe extern "C" fn(*mut c_void)->i32);
    let destroy=symbol!("gtk_widget_destroy",unsafe extern "C" fn(*mut c_void));
    if init(std::ptr::null_mut(),std::ptr::null_mut())==0{return Err(());}
    let dialog=create();
    if dialog.is_null(){return Err(());}
    title(dialog,b"Choose sign-in browser\0".as_ptr().cast());modal(dialog,1);size(dialog,480,140);
    let rows=crate::core_login_browser::picker_options();
    let chooser=create_chooser();
    if chooser.is_null(){destroy(dialog);return Err(());}
    let area=content(dialog);
    button(dialog,b"_Cancel\0".as_ptr().cast(),-6);
    if rows.is_empty(){
        pack(area,label(b"No supported sign-in browser found. Install Firefox (native, Snap or Flatpak).\0".as_ptr().cast()),0,0,10);
        pack(area,chooser,0,0,0);
    }else{
        pack(area,label(b"Choose an installed sign-in browser.\0".as_ptr().cast()),0,0,10);
        pack(area,chooser,0,0,6);
        for (name,_) in &rows {append(chooser,CString::new(name.as_str()).map_err(|_|())?.as_ptr());}
        set_active(chooser,0);
        button(dialog,b"_Select\0".as_ptr().cast(),-5);
    }
    show_all(dialog);
    let response=run(dialog);
    let selected=if response==-5 {
        rows.get(active(chooser) as usize).map(|(_,id)|Some(id.clone())).ok_or(())
    }else{Ok(None)};
    destroy(dialog);selected
}

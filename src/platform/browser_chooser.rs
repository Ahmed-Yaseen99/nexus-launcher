//! Native GTK application chooser, isolated from the Slint event loop. It selects
//! GAppInfo only; it NEVER launches the chosen application or opens an auth URL.
use std::{ffi::{CStr,c_char,c_void},io::{self,Read},process::{Child,Command,Stdio}};
use serde_json::{json,Value};

pub(crate) struct Chooser {child:Child}
pub(crate) struct Choice {pub executable:String,pub flatpak:Option<String>,pub desktop:Option<String>}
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
    pub(crate) fn poll(&mut self)->Option<Result<Option<Choice>,&'static str>> {
        let status=match self.child.try_wait(){Ok(Some(s))=>s,Ok(None)=>return None,Err(_)=>return Some(Err("The native browser chooser could not be observed."))};
        Some((||{
            if !status.success(){return Err("The native application chooser is unavailable on this desktop.");}
            let mut raw=Vec::new();self.child.stdout.take().ok_or("The native chooser returned no result.")?
                .take(16385).read_to_end(&mut raw).map_err(|_|"The native chooser result could not be read.")?;
            if raw.len()>16384{return Err("The native chooser returned an invalid result.");}
            let reply:Value=serde_json::from_slice(&raw).map_err(|_|"The native chooser returned an invalid result.")?;
            if reply["cancelled"]==true{return Ok(None);}
            let executable=reply["executable"].as_str().filter(|s|!s.is_empty()&&s.len()<=1024&&!s.chars().any(char::is_control))
                .ok_or("The selected application has no supported executable identity.")?;
            let flatpak=reply["flatpak"].as_str().filter(|s|!s.is_empty()&&s.len()<=256&&!s.chars().any(char::is_control)).map(str::to_owned);
            let desktop=reply["desktop"].as_str().filter(|s|s.starts_with('/')&&s.len()<=4096&&!s.chars().any(char::is_control)).map(str::to_owned);
            if flatpak.is_some()&&desktop.is_none(){return Err("The selected Flatpak application has no desktop identity.");}
            Ok(Some(Choice{executable:executable.to_owned(),flatpak,desktop}))
        })())
    }
}
impl Drop for Chooser {
    fn drop(&mut self){if self.child.try_wait().ok().flatten().is_none(){let _=self.child.kill();}let _=self.child.wait();}
}

pub(crate) fn entry()->i32 {
    match unsafe{native()} {
        Ok(Some(choice))=>{println!("{}",json!({"executable":choice.executable,"flatpak":choice.flatpak,"desktop":choice.desktop}));0},
        Ok(None)=>{println!("{}",json!({"cancelled":true}));0},
        Err(())=>{println!("{}",json!({"error":"native-chooser-unavailable"}));2},
    }
}

// GTK is optional and dynamically loaded from the installed system. Keeping it
// in a separate process avoids mixing GTK and Slint event loops or bundling GTK.
unsafe fn native()->Result<Option<Choice>,()> {
    // GTK registers GLib types/callbacks: retain it until this helper exits.
    let lib=std::mem::ManuallyDrop::new(libloading::Library::new("libgtk-3.so.0").map_err(|_|())?);
    macro_rules! symbol {($name:literal,$ty:ty)=>{*lib.get::<$ty>(concat!($name,"\0").as_bytes()).map_err(|_|())?};}
    let init=symbol!("gtk_init_check",unsafe extern "C" fn(*mut i32,*mut *mut *mut c_char)->i32);
    let create=symbol!("gtk_dialog_new",unsafe extern "C" fn()->*mut c_void);
    let create_chooser=symbol!("gtk_app_chooser_widget_new",unsafe extern "C" fn(*const c_char)->*mut c_void);
    let title=symbol!("gtk_window_set_title",unsafe extern "C" fn(*mut c_void,*const c_char));
    let modal=symbol!("gtk_window_set_modal",unsafe extern "C" fn(*mut c_void,i32));
    let size=symbol!("gtk_window_set_default_size",unsafe extern "C" fn(*mut c_void,i32,i32));
    let content=symbol!("gtk_dialog_get_content_area",unsafe extern "C" fn(*mut c_void)->*mut c_void);
    let pack=symbol!("gtk_box_pack_start",unsafe extern "C" fn(*mut c_void,*mut c_void,i32,i32,u32));
    let label=symbol!("gtk_label_new",unsafe extern "C" fn(*const c_char)->*mut c_void);
    let button=symbol!("gtk_dialog_add_button",unsafe extern "C" fn(*mut c_void,*const c_char,i32)->*mut c_void);
    let show_default=symbol!("gtk_app_chooser_widget_set_show_default",unsafe extern "C" fn(*mut c_void,i32));
    let show_all=symbol!("gtk_widget_show_all",unsafe extern "C" fn(*mut c_void));
    let run=symbol!("gtk_dialog_run",unsafe extern "C" fn(*mut c_void)->i32);
    let info=symbol!("gtk_app_chooser_get_app_info",unsafe extern "C" fn(*mut c_void)->*mut c_void);
    let exe=symbol!("g_app_info_get_executable",unsafe extern "C" fn(*mut c_void)->*const c_char);
    let desktop_type=symbol!("g_desktop_app_info_get_type",unsafe extern "C" fn()->usize);
    let is_type=symbol!("g_type_check_instance_is_a",unsafe extern "C" fn(*mut c_void,usize)->i32);
    let get_string=symbol!("g_desktop_app_info_get_string",unsafe extern "C" fn(*mut c_void,*const c_char)->*mut c_char);
    let get_file=symbol!("g_desktop_app_info_get_filename",unsafe extern "C" fn(*mut c_void)->*const c_char);
    let free=symbol!("g_free",unsafe extern "C" fn(*mut c_void));
    let find_program=symbol!("g_find_program_in_path",unsafe extern "C" fn(*const c_char)->*mut c_char);
    let unref=symbol!("g_object_unref",unsafe extern "C" fn(*mut c_void));
    let destroy=symbol!("gtk_widget_destroy",unsafe extern "C" fn(*mut c_void));
    if init(std::ptr::null_mut(),std::ptr::null_mut())==0{return Err(());}
    let dialog=create();
    if dialog.is_null(){return Err(());}
    title(dialog,b"Choose sign-in browser\0".as_ptr().cast());modal(dialog,1);size(dialog,560,500);
    // Use the system's actual app-chooser widget, but not AppChooserDialog's
    // automatic set-as-last-used response handler. Selection must change only
    // our profile preference, never the user's system application associations.
    let chooser=create_chooser(b"x-scheme-handler/https\0".as_ptr().cast());
    if chooser.is_null(){destroy(dialog);return Err(());}
    let area=content(dialog);
    pack(area,label(b"Choose an installed browser. Unsupported choices will not be replaced.\0".as_ptr().cast()),0,0,10);
    pack(area,chooser,1,1,0);show_default(chooser,1);
    button(dialog,b"_Cancel\0".as_ptr().cast(),-6);button(dialog,b"_Select\0".as_ptr().cast(),-5);
    show_all(dialog);
    let response=run(dialog);
    let selected=if response==-5 {
        let app=info(chooser);
        if app.is_null(){Err(())}else{
            let raw=exe(app);
            let value=if raw.is_null(){Err(())}else{
                let resolved=find_program(raw);
                let value=if resolved.is_null(){CStr::from_ptr(raw)}else{CStr::from_ptr(resolved)}
                    .to_str().ok().filter(|s|s.len()<=1024).map(str::to_owned).ok_or(());
                if !resolved.is_null(){free(resolved.cast());}value
            };
            let mut flatpak=None;let mut desktop=None;
            if is_type(app,desktop_type())!=0 {
                let raw=get_string(app,b"X-Flatpak\0".as_ptr().cast());
                if !raw.is_null(){flatpak=CStr::from_ptr(raw).to_str().ok().filter(|s|s.len()<=256).map(str::to_owned);free(raw.cast());}
                let file=get_file(app);
                if !file.is_null(){desktop=CStr::from_ptr(file).to_str().ok().filter(|s|s.len()<=4096).map(str::to_owned);}
            }
            unref(app);value.map(|executable|Some(Choice{executable,flatpak,desktop}))
        }
    }else{Ok(None)};
    destroy(dialog);selected
}

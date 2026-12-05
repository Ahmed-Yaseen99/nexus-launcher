//! A controller click must be acknowledged by the actual owning Slint control.
//! Coordinates alone cannot authorize an intent through a clipped/covered item.
use std::cell::Cell;
use slint::ComponentHandle;
thread_local!{static OWNER:Cell<Option<(i32,Option<i32>)>>=const{Cell::new(None)};}
struct Guard(Option<(i32,Option<i32>)>);
impl Drop for Guard{fn drop(&mut self){OWNER.with(|s|s.set(self.0));}}
pub(crate) fn focus_requested(id:i32)->bool{OWNER.with(|s|{if let Some((expected,_))=s.get(){s.set(Some((expected,Some(id))));id==expected}else{true}})}
pub(crate) fn intent_allowed()->bool{OWNER.with(|s|s.get().is_none_or(|(expected,actual)|actual==Some(expected)))}
pub(crate) fn activate(ui:&crate::generated::App,id:i32,rect:crate::input::Rect){
 use slint::platform::{WindowEvent,PointerEventButton};let _guard=Guard(OWNER.with(|s|s.replace(Some((id,None)))));let position=slint::LogicalPosition::new((rect.left+rect.right)/2.,(rect.top+rect.bottom)/2.);
 for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left},WindowEvent::PointerExited]{if ui.window().dispatch_event_with_result(event).is_err(){break;}}
}

//! Translate only compositor-delivered keys for the focused overlay composer.
use slint::{platform::Key, SharedString};
use std::{ffi::CString, ptr};
use xkb::{xkb_compose_status as Compose, xkb_state_component};
use xkbcommon_dl as xkb;
const EFFECTIVE: xkb_state_component = xkb_state_component::XKB_STATE_MODS_EFFECTIVE;

pub(super) enum Press {
    Text(SharedString),
    Escape,
}

pub(super) struct Keyboard {
    lib: &'static xkb::XkbCommon,
    state: *mut xkb::xkb_state,
    compose: Option<(&'static xkb::XkbCommonCompose, *mut xkb::xkb_compose_state)>,
}

impl Keyboard {
    // Wayland sends a bounded, NUL-terminated XKB v1 keymap in an fd.
    pub(super) fn new(bytes: Vec<u8>) -> Option<Self> {
        let bytes = CString::from_vec_with_nul(bytes).ok()?;
        let lib = xkb::xkbcommon_option()?;
        // SAFETY: all native handles are allocated and released here, on the
        // same thread. The keymap parser consumes the borrowed C string now.
        unsafe {
            let ctx = (lib.xkb_context_new)(xkb::xkb_context_flags::XKB_CONTEXT_NO_FLAGS);
            if ctx.is_null() {
                return None;
            }
            let map = (lib.xkb_keymap_new_from_string)(
                ctx,
                bytes.as_ptr(),
                xkb::xkb_keymap_format::XKB_KEYMAP_FORMAT_TEXT_V1,
                xkb::xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            );
            let state = if map.is_null() {
                ptr::null_mut()
            } else {
                let state = (lib.xkb_state_new)(map);
                (lib.xkb_keymap_unref)(map);
                state
            };
            let compose = if state.is_null() {
                None
            } else {
                Self::compose(ctx)
            };
            (lib.xkb_context_unref)(ctx);
            (!state.is_null()).then(|| Self {
                lib,
                state,
                compose,
            })
        }
    }
    unsafe fn compose(
        ctx: *mut xkb::xkb_context,
    ) -> Option<(&'static xkb::XkbCommonCompose, *mut xkb::xkb_compose_state)> {
        let lib = xkb::xkbcommon_compose_option()?;
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .find_map(|name| {
                std::env::var(name)
                    .ok()
                    .filter(|s| !s.is_empty())
                    .and_then(|s| CString::new(s).ok())
            })
            .unwrap_or_else(|| c"C.UTF-8".into());
        let table = (lib.xkb_compose_table_new_from_locale)(
            ctx,
            locale.as_ptr(),
            xkb::xkb_compose_compile_flags::XKB_COMPOSE_COMPILE_NO_FLAGS,
        );
        if table.is_null() {
            return None;
        }
        let state = (lib.xkb_compose_state_new)(
            table,
            xkb::xkb_compose_state_flags::XKB_COMPOSE_STATE_NO_FLAGS,
        );
        (lib.xkb_compose_table_unref)(table);
        (!state.is_null()).then_some((lib, state))
    }
    pub(super) fn modifiers(&self, down: u32, latched: u32, locked: u32, group: u32) {
        // SAFETY: live owned state; masks and effective group come from the compositor.
        unsafe {
            (self.lib.xkb_state_update_mask)(self.state, down, latched, locked, 0, 0, group);
        }
    }
    pub(super) fn reset(&self) {
        if let Some((lib, state)) = self.compose {
            // SAFETY: state belongs to self and is used only on this thread.
            unsafe {
                (lib.xkb_compose_state_reset)(state);
            }
        }
    }
    pub(super) fn press(&self, evdev: u32) -> Option<Press> {
        use xkb::keysyms as sym;
        let key = evdev.checked_add(8)?;
        // SAFETY: state belongs to self; the compose output buffer has the advertised size.
        unsafe {
            let sym = (self.lib.xkb_state_key_get_one_sym)(self.state, key);
            if sym == sym::Escape {
                self.reset();
                return Some(Press::Escape);
            }
            if (self.lib.xkb_state_mod_name_is_active)(self.state, c"Control".as_ptr(), EFFECTIVE)
                > 0
                || (self.lib.xkb_state_mod_name_is_active)(self.state, c"Mod4".as_ptr(), EFFECTIVE)
                    > 0
                || (self.lib.xkb_state_mod_name_is_active)(self.state, c"Mod1".as_ptr(), EFFECTIVE)
                    > 0
            {
                return None;
            }
            if let Some((lib, state)) = self.compose {
                (lib.xkb_compose_state_feed)(state, sym);
                match (lib.xkb_compose_state_get_status)(state) {
                    Compose::XKB_COMPOSE_COMPOSING => return None,
                    Compose::XKB_COMPOSE_CANCELLED => {
                        self.reset();
                        return None;
                    }
                    Compose::XKB_COMPOSE_COMPOSED => {
                        let mut buf = [0u8; 64];
                        let n = (lib.xkb_compose_state_get_utf8)(
                            state,
                            buf.as_mut_ptr().cast(),
                            buf.len(),
                        );
                        self.reset();
                        return (n > 0 && (n as usize) < buf.len())
                            .then(|| {
                                let text = std::str::from_utf8(&buf[..n as usize]).ok()?;
                                (!text.chars().any(char::is_control))
                                    .then(|| Press::Text(text.into()))
                            })
                            .flatten();
                    }
                    _ => {}
                }
            }
            let special = match sym {
                sym::BackSpace => Some(Key::Backspace),
                sym::Delete | sym::KP_Delete => Some(Key::Delete),
                sym::Return | sym::KP_Enter => Some(Key::Return),
                sym::Left | sym::KP_Left => Some(Key::LeftArrow),
                sym::Right | sym::KP_Right => Some(Key::RightArrow),
                sym::Home | sym::KP_Home => Some(Key::Home),
                sym::End | sym::KP_End => Some(Key::End),
                _ => None,
            };
            if let Some(k) = special {
                return Some(Press::Text(k.into()));
            }
            char::from_u32((self.lib.xkb_state_key_get_utf32)(self.state, key))
                .filter(|c| !c.is_control())
                .map(|c| Press::Text(c.to_string().into()))
        }
    }
}
impl Drop for Keyboard {
    fn drop(&mut self) {
        // SAFETY: exactly one release for each constructor-owned handle.
        unsafe {
            if let Some((lib, state)) = self.compose {
                (lib.xkb_compose_state_unref)(state);
            }
            if !self.state.is_null() {
                (self.lib.xkb_state_unref)(self.state);
            }
        }
    }
}

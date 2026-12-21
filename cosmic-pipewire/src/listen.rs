// SPDX-License-Identifier: MPL-2.0

//! WMDE: listening to an input: a loopback from a source to a sink, as "Listen to this
//! device" does in Windows. The module lives in the context of this process, so it goes away
//! with the process, however that ends.
//!
//! pipewire-rs has no wrapper for modules, so this one is made of raw calls. They hold because:
//!
//! - **Ownership.** The context owns the module; [`Listen`] has a pointer to it and clears it
//!   on the module's own `destroy` event. The module is destroyed once, by whoever comes first.
//! - **Thread.** The context, the module, its callback and `Listen` stay on the thread of the
//!   PipeWire loop. A raw pointer makes `Listen` neither `Send` nor `Sync`, so the compiler
//!   keeps it there.
//! - **Order.** `Listen` is dropped before the context. Were it not, the context would destroy
//!   its modules itself, `destroy` would clear the pointer, and `Drop` would leave it alone.

use pipewire::context::Context;
use pipewire::sys;
use std::cell::Cell;
use std::ffi::{CString, c_void};
use std::fmt::Write;
use std::ptr::{self, NonNull};

const MODULE: &std::ffi::CStr = c"libpipewire-module-loopback";

/// Property of both streams of a loopback, by which they are kept out of the application
/// streams.
pub const LISTEN_PROP: &str = "wmde.listen";

/// A running loopback; it stops when dropped. The pointer is a box: the module keeps
/// pointers into it, which moving a `Box` would invalidate.
pub struct Listen(NonNull<Module>);

struct Module {
    /// Null once the module is gone. It also destroys itself: when its connection breaks or
    /// one of its streams fails.
    module: Cell<*mut sys::pw_impl_module>,
    hook: Cell<libspa_sys::spa_hook>,
    events: sys::pw_impl_module_events,
    source: String,
}

impl Listen {
    /// Plays the source node named `source` on the sink node named `sink`, or on whatever
    /// is the default sink. Neither has to be there yet.
    pub fn start(context: &Context, source: &str, sink: Option<&str>) -> Option<Self> {
        let args = CString::new(arguments(source, sink)).ok()?;

        // SAFETY: the context is valid, the strings outlive the call, and the module copies
        // them. Null properties are allowed.
        let module = unsafe {
            sys::pw_context_load_module(
                context.as_raw_ptr(),
                MODULE.as_ptr(),
                args.as_ptr(),
                ptr::null_mut(),
            )
        };
        if module.is_null() {
            return None;
        }

        let this = NonNull::from(Box::leak(Box::new(Module {
            module: Cell::new(module),
            // SAFETY: an unused spa_hook is all zeroes.
            hook: Cell::new(unsafe { std::mem::zeroed() }),
            events: sys::pw_impl_module_events {
                version: sys::PW_VERSION_IMPL_MODULE_EVENTS,
                destroy: Some(on_destroy),
                free: None,
                initialized: None,
                registered: None,
            },
            source: source.to_owned(),
        })));

        // SAFETY: the hook, the events and the data stay in place and outlive the module: they
        // are freed only in `Drop`, once the module is destroyed there or has destroyed itself
        // and cleared its listeners.
        unsafe {
            sys::pw_impl_module_add_listener(
                module,
                this.as_ref().hook.as_ptr(),
                &raw const (*this.as_ptr()).events,
                this.as_ptr().cast::<c_void>(),
            );
        }

        Some(Self(this))
    }
}

impl Drop for Listen {
    fn drop(&mut self) {
        // SAFETY: the pointer comes from a box and is freed only here. A module pointer that is
        // not null has not been destroyed yet.
        unsafe {
            let module = self.0.as_ref().module.replace(ptr::null_mut());
            if !module.is_null() {
                sys::pw_impl_module_destroy(module);
            }
            drop(Box::from_raw(self.0.as_ptr()));
        }
    }
}

unsafe extern "C" fn on_destroy(data: *mut c_void) {
    // SAFETY: `data` is the `Module` given to `pw_impl_module_add_listener`.
    let this = unsafe { &*data.cast::<Module>() };
    if !this.module.replace(ptr::null_mut()).is_null() {
        tracing::warn!(
            source = this.source,
            "listening to the input stopped by itself"
        );
    }
}

/// Arguments of the module.
///
/// `node.dont-fallback` and `node.linger` keep a stream whose device is gone waiting for that
/// device. Without them the session manager moves it to another one, and unplugging the
/// microphone listened to would put the default microphone on the speakers.
fn arguments(source: &str, sink: Option<&str>) -> String {
    const WAIT: &str = "node.dont-fallback = true node.linger = true";
    const COMMON: &str = "wmde.listen = true state.restore-props = false \
                          state.restore-target = false";

    let source = quoted(source);
    let sink = sink.map_or_else(String::new, |sink| {
        format!("target.object = {} {WAIT}", quoted(sink))
    });
    format!(
        "{{ audio.position = [ FL FR ] \
         capture.props = {{ node.name = \"wmde-listen-in\" target.object = {source} {WAIT} {COMMON} }} \
         playback.props = {{ node.name = \"wmde-listen-out\" {sink} {COMMON} }} }}"
    )
}

/// A string of the arguments, which are JSON with the punctuation left optional.
fn quoted(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for c in value.chars() {
        match c {
            '"' | '\\' => {
                quoted.push('\\');
                quoted.push(c);
            }
            c if c.is_control() => {
                _ = write!(quoted, "\\u{:04x}", u32::from(c));
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_break_out_of_their_string() {
        assert_eq!(quoted("alsa_input.usb-X.mono"), "\"alsa_input.usb-X.mono\"");
        assert_eq!(quoted("a\" } b\\"), "\"a\\\" } b\\\\\"");
        assert_eq!(quoted("a\nb"), "\"a\\u000ab\"");
    }

    #[test]
    fn only_a_chosen_sink_is_a_target() {
        let default = arguments("mic", None);
        assert_eq!(default.matches("target.object").count(), 1);
        assert_eq!(default.matches("node.dont-fallback = true").count(), 1);

        let chosen = arguments("mic", Some("dock"));
        assert!(chosen.contains("target.object = \"dock\" node.dont-fallback = true"));
        assert_eq!(chosen.matches("wmde.listen = true").count(), 2);
    }
}

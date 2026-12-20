//! Timers for the parts of the window that need to redraw as time passes.

use std::time::Duration;

use leptos::__reexports::send_wrapper::SendWrapper;
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

use super::Ctx;
use crate::ops::document_visible;

pub(super) fn visibility(c: Ctx) -> RwSignal<bool> {
    let visible = RwSignal::new(document_visible());
    on_visibility(move |shown| {
        if shown {
            c.typing.expire(js_sys::Date::now());
        }
        if visible.get_untracked() != shown {
            visible.set(shown);
        }
    });
    visible
}

/// Calls `changed` with whether the window is shown each time it is hidden or shown again, while
/// the owner lives.
pub(super) fn on_visibility(changed: impl Fn(bool) + 'static) {
    let doc = document();
    let changed = Closure::<dyn Fn()>::new(move || changed(document_visible()));
    if doc
        .add_event_listener_with_callback("visibilitychange", changed.as_ref().unchecked_ref())
        .is_ok()
    {
        let listener = SendWrapper::new((doc, changed));
        on_cleanup(move || {
            let (doc, changed) = listener.take();
            let _ = doc.remove_event_listener_with_callback("visibilitychange", changed.as_ref().unchecked_ref());
        });
    }
}

/// Updates immediately when enabled and cancels the interval when disabled or disposed.
pub(super) fn visual_interval(enabled: impl Fn() -> bool + 'static, every: Duration, tick: impl Fn() + Copy + 'static) {
    Effect::new(move |_| {
        if enabled() {
            untrack(tick);
            if let Ok(timer) = set_interval_with_handle(
                move || {
                    if document_visible() {
                        tick();
                    }
                },
                every,
            ) {
                on_cleanup(move || timer.clear());
            }
        }
    });
}

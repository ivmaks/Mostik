//! The row under the pointer, lit by the styles through `data-hover` in place of `:hover`. A mouse
//! at rest still moves a pixel to and fro now and then (its sensor, the compositor), and with the
//! pointer on the edge between two rows each such move lit the other one, the light jumping to and
//! fro. Here the row lit keeps the light until the pointer is [`GIVE`] past its edge: so little that
//! the row lit is the one a click goes to but for that.

use std::cell::RefCell;

use leptos::ev;
use wasm_bindgen::JsCast;

/// The rows lit under the pointer: messages, and chats in the sidebar and the list of DMs.
const ROWS: &str = ".msg, .sb-row, .dm-row";
/// The attribute of the row lit.
const MARK: &str = "data-hover";
/// How far past the edge of the row lit, in CSS pixels, the pointer goes before the light leaves it.
const GIVE: f64 = 2.0;

thread_local! {
    static LIT: RefCell<Option<web_sys::Element>> = const { RefCell::new(None) };
}

/// Lights the rows under the pointer while the app is up.
pub(crate) fn follow_pointer() {
    super::scoped_window_listener(ev::mousemove, |e| follow(&e));
    // Also when what is under a pointer at rest changes (a scroll, rows come): WebKit tells it so.
    super::scoped_window_listener(ev::mouseover, |e| follow(&e));
    // Out of the window.
    super::scoped_window_listener(ev::mouseout, |e| {
        if e.related_target().is_none() {
            light(None);
        }
    });
}

fn follow(e: &web_sys::MouseEvent) {
    let target = e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok());
    let row = target.as_ref().and_then(|t| t.closest(ROWS).ok().flatten());
    let at = (f64::from(e.client_x()), f64::from(e.client_y()));
    let lit = LIT.with(|lit| lit.borrow().clone());
    if let Some(lit) = lit.filter(|l| l.is_connected()) {
        if row.as_ref().is_some_and(|r| r.is_same_node(Some(&lit))) {
            // Its view may have put its attributes anew.
            if !lit.has_attribute(MARK) {
                let _ = lit.set_attribute(MARK, "");
            }
            return;
        }
        // A row next to it, or what is around the rows (the list, a gap): the one lit keeps the light
        // near its edge. Not for a row or anything else over it (the search, a menu, a dialog).
        let around = match &row {
            Some(row) => lit.parent_element().is_some_and(|list| list.contains(Some(row))),
            None => target.as_ref().is_some_and(|t| t.contains(Some(&lit))),
        };
        let r = lit.get_bounding_client_rect();
        if around && holds((r.left(), r.top(), r.right(), r.bottom()), at) {
            return;
        }
    }
    light(row);
}

/// Whether the pointer at `at` is near enough to a row within `rect` (left, top, right, bottom) for
/// it to keep the light.
fn holds(rect: (f64, f64, f64, f64), at: (f64, f64)) -> bool {
    let (left, top, right, bottom) = rect;
    (left - GIVE..=right + GIVE).contains(&at.0) && (top - GIVE..=bottom + GIVE).contains(&at.1)
}

/// Moves the light to `row`, or puts it out.
fn light(row: Option<web_sys::Element>) {
    LIT.with(|lit| {
        let mut lit = lit.borrow_mut();
        if let Some(old) = lit.take() {
            let _ = old.remove_attribute(MARK);
        }
        if let Some(row) = &row {
            let _ = row.set_attribute(MARK, "");
        }
        *lit = row;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_row_lit_keeps_the_light_near_its_edge() {
        // A row from 100 to 300 across, 50 to 80 down.
        let row = (100.0, 50.0, 300.0, 80.0);
        // Within it, and a pixel or two past its edge, as a mouse at rest moves.
        assert!(holds(row, (200.0, 60.0)));
        assert!(holds(row, (200.0, 81.0)));
        assert!(holds(row, (200.0, 82.0)));
        assert!(holds(row, (99.0, 49.0)));
        // Further: the light goes.
        assert!(!holds(row, (200.0, 83.0)));
        assert!(!holds(row, (200.0, 47.0)));
        assert!(!holds(row, (97.0, 60.0)));
    }
}

//! The line "New" of a feed or a thread and the bar that leads to it, as in Slack.

use leptos::html;
use leptos::prelude::*;
use mostik_core::*;

use crate::i18n::tr;
use crate::icons::{I, Icon};
use crate::ops::{self, First, Mark, Part};

use super::state::ctx;

type FeedKey = (ChatId, Option<Timestamp>);

/// What is new in a list of messages: where it starts and how the bar over the list stands.
#[derive(Clone, Copy)]
pub(super) struct NewMessages {
    feed: Memo<Option<FeedKey>>,
    mark: Memo<Option<Mark>>,
    first: Memo<Option<First>>,
    /// The first new message, once it is among those the list shows.
    pub(super) line: Memo<Option<Timestamp>>,
    /// The list has scrolled or changed: the bar looks where the line is.
    pub(super) moved: Trigger,
}

impl NewMessages {
    /// Of the list of `feed` that shows `messages`, `part` of it being loaded.
    pub(super) fn new(
        feed: Memo<Option<FeedKey>>,
        messages: Memo<Vec<Message>>,
        part: impl Fn(&FeedKey) -> Part + Send + Sync + 'static,
    ) -> Self {
        let c = ctx();
        let mark = Memo::new(move |_| feed.with(|f| f.as_ref().and_then(|f| ops::new_mark(c, f))));
        let first = Memo::new(move |_| {
            let mark = mark.get()?;
            let part = feed.with(|f| f.as_ref().map(&part))?;
            let me = c.snap.with(|s| s.me.clone());
            Some(messages.with(|list| ops::first_new(list, &me, mark, part)))
        });
        NewMessages {
            feed,
            mark,
            first,
            line: Memo::new(move |_| first.get().and_then(First::ts)),
            moved: Trigger::new(),
        }
    }
}

/// The line before the first new message. It takes no room: the messages stay in place as it goes.
#[component]
pub(super) fn NewLine() -> impl IntoView {
    view! { <div class="new-line"><span>{tr().new_label}</span></div> }
}

/// Where the line is from what the list shows.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Above,
    In,
    Below,
}

/// "5 new messages" over the list `list` while the line is out of its view and the user has not seen it:
/// a click leads there. A line seen goes once it is scrolled past. Not while `off`.
#[component]
pub(super) fn NewBar(new: NewMessages, list: NodeRef<html::Div>, #[prop(into)] off: Signal<bool>) -> impl IntoView {
    let c = ctx();
    let side = RwSignal::new(None::<Side>);
    // The line the user has had in view: its feed and the last message read before it.
    let seen = StoredValue::new(None::<(FeedKey, u64)>);
    let look = move || {
        let now = || {
            let el = list.try_get_untracked().flatten()?;
            let feed = new.feed.try_get_untracked().flatten()?;
            let mark = new.mark.try_get_untracked().flatten()?;
            if el.client_height() == 0 {
                return None;
            }
            let side = match new.first.try_get_untracked().flatten()? {
                First::Gone => return None,
                First::At(_) => {
                    let line = el.query_selector(".new-line").ok()??;
                    let at = line.get_bounding_client_rect().top() - el.get_bounding_client_rect().top();
                    if at < 0.0 {
                        Side::Above
                    } else if at < f64::from(el.client_height()) {
                        Side::In
                    } else {
                        Side::Below
                    }
                }
                // Not loaded: after the messages shown, or before them.
                First::Away if super::feed::top_row(&el)?.0 <= mark.ts => Side::Below,
                First::Away => Side::Above,
            };
            let id = (feed, mark.seq);
            // In a window without the focus nothing is seen: it may be behind another one.
            if side == Side::In && ops::in_sight() {
                seen.set_value(Some(id.clone()));
            }
            if seen.with_value(|s| s.as_ref() != Some(&id)) {
                return Some(side);
            }
            if side == Side::Above && mark.read {
                ops::forget_new(c, &id.0);
            }
            None
        };
        let now = now();
        if side.try_get_untracked().is_some_and(|was| was != now) {
            side.set(now);
        }
    };
    Effect::new(move |_| {
        new.moved.track();
        new.mark.track();
        new.first.track();
        // A frame later than the list puts itself in place: till then the line may be in a view the
        // user never gets.
        request_animation_frame(move || request_animation_frame(look));
    });
    let shown = Memo::new(move |_| side.get().filter(|s| *s != Side::In && !off.get()));
    let feed = move || new.feed.get_untracked();
    view! {
        {move || shown.get().map(|side| view! {
            <div class="new-bar" class:below={side == Side::Below}>
                <button on:click=move |_| if let Some(feed) = feed() { ops::jump_to_new(c, feed) }>
                    <Icon icon=if side == Side::Below { I::ArrowDown } else { I::ArrowUp } size=16/>
                    <span>{move || tr().new_messages(new.mark.get().map_or(0, |m| m.count))}</span>
                </button>
                <button class="new-bar-close" title=tr().mark_as_read
                    on:click=move |_| if let Some(feed) = feed() { ops::dismiss_new(c, &feed) }>
                    <Icon icon=I::X size=14/>
                </button>
            </div>
        })}
    }
}

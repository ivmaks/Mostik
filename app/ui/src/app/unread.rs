//! The line "New" of a feed or a thread and the bar that leads to it, and the bars of the sidebar that
//! lead to unread chats out of its view, as in Slack.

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
    messages: Memo<Vec<Message>>,
    /// The part of the feed loaded. Not all it goes by tells of a change: read as it is needed.
    part: Callback<FeedKey, Part>,
    mark: Memo<Option<Mark>>,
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
        let part = Callback::new(move |feed| part(&feed));
        let line = Memo::new(move |_| {
            let (mark, part) = (mark.get()?, part.run(feed.get()?));
            let me = c.snap.with(|s| s.me.clone());
            messages.with(|list| ops::first_new(list, &me, mark, part)).ts()
        });
        NewMessages {
            feed,
            messages,
            part,
            mark,
            line,
            moved: Trigger::new(),
        }
    }
}

/// The line before the first new message. It takes no room: the messages stay in place as it goes.
/// `fading`: what it marks is read and the line has been in view, so it goes.
#[component]
pub(super) fn NewLine(fading: Memo<bool>) -> impl IntoView {
    view! { <div class="new-line" class:fading=move || fading.get()><span>{tr().new_label}</span></div> }
}

/// Where the first message to go to is from what the list shows.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Above,
    In,
    Below,
}

/// What the user has seen of a feed: all up to a message, as far as the list had it.
#[derive(Clone, PartialEq)]
struct Seen {
    feed: FeedKey,
    /// The mark whose line they have had in view, by its last message read; `None` with nothing new.
    mark: Option<u64>,
    /// The number and the time of the newest message then.
    newest: (u64, Timestamp),
}

/// How many threads [`SEEN`] keeps: the one seen longest ago goes first.
const SEEN_KEPT: usize = 50;

thread_local! {
    /// What the user has seen of the threads they do not follow, the latest last: nothing else tells what
    /// came in one while they were elsewhere.
    static SEEN: std::cell::RefCell<Vec<Seen>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Keeps `seen` of a thread not followed for coming back to it.
fn keep_seen(seen: &Seen) {
    SEEN.with_borrow_mut(|all| {
        all.retain(|s| s.feed != seen.feed);
        if all.len() >= SEEN_KEPT {
            all.remove(0);
        }
        all.push(seen.clone());
    });
}

/// What the user had seen of the thread `feed` ([`keep_seen`]).
fn seen_before(feed: &FeedKey) -> Option<Seen> {
    SEEN.with_borrow(|all| all.iter().find(|s| s.feed == *feed).cloned())
}

/// Where the bar of `feed` with `mark` leads: to the first new message till the user has had it in view,
/// then to the first of those that came after that. `list` is `part` of the feed.
fn aim(
    feed: &FeedKey,
    mark: Option<Mark>,
    seen: Option<&Seen>,
    list: &[Message],
    me: &UserId,
    part: Part,
) -> Option<Mark> {
    let seen = seen.filter(|s| s.feed == *feed);
    let others = |from: u64, to: u64| {
        let count = list
            .iter()
            .filter(|m| m.seq_no > from && m.seq_no <= to && m.author != *me);
        count.count() as u32
    };
    let left = |s: &Seen| {
        let loaded = others(s.newest.0, u64::MAX);
        // All of them are there to count; else those new but for the ones seen, as far as known.
        let whole = part.latest && part.start <= s.newest.1;
        let known = mark
            .filter(|_| !whole)
            .map_or(0, |mark| mark.count.saturating_sub(others(mark.seq, s.newest.0)));
        loaded.max(known)
    };
    let after = |s: &Seen| Mark {
        seq: s.newest.0,
        ts: s.newest.1,
        count: left(s),
        read: false,
        upto: 0,
        seen: false,
    };
    match mark {
        Some(mark) => Some(
            seen.filter(|s| s.mark == Some(mark.seq) && s.newest.0 > mark.seq)
                .map_or(mark, after),
        ),
        None => seen.map(after),
    }
}

/// Over the list `list` while the first new message is out of its view and the user has not seen it: "5 new
/// messages" at the top when it is above, a round arrow in the corner when it is below. A click leads
/// there. A line seen goes once it is scrolled past. Not while `off`. While the list is yet to put itself in
/// place after a change (`placing`), nothing in its view is seen: it tells of its move then.
#[component]
pub(super) fn NewBar(
    new: NewMessages,
    list: NodeRef<html::Div>,
    #[prop(into)] off: Signal<bool>,
    #[prop(into)] placing: Signal<bool>,
) -> impl IntoView {
    let c = ctx();
    let lead = RwSignal::new(None::<(Side, Mark)>);
    let seen = StoredValue::new(None::<Seen>);
    let unfollowed = move |feed: &FeedKey| feed.1.is_some_and(|parent| !ops::follows_thread(c, &feed.0, parent));
    let newest = move || {
        new.messages
            .try_with_untracked(|list| list.iter().map(|m| (m.seq_no, m.ts)).max())
            .flatten()
    };
    let look = move || {
        // A look asked for before the change may come in the same frame, ahead of the list's own move.
        if placing.try_get_untracked() != Some(false) {
            return;
        }
        let now = || {
            let el = list.try_get_untracked().flatten()?;
            let feed = new.feed.try_get_untracked().flatten()?;
            let mark = new.mark.try_get_untracked().flatten();
            let part = untrack(|| new.part.run(feed.clone()));
            // On the way back to where the user is, with the pages up to there still to come (after a
            // reconnection), the list shows what they have not scrolled to.
            let away = feed.1.is_none() && ops::feed_spot(&feed.0).is_some_and(|(ts, _)| ts < part.start);
            // Till the latest page has come over this connection, the feed may miss what came between
            // its messages and a newer one pushed meanwhile: none of that is seen.
            let gap = feed.1.is_none() && c.live && !ops::history_loaded(&feed.0);
            // On the way to a message (from a notification, a search), the list shows what it passes by.
            let jumping = feed.1.is_none() && ops::jump_pending(&feed.0);
            if el.client_height() == 0 || away || gap || jumping {
                return None;
            }
            // Back in a thread not followed: what came since the user left it is new.
            let unfollowed = unfollowed(&feed);
            if unfollowed && seen.with_value(|s| s.as_ref().is_none_or(|s| s.feed != feed)) {
                seen.set_value(seen_before(&feed));
            }
            let me = c.snap.with_untracked(|s| s.me.clone());
            let at_end = part.latest && el.scroll_height() - el.scroll_top() - el.client_height() < 2;
            // Seen up to the message `upto` (the newest one with none), or further down before.
            let see = |upto: Option<(u64, Timestamp)>| {
                let Some(upto) = upto.or_else(newest) else { return };
                let mark = mark.map(|m| m.seq);
                seen.update_value(|s| {
                    let further = s
                        .as_ref()
                        .filter(|s| s.feed == feed && s.mark == mark)
                        .map(|s| s.newest);
                    *s = Some(Seen {
                        feed: feed.clone(),
                        mark,
                        newest: further.map_or(upto, |further| further.max(upto)),
                    });
                    if let Some(s) = s.as_ref().filter(|_| unfollowed) {
                        keep_seen(s);
                    }
                });
            };
            // What the user has got to: all at the bottom, else down to the last message in view.
            let reached = || {
                if at_end {
                    return newest();
                }
                let ts = super::feed::bottom_row(&el)?;
                new.messages
                    .with_untracked(|list| list.iter().filter(|m| m.ts <= ts).map(|m| (m.seq_no, m.ts)).max())
            };
            let to = seen.with_value(|s| {
                new.messages
                    .with_untracked(|list| aim(&feed, mark, s.as_ref(), list, &me, part))
            });
            let Some(to) = to else {
                // Opened with nothing new: what comes from now on is.
                if part.latest {
                    see(None);
                }
                return None;
            };
            let caught_up = mark.is_none_or(|mark| mark.seq != to.seq);
            let offset = |ts| super::feed::row_from(&el, ts);
            let side = match new.messages.with_untracked(|list| ops::first_new(list, &me, to, part)) {
                // Nothing has come since they caught up, though the latest messages may be loading.
                _ if caught_up && to.count == 0 => None,
                First::Gone => None,
                First::At(ts) => Some(match offset(ts)? {
                    at if at < 0.0 => Side::Above,
                    at if at < f64::from(el.client_height()) => Side::In,
                    _ => Side::Below,
                }),
                // Not loaded: after the messages shown, or before them. The message a thread is under shows
                // though those after it are not loaded: it does not tell.
                First::Away if super::feed::top_loaded(&el, part.start)?.0 <= to.ts => Some(Side::Below),
                First::Away => Some(Side::Above),
            };
            // In a window without the focus nothing is seen: it may be behind another one. Nor under the
            // details.
            if (side == Some(Side::In) || caught_up && at_end) && ops::in_view(c, &feed.0, feed.1) {
                see(reached());
                if mark.is_some_and(|mark| mark.read) {
                    ops::see_new(c, &feed);
                }
                return None;
            }
            let passed = || {
                let line = new.line.get_untracked().and_then(offset);
                line.is_some_and(|at| at < 0.0)
            };
            // Scrolled past: it has been in view, and goes as one in view does.
            if caught_up && mark.is_some_and(|mark| mark.read) && passed() {
                ops::see_new(c, &feed);
            }
            side.filter(|side| *side != Side::In).map(|side| (side, to))
        };
        // The line in view is seen down to the bottom of the view: what is below it comes next at once,
        // not after the next scroll.
        let before = seen.try_get_value().flatten();
        let mut now_at = now();
        if now_at.is_none() && seen.try_get_value().flatten() != before {
            now_at = now();
        }
        if lead.try_get_untracked().is_some_and(|was| was != now_at) {
            lead.set(now_at);
        }
    };
    // Back in front of the user, the window has what is in view seen: the line, and the way to what is below.
    super::scoped_window_listener(leptos::ev::focus, move |_| {
        request_animation_frame(look);
    });
    Effect::new(move |_| {
        new.moved.track();
        new.mark.track();
        new.messages.track();
        // A jump to a message has ended, maybe without moving the list (see `jump_pending` above).
        c.line_awaited.track();
        // A frame later than the list puts itself in place: till then the line may be in a view the
        // user never gets.
        request_animation_frame(move || request_animation_frame(look));
    });
    let shown = Memo::new(move |_| lead.get().map(|(side, _)| side).filter(|_| !off.get()));
    let count = move || lead.get().map_or(0, |(_, to)| to.count);
    let go = move |_| {
        if let (Some(feed), Some((_, to))) = (new.feed.get_untracked(), lead.get_untracked()) {
            ops::jump_to_new(c, feed, to);
        }
    };
    let dismiss = move |_| {
        let Some(feed) = new.feed.get_untracked() else { return };
        ops::dismiss_new(c, &feed);
        if let Some(newest) = newest() {
            let all = Seen {
                feed,
                mark: None,
                newest,
            };
            if unfollowed(&all.feed) {
                keep_seen(&all);
            }
            seen.set_value(Some(all));
        }
    };
    view! {
        {move || shown.get().map(|side| if side == Side::Below {
            view! {
                <button class="new-below" title=move || tr().new_messages(count()) on:click=go>
                    <Icon icon=I::ArrowDown size=20/>
                    <span class="badge">{count}</span>
                </button>
            }
            .into_any()
        } else {
            view! {
                <div class="new-bar">
                    <button on:click=go>
                        <Icon icon=I::ArrowUp size=16/>
                        <span>{move || tr().new_messages(count())}</span>
                    </button>
                    <button class="new-bar-close" title=tr().mark_as_read on:click=dismiss>
                        <Icon icon=I::X size=14/>
                    </button>
                </div>
            }
            .into_any()
        })}
    }
}

/// The unread chats of the sidebar `list` out of its view, by those of its rows: how far below the top of
/// the view the middle of each is, down the list, and whether it is for the user in particular (red).
/// The one to go to above the view and the one below it: the nearest of the red ones, if any.
fn out_of_view(rows: &[(f64, bool)], height: f64) -> [Option<usize>; 2] {
    let nearest = |mut beyond: Vec<usize>, above: bool| {
        if above {
            beyond.reverse();
        }
        let red = beyond.iter().copied().find(|&i| rows[i].1);
        red.or(beyond.first().copied())
    };
    let beyond = |out: &dyn Fn(f64) -> bool| (0..rows.len()).filter(|&i| out(rows[i].0)).collect();
    [
        nearest(beyond(&|at| at < 0.0), true),
        nearest(beyond(&|at| at > height), false),
    ]
}

/// "More unreads" at an edge of the sidebar `list`, whose rows are in `body` and which has `moved`, while
/// an unread chat is beyond it; red when one there is for the user: a direct message or a mention. A
/// click scrolls to the nearest one.
#[component]
pub(super) fn MoreUnreads(list: NodeRef<html::Div>, body: NodeRef<html::Div>, moved: Trigger) -> impl IntoView {
    let c = ctx();
    // Above and below: whether there is one, and red.
    let edges = RwSignal::new([None::<bool>; 2]);
    let targets = move || {
        let el = list.try_get_untracked().flatten()?;
        let height = f64::from(el.client_height());
        if height == 0.0 {
            return None;
        }
        let top = el.get_bounding_client_rect().top();
        // The chat the user is in needs no way to it.
        let nodes = el.query_selector_all(".sb-row.unread:not(.selected)").ok()?;
        let rows: Vec<_> = (0..nodes.length())
            .filter_map(|i| wasm_bindgen::JsCast::dyn_into::<web_sys::Element>(nodes.item(i)?).ok())
            .map(|row| {
                let r = row.get_bounding_client_rect();
                // Not "Threads", red with any new reply.
                let red = row.matches("[data-chat]:has(.badge:not(.quiet))").unwrap_or(false);
                (row, r.top() + r.height() / 2.0 - top, red)
            })
            // One not shown has no place.
            .filter(|(row, ..)| row.client_height() > 0)
            .collect();
        let places: Vec<_> = rows.iter().map(|(_, at, red)| (*at, *red)).collect();
        Some(out_of_view(&places, height).map(|to| to.map(|i| (rows[i].0.clone(), rows[i].2))))
    };
    let look = move || {
        let now = targets().map_or([None; 2], |to| to.map(|to| to.map(|(_, red)| red)));
        if edges.try_get_untracked().is_some_and(|was| was != now) {
            edges.set(now);
        }
    };
    Effect::new(move |_| {
        moved.track();
        c.snap.track();
        c.threads.track();
        c.plugins.track();
        c.sections.track();
        c.chat_order.track();
        c.settings.track();
        c.view.track();
        c.current.track();
        // The rows of another organization.
        c.org_now.track();
        request_animation_frame(look);
    });
    super::views::on_resize(list, body, look);
    let go = move |edge: usize| {
        let Some((row, _)) = targets().and_then(|mut to| to[edge].take()) else {
            return look();
        };
        let opts = web_sys::ScrollIntoViewOptions::new();
        opts.set_block(web_sys::ScrollLogicalPosition::Center);
        opts.set_behavior(web_sys::ScrollBehavior::Smooth);
        row.scroll_into_view_with_scroll_into_view_options(&opts);
    };
    let edge = move |edge: usize, class: &'static str, icon: I| {
        move || {
            edges.with(|e| e[edge]).map(|red| {
                view! {
                    <button class=class class:red=red on:click=move |_| go(edge)>
                        <Icon icon=icon size=14/>
                        <span>{tr().more_unreads}</span>
                    </button>
                }
            })
        }
    };
    view! {
        {edge(0, "more-unreads above", I::ArrowUp)}
        {edge(1, "more-unreads below", I::ArrowDown)}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sidebar_leads_to_the_nearest_unread_chat_first_to_one_for_the_user() {
        let rows = [
            (-300.0, true),
            (-200.0, false),
            (-20.0, false),
            (40.0, true),
            (520.0, false),
            (900.0, false),
        ];
        assert_eq!(out_of_view(&rows, 500.0), [Some(0), Some(4)]);
        assert_eq!(out_of_view(&rows[1..], 500.0), [Some(1), Some(3)]);
        assert_eq!(out_of_view(&rows[3..4], 500.0), [None, None]);
    }

    #[test]
    fn the_bar_leads_on_to_what_came_after_the_new_messages_seen() {
        let me = UserId("me".into());
        let sample = mostik_core::mock::demo(0).messages.remove(0);
        let list: Vec<_> = [(1, "anna"), (2, "anna"), (3, "anna"), (4, "me"), (5, "boris")]
            .map(|(seq_no, author)| Message {
                seq_no,
                ts: seq_no * 10,
                author: UserId(author.into()),
                ..sample.clone()
            })
            .into();
        let feed = (ChatId("general".into()), None);
        let mark = Mark {
            seq: 1,
            ts: 10,
            count: 3,
            read: true,
            upto: 0,
            seen: false,
        };
        let seen = |mark, newest: u64| Seen {
            feed: feed.clone(),
            mark,
            newest: (newest, newest * 10),
        };
        let all = Part { start: 0, latest: true };
        let in_part =
            |part, mark, seen: Option<&Seen>| aim(&feed, mark, seen, &list, &me, part).map(|to| (to.seq, to.count));
        let to = |mark, seen: Option<&Seen>| in_part(all, mark, seen);
        assert_eq!(to(Some(mark), None), Some((1, 3)));
        assert_eq!(to(Some(mark), Some(&seen(Some(1), 3))), Some((3, 1)));
        // Seen before these were new.
        assert_eq!(to(Some(mark), Some(&seen(None, 1))), Some((1, 3)));
        // A thread the user does not follow has no count of unread replies.
        assert_eq!(to(None, Some(&seen(None, 2))), Some((2, 2)));
        assert_eq!(to(None, None), None);
        let other = Seen {
            feed: (ChatId("dev".into()), None),
            ..seen(None, 2)
        };
        assert_eq!(to(None, Some(&other)), None);
        // 200 new, seen down to the second of them, and not all of the rest loaded: 198 are left.
        let many = Some(Mark { count: 200, ..mark });
        let first = Part {
            start: 0,
            latest: false,
        };
        assert_eq!(in_part(first, many, Some(&seen(Some(1), 3))), Some((3, 198)));
        // All of them loaded, they are counted.
        assert_eq!(to(many, Some(&seen(Some(1), 3))), Some((3, 1)));
        // With none known unread, those loaded.
        assert_eq!(in_part(first, None, Some(&seen(None, 2))), Some((2, 2)));
    }

    /// What was seen of a thread is there as the user comes back to it, for the threads seen last.
    #[test]
    fn what_was_seen_of_a_thread_outlives_its_pane() {
        let seen = |parent: Timestamp, newest: u64| Seen {
            feed: (ChatId("general".into()), Some(parent)),
            mark: None,
            newest: (newest, newest * 10),
        };
        let newest = |parent| seen_before(&seen(parent, 0).feed).map(|s| s.newest.0);
        assert_eq!(newest(1), None);
        keep_seen(&seen(1, 5));
        keep_seen(&seen(2, 7));
        keep_seen(&seen(1, 6));
        assert_eq!((newest(1), newest(2)), (Some(6), Some(7)));
        for parent in 3..=SEEN_KEPT as Timestamp + 1 {
            keep_seen(&seen(parent, 1));
        }
        assert_eq!((newest(1), newest(2)), (Some(6), None));
    }
}

//! Where the new messages of a chat or a thread start, as in Slack: the line "New" before the first
//! message the user had not read as they came, and the way to it. A chat in front of the user is read
//! at once, so where its new messages started is kept ([`Ctx::fresh`]) while it is open. What comes below
//! while they are further up is unread till they get to its end.

use leptos::prelude::*;
use leptos::task::spawn_local;
use mostik_core::*;

use crate::app::{Ctx, ListPlace};

use super::threads::Thread;

/// A list of messages: a chat's, or those of the thread under its message.
pub type Feed = (ChatId, Option<Timestamp>);

/// How far below the top of the view the first new message goes: the end of the one before it stays
/// in view, under the day pill.
pub(super) const BELOW_TOP: f64 = 64.0;

/// What is new in a feed: the messages after the last one read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mark {
    /// The number and the time of the last message read; 0 when none was.
    pub seq: u64,
    pub ts: Timestamp,
    pub count: u32,
    /// The messages have been read since: the line stays till the user leaves or scrolls past it.
    pub read: bool,
    /// The user has had the line of those read in view.
    pub seen: bool,
}

/// The messages loaded of a feed: with none missing from time `start` on (0: from its first one),
/// and whether they go on to the latest.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Part {
    pub start: Timestamp,
    pub latest: bool,
}

/// The first new message of a feed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum First {
    At(Timestamp),
    /// Not among those loaded.
    Away,
    /// There is none any more: the user has answered, or it was deleted.
    Gone,
}

impl First {
    pub fn ts(self) -> Option<Timestamp> {
        match self {
            First::At(ts) => Some(ts),
            _ => None,
        }
    }
}

/// The first new message of `list`, by time, by `mark`; `part` of the feed is loaded.
pub fn first_new(list: &[Message], me: &UserId, mark: Mark, part: Part) -> First {
    let loaded = || list.iter().filter(|m| m.ts >= part.start);
    let new = || loaded().filter(|m| m.seq_no > mark.seq);
    if mark.read && new().any(|m| m.author == *me) {
        return First::Gone;
    }
    let Some(first) = new().find(|m| m.author != *me) else {
        return if part.latest { First::Gone } else { First::Away };
    };
    // Others may be missing before it, unless what is loaded goes back to the last message read.
    let known =
        part.start <= mark.ts || first.seq_no == mark.seq + 1 || loaded().any(|m| m.seq_no > 0 && m.seq_no <= mark.seq);
    if known { First::At(first.ts) } else { First::Away }
}

/// The last message the user has seen of a chat read up to number `seen`: those that came in their sight
/// with "Mark as read on open" off ([`Chat::uncounted`]) are not new either.
fn past_seen(seen: u64, uncounted: &[u64]) -> u64 {
    (seen + 1..)
        .take_while(|n| uncounted.contains(n))
        .last()
        .unwrap_or(seen)
}

/// What is unread in `feed`.
fn unread(c: Ctx, (chat, parent): &Feed) -> Option<Mark> {
    let (seq, ts, count) = match parent {
        None => c.snap.with(|s| {
            s.chat(chat).map(|ch| {
                (
                    ch.seen_seq.map(|seen| past_seen(seen, &ch.uncounted)),
                    ch.seen_ts,
                    ch.unread,
                )
            })
        })?,
        Some(parent) => c.threads.with(|list| {
            list.iter()
                .find(|t| t.parent.chat_id == *chat && t.parent.ts == *parent)
                // A thread followed since it got its first reply, or a mention: nothing of it is read.
                .map(|t| (t.seen_seq.or(Some(0)), t.seen_ts, t.unread))
        })?,
    };
    (count > 0).then_some(Mark {
        seq: seq?,
        ts,
        count,
        read: false,
        seen: false,
    })
}

/// What is new in `feed`: unread, or read since the user opened it, or both, from the first one on.
pub fn new_mark(c: Ctx, feed: &Feed) -> Option<Mark> {
    joined(unread(c, feed), c.fresh.with(|f| f.get(feed).copied()))
}

/// The mark of what is `unread` and what was `fresh` as the user opened the feed, before it.
fn joined(unread: Option<Mark>, fresh: Option<Mark>) -> Option<Mark> {
    match (unread, fresh) {
        (Some(u), Some(f)) if f.seq < u.seq => Some(Mark {
            count: f.count.saturating_add(u.count),
            read: false,
            ..f
        }),
        (u, f) => u.or(f),
    }
}

fn is_open(c: Ctx, (chat, parent): &Feed) -> bool {
    c.current.with_untracked(|cur| cur == chat) && parent.is_none_or(|p| c.thread.get_untracked() == Some(p))
}

/// `feed` is about to be read: where its new messages start is kept while it is open.
pub(super) fn keep(c: Ctx, feed: Feed) {
    if !is_open(c, &feed) || untrack(|| unread(c, &feed)).is_none() {
        return;
    }
    if let Some(mark) = untrack(|| new_mark(c, &feed)) {
        c.fresh.update(|f| {
            f.insert(feed, Mark { read: true, ..mark });
        });
    }
}

/// The user has the first new message of `feed` in view.
pub fn see_new(c: Ctx, feed: &Feed) {
    c.fresh.try_maybe_update(|f| {
        let unseen = f.get_mut(feed).filter(|mark| !mark.seen);
        let seen = unseen.is_some();
        if let Some(mark) = unseen {
            mark.seen = true;
        }
        (seen, ())
    });
}

/// Nothing is new in `feed` any more.
pub fn forget_new(c: Ctx, feed: &Feed) {
    c.fresh.try_maybe_update(|f| (f.remove(feed).is_some(), ()));
}

/// "×" of the bar over `feed`: its new messages are read, wherever they are.
pub fn dismiss_new(c: Ctx, feed: &Feed) {
    if untrack(|| unread(c, feed)).is_some() {
        match feed {
            (chat, None) => super::chats::mark_chat_read(c, chat.clone()),
            (chat, Some(parent)) => super::threads::read_thread(c, chat.clone(), *parent),
        }
    }
    forget_new(c, feed);
}

/// What was new in a chat or thread is so no more once the user leaves it, or once something comes unread
/// after they have seen it: that is what is new then.
pub fn watch_new(c: Ctx) {
    Effect::new(move |_| {
        let (current, thread) = (c.current.get(), c.thread.get());
        c.fresh.try_maybe_update(|f| {
            let before = f.len();
            f.retain(|(chat, parent), _| *chat == current && parent.is_none_or(|p| thread == Some(p)));
            (f.len() != before, ())
        });
    });
    Effect::new(move |before: Option<Vec<(Feed, bool)>>| {
        let chat = c.current.get();
        let thread = c.thread.get().map(|parent| (chat.clone(), Some(parent)));
        let now: Vec<_> = std::iter::once((chat, None))
            .chain(thread)
            .map(|feed| {
                let any = unread(c, &feed).is_some();
                (feed, any)
            })
            .collect();
        for (feed, _) in now.iter().filter(|(_, any)| *any) {
            if before.iter().flatten().any(|(of, any)| of == feed && !any) {
                c.fresh.try_maybe_update(|f| {
                    (
                        f.get(feed).is_some_and(|mark| mark.seen) && f.remove(feed).is_some(),
                        (),
                    )
                });
            }
        }
        now
    });
}

/// The messages loaded of chat `id`'s feed.
pub fn chat_part(c: Ctx, id: &ChatId) -> Part {
    let whole = !c.live || c.exhausted.with(|e| e.contains(id));
    Part {
        start: if whole {
            0
        } else {
            super::chats::cursor(id).unwrap_or(Timestamp::MAX)
        },
        latest: c.detached.with(|d| d.as_ref().is_none_or(|d| d.chat != *id)) && super::chats::history_loaded(id),
    }
}

/// Goes to the first message of `feed` new by `mark`, loading the messages around it if they are not
/// there.
pub fn jump_to_new(c: Ctx, feed: Feed, mark: Mark) {
    let id = match feed {
        (chat, Some(parent)) => return super::threads::go_to_new(c, (chat, parent), mark),
        (chat, None) => chat,
    };
    if let Some(ts) = first_in_chat(c, &id, mark) {
        return c.place.set(Some((id, ListPlace::At(ts, BELOW_TOP))));
    }
    // Where it is is not known.
    if !c.live || (mark.ts == 0 && mark.seq > 0) {
        return;
    }
    let token = super::dates::begin(c);
    spawn_local(async move {
        if let Some(at) = super::dates::open_near(c, &id, mark.ts.saturating_add(1), token).await {
            let ts = first_in_chat(c, &id, mark).unwrap_or(at);
            c.place.set(Some((id, ListPlace::At(ts, BELOW_TOP))));
        }
    });
}

fn first_in_chat(c: Ctx, id: &ChatId, mark: Mark) -> Option<Timestamp> {
    let part = untrack(|| chat_part(c, id));
    c.snap
        .with_untracked(|s| first_new(&s.channel_messages(id), &s.me, mark, part))
        .ts()
}

/// The first new reply of those the pane of thread `thread` shows.
pub(super) fn first_in_thread(c: Ctx, (chat, parent): &Thread, mark: Mark) -> Option<Timestamp> {
    let pages = c
        .thread_pages
        .with_untracked(|all| all.get(&(chat.clone(), *parent)).cloned())
        .unwrap_or_default();
    c.snap
        .with_untracked(|s| {
            let mut list = s.thread_replies(chat, *parent);
            list.retain(|m| pages.shows(m.ts));
            first_new(&list, &s.me, mark, pages.part(c.live))
        })
        .ts()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(list: &[(Timestamp, u64, &str)]) -> Vec<Message> {
        let sample = mostik_core::mock::demo(0).messages.remove(0);
        let message = |&(ts, seq_no, author): &(Timestamp, u64, &str)| Message {
            ts,
            seq_no,
            author: UserId(author.into()),
            ..sample.clone()
        };
        list.iter().map(message).collect()
    }

    fn mark(seq: u64, ts: Timestamp) -> Mark {
        Mark {
            seq,
            ts,
            count: 1,
            read: false,
            seen: false,
        }
    }

    const ALL: Part = Part { start: 0, latest: true };

    #[test]
    fn what_came_in_sight_is_not_new() {
        assert_eq!(past_seen(5, &[]), 5);
        assert_eq!(past_seen(5, &[7, 6]), 7);
        // Number 7 came out of sight: new, and so is what is after it.
        assert_eq!(past_seen(5, &[6, 8]), 6);
    }

    #[test]
    fn the_first_new_message_is_the_first_of_others_after_the_last_read() {
        let me = UserId("me".into());
        let list = messages(&[
            (10, 1, "anna"),
            (20, 2, "me"),
            (30, 3, "me"),
            (40, 4, "anna"),
            (50, 5, "boris"),
        ]);
        assert_eq!(first_new(&list, &me, mark(1, 10), ALL), First::At(40));
        assert_eq!(first_new(&list, &me, mark(4, 40), ALL), First::At(50));
        // Nothing read yet: from the first one on.
        assert_eq!(first_new(&list, &me, mark(0, 0), ALL), First::At(10));
        // All read, or the new ones deleted.
        assert_eq!(first_new(&list, &me, mark(5, 50), ALL), First::Gone);
        // The user has answered since they read it: nothing is new. Kept unread by the user, it is.
        let read = Mark {
            read: true,
            ..mark(1, 10)
        };
        assert_eq!(first_new(&list, &me, read, ALL), First::Gone);
        assert_eq!(
            first_new(
                &list,
                &me,
                Mark {
                    read: true,
                    ..mark(4, 40)
                },
                ALL
            ),
            First::At(50)
        );
    }

    /// Of a long run of new messages only the latest are loaded: the first of those is not the first
    /// new one.
    #[test]
    fn a_first_new_message_not_loaded_is_away() {
        let me = UserId("me".into());
        let list = messages(&[(40, 4, "anna"), (50, 5, "boris")]);
        let from_40 = Part {
            start: 40,
            latest: true,
        };
        assert_eq!(first_new(&list, &me, mark(1, 10), from_40), First::Away);
        assert_eq!(first_new(&list, &me, mark(3, 30), from_40), First::At(40));
        assert_eq!(first_new(&list, &me, mark(4, 40), from_40), First::At(50));
        // Number 3 was deleted: the page asked for from the last read one on tells there is none.
        assert_eq!(
            first_new(
                &list,
                &me,
                mark(2, 20),
                Part {
                    start: 20,
                    latest: true
                }
            ),
            First::At(40)
        );
        // The parent of an open thread is kept though messages after it are not loaded.
        let list = messages(&[(5, 1, "anna"), (40, 4, "anna")]);
        assert_eq!(first_new(&list, &me, mark(2, 20), from_40), First::Away);
        // A stretch of older messages: the new ones are after it.
        assert_eq!(
            first_new(
                &list,
                &me,
                mark(9, 90),
                Part {
                    start: 0,
                    latest: false
                }
            ),
            First::Away
        );
    }

    /// Messages that come below what the user has not got to yet add to it; `None` of either is the other.
    #[test]
    fn what_comes_unread_joins_what_was_new() {
        let fresh = Mark {
            read: true,
            count: 3,
            ..mark(7, 70)
        };
        let both = joined(Some(mark(10, 100)), Some(fresh)).unwrap();
        assert_eq!((both.seq, both.ts, both.count, both.read), (7, 70, 4, false));
        assert_eq!(joined(None, Some(fresh)), Some(fresh));
        assert_eq!(joined(Some(mark(10, 100)), None), Some(mark(10, 100)));
        // Marked unread from further up: that counts them all.
        assert_eq!(joined(Some(mark(5, 50)), Some(fresh)), Some(mark(5, 50)));
    }

    #[test]
    fn what_was_new_stays_marked_in_the_open_chat_only() {
        let c = crate::ops::test_ctx();
        let (id, other) = (ChatId("general".into()), ChatId("dev".into()));
        let mut s = mostik_core::mock::demo(0);
        for ch in &mut s.chats {
            (ch.unread, ch.last_seq, ch.seen_seq, ch.seen_ts) = (3, 9, Some(6), 60);
        }
        c.snap.set(s);
        c.current.set(id.clone());
        for id in [&id, &other] {
            keep(c, (id.clone(), None));
            c.snap.update(|s| s.read_chat(id));
        }
        let of = |id: &ChatId| untrack(|| new_mark(c, &(id.clone(), None)));
        let kept = of(&id).expect("the open chat keeps its mark");
        assert_eq!((kept.seq, kept.ts, kept.count, kept.read), (6, 60, 3, true));
        assert_eq!(of(&other), None);
        dismiss_new(c, &(id.clone(), None));
        assert_eq!(of(&id), None);
    }
}

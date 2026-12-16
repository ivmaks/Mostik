//! Threads: the thread pane, its replies, and the followed threads of the "Threads" view.

use leptos::prelude::*;
use leptos::task::spawn_local;
use mostik_core::*;

use crate::app::Ctx;
#[cfg(doc)]
use crate::bridge::LiveEvent;
use crate::bridge::{self, Page};
use crate::i18n::tr;

use super::chats::load_latest;
use super::failed;
use super::snapshot::in_sight;

thread_local! {
    /// Threads Telemost said the user stopped following ([`LiveEvent::ThreadLeft`]), each with
    /// the number of list loads ([`LOADS`]) started by then. A reply there does not bring one
    /// back, though the parent is the user's; Telemost's word does: the user's own reply or a
    /// mention there, [`LiveEvent::ThreadJoined`], or a list that has it and was asked for after
    /// the user left (the backend keeps out of its lists the threads left on its connection).
    static LEFT: std::cell::RefCell<std::collections::HashMap<(ChatId, Timestamp), u64>> = Default::default();
    /// Loads of the followed-thread list started ([`load_threads`]).
    static LOADS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The thread opening again at start, not by the user: read only as its chat would be.
    static RESTORED: std::cell::RefCell<Option<(ChatId, Timestamp)>> = const { std::cell::RefCell::new(None) };
    /// Threads whose replies were loaded over the current connection: pushes have kept them up to
    /// date since. At most [`LOADED_MAX`]; then it starts afresh.
    static LOADED: std::cell::RefCell<std::collections::HashSet<(ChatId, Timestamp)>> = Default::default();
    /// The load of each thread's replies on its way, by number: the answer to an earlier one is not
    /// taken.
    static LOADING: std::cell::RefCell<std::collections::HashMap<(ChatId, Timestamp), u64>> = Default::default();
    static LOAD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many threads [`LOADED`] remembers.
const LOADED_MAX: usize = 200;

/// The connection is new: pushes may have been missed, every thread's replies are asked for again.
pub(super) fn forget_loaded() {
    LOADED.with_borrow_mut(|l| l.clear());
}

/// The thread of message `parent` in chat `chat` opens again at start, or none any more.
pub(super) fn set_restored(thread: Option<(ChatId, Timestamp)>) {
    RESTORED.set(thread);
}

/// How many threads [`LEFT`] remembers; then it starts afresh.
const LEFT_MAX: usize = 200;

/// The user no longer follows the thread of message `parent`: it leaves the list.
pub(super) fn leave_thread(c: Ctx, chat_id: ChatId, parent: Timestamp) {
    c.threads
        .update(|list| list.retain(|t| t.parent.chat_id != chat_id || t.parent.ts != parent));
    LEFT.with_borrow_mut(|left| {
        if left.len() >= LEFT_MAX {
            left.clear();
        }
        left.insert((chat_id, parent), LOADS.get());
    });
}

/// Telemost made the user follow the thread of message `parent` again.
pub(super) fn rejoin_thread(chat_id: ChatId, parent: Timestamp) {
    LEFT.with_borrow_mut(|left| left.remove(&(chat_id, parent)));
}

/// Takes a list from the backend into account: the threads in it that the user left before
/// load number `load` went out are followed again; the others left stay out of it.
fn settle_left(threads: &mut Vec<FollowedThread>, load: u64) {
    LEFT.with_borrow_mut(|left| {
        threads.retain(|t| {
            let key = (t.parent.chat_id.clone(), t.parent.ts);
            match left.get(&key) {
                Some(by) if *by >= load => false,
                Some(_) => {
                    left.remove(&key);
                    true
                }
                None => true,
            }
        })
    });
}

/// Opens the thread of message `parent` of the current chat, as the user asked: in place of what
/// the right pane shows.
pub fn open_thread(c: Ctx, parent: Timestamp) {
    let on_date = super::dates::on_date(c, &c.current.get_untracked(), parent);
    show_thread(c, parent, on_date);
}

/// Shows the thread of message `parent` of the current chat in the right pane, opened from a
/// stretch of history when `on_date`, and loads its replies.
fn show_thread(c: Ctx, parent: Timestamp, on_date: bool) {
    let id = c.current.get_untracked();
    super::dates::thread_opened(&id, parent, on_date, c.thread.get_untracked() == Some(parent));
    super::nav::show_thread(c, parent);
    if !c.live {
        return read_thread(c, id, parent);
    }
    let restored = RESTORED.with_borrow_mut(|r| r.take_if(|(chat, ts)| *chat == id && *ts == parent).is_some());
    load_thread(c, id, parent, !restored);
}

/// The thread of message `parent` comes back with its chat `id`, as the user left it. Pushes kept
/// its replies up to date meanwhile, unless they were never loaded over this connection (a
/// reconnection, a load that failed): then they are asked for again. It is read as its chat is
/// once it shows (`chats::front_changed`), not here: another thread may open in its place (a reply
/// jumped to).
pub(super) fn restore_thread(c: Ctx, id: ChatId, parent: Timestamp) {
    if c.live && !LOADED.with_borrow(|l| l.contains(&(id.clone(), parent))) {
        load_thread(c, id, parent, false);
    }
}

/// The thread in front of the user, shown again (back in its chat, a profile or the details over
/// it closed), is read as its chat is, if it has unread replies.
pub(super) fn read_shown(c: Ctx) {
    let Some(parent) = super::nav::visible_thread(c) else {
        return;
    };
    let id = c.current.get_untracked();
    let unread = c.threads.with_untracked(|l| {
        l.iter()
            .any(|t| t.parent.chat_id == id && t.parent.ts == parent && t.unread > 0)
    });
    if unread && c.settings.with_untracked(|s| s.mark_read_on_open) && in_sight() {
        read_thread(c, id, parent);
    }
}

/// Whether the right pane shows the thread of message `parent` of chat `id`.
fn shows(c: Ctx, id: &ChatId, parent: Timestamp) -> bool {
    c.current.with_untracked(|cur| cur == id) && super::nav::visible_thread(c) == Some(parent)
}

/// How many pages of replies are asked for to join the replies loaded to a latest page.
const GAP_PAGES: usize = 4;

/// Where to ask for the replies between those loaded before (`had`) and a latest page starting at
/// `page_oldest` that does not reach back to them: after the newest of them, when the place the
/// user left the thread at, `spot`, is one of them. `None` when nothing is to be asked for.
fn gap_after(
    had: impl Iterator<Item = Timestamp> + Clone,
    page_oldest: Option<Timestamp>,
    spot: Option<Timestamp>,
) -> Option<Timestamp> {
    let (oldest, spot) = (page_oldest?, spot?);
    if spot >= oldest || had.clone().any(|ts| ts >= oldest) || !had.clone().any(|ts| ts == spot) {
        return None;
    }
    had.max()
}

/// Replies loaded before that are older than a latest page of their thread starting at
/// `page_oldest`: they stay if the page reaches back among them, so none is missing in between, and
/// a place left among them in the thread stays too.
fn older_kept(before: &[Message], page_oldest: Option<Timestamp>) -> Vec<Message> {
    let Some(oldest) = page_oldest else { return vec![] };
    if !before.iter().any(|m| m.ts >= oldest) {
        return vec![];
    }
    before.iter().filter(|m| m.ts < oldest).cloned().collect()
}

/// Loads the replies of the open thread of message `parent` in chat `id` and marks it read: at
/// once if the user has opened it, else as the chat would be.
pub(super) fn load_thread(c: Ctx, id: ChatId, parent: Timestamp, by_user: bool) {
    let key = (id.clone(), parent);
    let number = LOAD.get() + 1;
    LOAD.set(number);
    LOADING.with_borrow_mut(|l| l.insert(key.clone(), number));
    let connection = super::chats::connection_mark();
    // The replies there when the page is asked for: what changed or came meanwhile stays.
    let had: std::collections::HashMap<Timestamp, Message> = c.snap.with_untracked(|s| {
        s.messages
            .iter()
            .filter(|m| m.chat_id == id && m.thread_parent == Some(parent))
            .map(|m| (m.ts, m.clone()))
            .collect()
    });
    let mark = super::chats::reactions_mark();
    // Where the user left the thread, if among the replies loaded: kept through the load.
    let spot = match super::nav::thread_spot(&id, parent) {
        Some(super::nav::Spot::At(ts, _)) => Some(ts),
        _ => None,
    };
    spawn_local(async move {
        let page = bridge::history(&id.0, Page::Latest, Some(parent), None).await;
        // A latest page that does not reach back to the replies loaded (many came while offline):
        // the replies in between are asked for, a few pages at most, so that the place left
        // stays among replies with none missing.
        let mut between = vec![];
        if let Ok(page) = &page
            && page.more
        {
            let oldest = page.oldest.or_else(|| page.messages.iter().map(|m| m.ts).min());
            if let (Some(mut after), Some(oldest)) = (gap_after(had.keys().copied(), oldest, spot), oldest) {
                let mut met = false;
                for _ in 0..GAP_PAGES {
                    let Ok(more) = bridge::history(&id.0, Page::After(after), Some(parent), None).await else {
                        break;
                    };
                    let newest = more.messages.iter().map(|m| m.ts).max();
                    met = !more.more || newest.is_none_or(|n| n >= oldest);
                    c.snap.update(|s| s.learn_users(more.users));
                    between.extend(more.messages);
                    match newest {
                        Some(newest) if !met => after = newest,
                        _ => break,
                    }
                }
                if !met {
                    between.clear();
                }
            }
        }
        // A later load of the thread answers for it.
        let latest = LOADING.with_borrow_mut(|l| {
            let latest = l.get(&key) == Some(&number);
            if latest {
                l.remove(&key);
            }
            latest
        });
        if !latest {
            return;
        }
        match page {
            Ok(page) => {
                if connection == super::chats::connection_mark() {
                    LOADED.with_borrow_mut(|l| {
                        if l.len() >= LOADED_MAX {
                            l.clear();
                        }
                        l.insert(key);
                    });
                }
                let deleted = c.deleted.get_untracked();
                let mut last = None;
                let mut summary = None;
                c.snap.update(|s| {
                    s.learn_users(page.users);
                    let mut now: Vec<Message> = s
                        .messages
                        .extract_if(.., |m| m.chat_id == id && m.thread_parent == Some(parent))
                        .collect();
                    for m in between {
                        if !now.iter().any(|x| x.ts == m.ts) {
                            now.push(m);
                        }
                    }
                    let page_oldest = page.oldest.or_else(|| page.messages.iter().map(|m| m.ts).min());
                    let older = if page.more {
                        older_kept(&now, page_oldest)
                    } else {
                        vec![]
                    };
                    let mut replies = super::chats::merge_page(
                        page.messages,
                        page.newest,
                        now,
                        &had,
                        &deleted,
                        &super::chats::reacted_since(mark),
                    );
                    replies.extend(older);
                    last = replies.iter().max_by_key(|m| m.ts).map(|m| (m.ts, m.seq_no));
                    // A thread that fits in one page gives the exact reply count, without the
                    // deleted replies Telemost's count still has; with those that came since.
                    let exact = (!page.more).then_some(replies.len() as u32);
                    s.messages.extend(replies);
                    let participants = s.thread_participants(&id, parent);
                    if let Some(p) = s.messages.iter_mut().find(|m| m.chat_id == id && m.ts == parent)
                        && let Some(t) = p.thread.as_mut()
                    {
                        if !participants.is_empty() {
                            t.participants = participants;
                        }
                        if let Some(n) = exact {
                            t.reply_count = n;
                        }
                        summary = Some(t.clone());
                    }
                });
                // The open thread is read, as in Slack. One opened again at start or loaded again
                // after a reconnection, as the chat: with the window in sight and the setting on,
                // else when it comes into sight. Not one the user has left meanwhile, or that a
                // profile or the details cover: it is read when it shows again.
                let mut unread = false;
                c.threads.update(|list| {
                    if let Some(t) = list
                        .iter_mut()
                        .find(|t| t.parent.chat_id == id && t.parent.ts == parent)
                    {
                        if let Some((ts, seq)) = last.filter(|(ts, _)| *ts >= t.last_ts) {
                            (t.last_ts, t.last_seq) = (ts, seq.max(t.last_seq));
                        }
                        if let Some(summary) = &summary {
                            t.parent.thread = Some(summary.clone());
                        }
                        unread = t.unread > 0;
                    }
                });
                let read = by_user || (c.settings.with_untracked(|s| s.mark_read_on_open) && in_sight());
                if unread && read && shows(c, &id, parent) {
                    read_thread(c, id, parent);
                }
            }
            Err(e) => failed(c, tr().err_thread, e),
        }
    });
}

/// The thread list carries Muted. A synced setting can also silence personal mentions.
fn apply_thread_settings(c: Ctx, threads: &mut [FollowedThread]) {
    c.snap.with_untracked(|s| {
        c.deleted.with_untracked(|deleted| {
            for t in threads {
                if let Some(level) = t.id().and_then(|id| s.thread_mutings.get(&id)) {
                    t.level = *level;
                }
                t.personal_mentions
                    .retain(|ts| !deleted.contains(&(t.parent.chat_id.clone(), *ts)));
            }
        })
    });
}

/// Followed threads, once per connection; the pushes keep the list current after that.
pub fn load_threads(c: Ctx) {
    if !c.live {
        // Demo: the threads the user replied in; others' later replies are unread.
        let list = c.snap.with_untracked(|s| {
            s.messages
                .iter()
                .filter(|p| p.thread.is_some())
                .filter_map(|p| {
                    let replies = s.thread_replies(&p.chat_id, p.ts);
                    let mine = replies.iter().rposition(|r| r.author == s.me)?;
                    Some(FollowedThread {
                        level: NotifyLevel::All,
                        personal_mentions: Default::default(),
                        parent: p.clone(),
                        unread: replies[mine + 1..].iter().filter(|r| r.author != s.me).count() as u32,
                        last_ts: replies.last().map_or(p.ts, |r| r.ts),
                        last_seq: 0,
                        seen_seq: None,
                    })
                })
                .collect()
        });
        c.threads.set(list);
        return;
    }
    let load = LOADS.get() + 1;
    LOADS.set(load);
    spawn_local(async move {
        match bridge::followed_threads().await {
            Ok(mut t) => {
                c.snap.update(|s| s.learn_users(t.users));
                settle_left(&mut t.threads, load);
                apply_thread_settings(c, &mut t.threads);
                c.threads.set(t.threads);
            }
            Err(e) => leptos::logging::warn!("threads: {e}"),
        }
    });
}

/// Takes a freshly fetched thread list. A thread that got replies since the fetch went out
/// keeps its newer local state; one only known locally (just replied in) stays.
pub(super) fn merge_threads(c: Ctx, mut fresh: Vec<FollowedThread>) {
    // The backend checks the list against the threads left on its connection as it sends it:
    // it is newer than any departure the UI has seen.
    settle_left(&mut fresh, u64::MAX);
    apply_thread_settings(c, &mut fresh);
    c.threads.update(|list| {
        let same =
            |a: &FollowedThread, b: &FollowedThread| a.parent.chat_id == b.parent.chat_id && a.parent.ts == b.parent.ts;
        let mut out = fresh;
        for t in out.iter_mut() {
            if let Some(old) = list.iter().find(|o| same(o, t))
                && old.last_ts > t.last_ts
            {
                t.personal_mentions
                    .extend(old.personal_mentions.iter().filter(|&&ts| ts > t.last_ts));
                if old.unread == 0 {
                    t.personal_mentions.clear();
                }
                (t.unread, t.last_ts, t.last_seq, t.seen_seq) = (old.unread, old.last_ts, old.last_seq, old.seen_seq);
                // Its count too: a thread the list has with all replies deleted got one since.
                t.parent.thread.clone_from(&old.parent.thread);
            }
        }
        for old in list.iter() {
            if !out.iter().any(|t| same(t, old)) {
                out.push(old.clone());
            }
        }
        out.sort_by_key(|t| std::cmp::Reverse(t.last_ts));
        *list = out;
    });
}

/// A new reply in the thread of message `parent`: the thread list follows it. Someone else's
/// reply is unread unless that thread is open in front of the user. A thread not in the list
/// yet joins it when the user replied, started it or is mentioned in the reply, as Telemost
/// subscribes them; when its parent is not loaded, the backend fetches the list again and
/// sends it as [`LiveEvent::Threads`].
pub(super) fn track_thread(c: Ctx, m: &Message, parent: Timestamp) {
    let mentioned = m.personal_mention;
    let (me, parent_msg) = c.snap.with_untracked(|s| {
        let parent_msg = s
            .messages
            .iter()
            .find(|x| x.chat_id == m.chat_id && x.ts == parent)
            .cloned();
        (s.me.clone(), parent_msg)
    });
    let mine = m.author == me;
    let key = (m.chat_id.clone(), parent);
    let left = if mine || mentioned {
        LEFT.with_borrow_mut(|left| left.remove(&key));
        false
    } else {
        LEFT.with_borrow(|left| left.contains_key(&key))
    };
    let open = shows(c, &m.chat_id, parent) && in_sight();
    let mut read_now = false;
    c.threads.update(|list| {
        let at = list
            .iter()
            .position(|t| t.parent.chat_id == m.chat_id && t.parent.ts == parent);
        let at = match (at, parent_msg) {
            (Some(i), _) => {
                // One more reply, unless the fetched list counts it already. A thread added below
                // takes its parent from the chat, which counts the reply already.
                if m.seq_no == 0 || m.seq_no > list[i].last_seq {
                    list[i].add_reply(m.ts);
                }
                i
            }
            (None, Some(p)) if mine || mentioned || (p.author == me && !left) => {
                let level = c.snap.with_untracked(|s| {
                    m.chat_id
                        .thread_id(parent)
                        .and_then(|id| s.thread_mutings.get(&id).copied())
                        .unwrap_or(NotifyLevel::All)
                });
                list.push(FollowedThread {
                    level,
                    personal_mentions: Default::default(),
                    parent: p,
                    unread: 0,
                    last_ts: 0,
                    last_seq: 0,
                    seen_seq: None,
                });
                list.len() - 1
            }
            _ => return,
        };
        let t = &mut list[at];
        read_now = !mine && open && (t.unread > 0 || m.seq_no > 0);
        t.receive_reply(m, mine || open);
        list.sort_by_key(|t| std::cmp::Reverse(t.last_ts));
    });
    if read_now && c.settings.with_untracked(|s| s.mark_read_on_open) {
        read_thread(c, m.chat_id.clone(), parent);
    }
}

/// Marks a followed thread read up to its last known reply.
pub fn read_thread(c: Ctx, chat: ChatId, parent: Timestamp) {
    let mut last = None;
    c.threads.update(|list| {
        if let Some(t) = list
            .iter_mut()
            .find(|t| t.parent.chat_id == chat && t.parent.ts == parent)
        {
            t.read();
            last = Some((t.last_ts, t.last_seq));
        }
    });
    let Some((ts, seq)) = last.filter(|(ts, seq)| *ts > 0 && *seq > 0) else {
        return;
    };
    if !c.live {
        return;
    }
    spawn_local(async move {
        if let Err(e) = bridge::mark_thread_read(&chat.0, parent, ts, seq).await {
            leptos::logging::warn!("mark_thread_read: {e}");
        }
    });
}

/// Opens a followed thread from the "Threads" view: the thread pane shows it next to the list.
/// The parent may come from a chat whose history is not loaded, so it is added if missing.
pub fn open_followed_thread(c: Ctx, parent: Message) {
    c.snap.update(|s| {
        if !s
            .messages
            .iter()
            .any(|m| m.chat_id == parent.chat_id && m.ts == parent.ts)
        {
            s.messages.push(parent.clone());
        }
    });
    // Its chat becomes current as any other way to it would make it (the chat left keeps what it
    // showed, a date open there closes, "Back" goes to it), but the "Threads" page stays.
    if c.current.with_untracked(|cur| *cur != parent.chat_id) {
        super::chats::switch_to(c, parent.chat_id.clone(), true);
    } else {
        c.editing.set(None);
    }
    // Not of a date: the thread stays as one opened there goes.
    show_thread(c, parent.ts, false);
    // The chat is current now: Home, DMs or Activity show it, so it needs its history too, unless
    // it has it: the latest page again would drop the older pages loaded, and a date opened.
    // Not marked read while the "Threads" page covers it.
    if !c.live || super::chats::history_loaded(&parent.chat_id) {
        return;
    }
    spawn_local(async move {
        load_latest(c, &parent.chat_id).await;
        c.snap.update(|s| {
            if !s
                .messages
                .iter()
                .any(|m| m.chat_id == parent.chat_id && m.ts == parent.ts)
            {
                s.messages.push(parent);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(ts: Timestamp) -> FollowedThread {
        FollowedThread {
            level: NotifyLevel::All,
            personal_mentions: Default::default(),
            parent: Message {
                chat_id: ChatId("c".into()),
                ts,
                author: UserId("me".into()),
                text: String::new(),
                thread_parent: None,
                edited: false,
                important: false,
                reactions: vec![],
                thread: None,
                seq_no: 0,
                attachments: vec![],
                forwarded: vec![],
                call: None,
                system: None,
                media: None,
                personal_mention: false,
                reads: None,
            },
            unread: 0,
            last_ts: ts,
            last_seq: 0,
            seen_seq: None,
        }
    }

    fn reply(ts: Timestamp) -> Message {
        Message {
            thread_parent: Some(1),
            ..thread(ts).parent
        }
    }

    #[test]
    fn thread_mutings_apply_to_existing_and_future_threads() {
        let mut s = mostik_core::mock::demo(1_794_300_000_000_000);
        let mut t = thread(42);
        t.parent.chat_id = ChatId("0/0/c".into());
        t.unread = 1;
        let mut list = [t];
        let id = ChatId("100/0/c_42".into());
        let other = ChatId("110/0/anna_me_10".into());
        super::super::events::apply_mutings(
            &mut s,
            &mut list,
            vec![(id, NotifyLevel::Nothing), (other.clone(), NotifyLevel::Mentions)],
        );
        assert_eq!(s.thread_mutings[&other], NotifyLevel::Mentions);
        assert!(!list[0].counts_as_unread(NotifyLevel::All));
        list[0].personal_mentions.insert(44);
        assert!(!list[0].counts_as_unread(NotifyLevel::All));
        super::super::events::apply_mutings(&mut s, &mut list, vec![]);
        assert!(s.thread_mutings.is_empty());
        assert_eq!(list[0].level, NotifyLevel::All);
        assert!(list[0].counts_as_unread(NotifyLevel::Mentions));
    }

    /// A latest page of a long thread keeps the older replies loaded before when it reaches back
    /// among them (a place left there stays), not when replies could be missing in between.
    #[test]
    fn a_page_of_a_thread_keeps_the_older_replies_it_joins() {
        let before = [reply(10), reply(20), reply(30)];
        let ts = |list: Vec<Message>| list.iter().map(|m| m.ts).collect::<Vec<_>>();
        assert_eq!(ts(older_kept(&before, Some(25))), [10, 20]);
        assert_eq!(ts(older_kept(&before, Some(30))), [10, 20]);
        // Replies 31 to 39 may be missing: the older ones go.
        assert!(older_kept(&before, Some(40)).is_empty());
        assert!(older_kept(&before, None).is_empty());
        assert!(older_kept(&[], Some(5)).is_empty());
    }

    /// Replies between those loaded and a latest page far ahead are asked for only to keep a place
    /// left among those loaded.
    #[test]
    fn the_replies_in_between_are_asked_for_a_place_left_among_the_loaded() {
        let had = [10, 20, 30];
        let gap = |page_oldest, spot| gap_after(had.iter().copied(), page_oldest, spot);
        assert_eq!(gap(Some(100), Some(20)), Some(30));
        // The page reaches back among them, or the place is not one of them, or none.
        assert_eq!(gap(Some(25), Some(20)), None);
        assert_eq!(gap(Some(100), Some(15)), None);
        assert_eq!(gap(Some(100), None), None);
        assert_eq!(gap(None, Some(20)), None);
        assert_eq!(gap_after(std::iter::empty(), Some(100), Some(20)), None);
    }

    fn left(ts: Timestamp) -> bool {
        LEFT.with_borrow(|l| l.contains_key(&(ChatId("c".into()), ts)))
    }

    /// A list asked for before the user left a thread keeps it out; one asked for after that
    /// has the word, and a thread in it is followed again.
    #[test]
    fn a_list_from_before_the_departure_does_not_bring_the_thread_back() {
        LOADS.set(3);
        LEFT.with_borrow_mut(|l| {
            l.clear();
            // Left while load 3 was out, and before load 2.
            l.insert((ChatId("c".into()), 1), 3);
            l.insert((ChatId("c".into()), 2), 1);
        });
        let mut list = vec![thread(1), thread(2), thread(5)];
        settle_left(&mut list, 3);
        assert_eq!(list.iter().map(|t| t.parent.ts).collect::<Vec<_>>(), [2, 5]);
        assert!(left(1) && !left(2));
        // A later list (or the backend's own, checked as it was sent) settles the first one too.
        let mut list = vec![thread(1)];
        settle_left(&mut list, u64::MAX);
        assert_eq!(list.len(), 1);
        assert!(!left(1));
    }
}

//! Threads: the thread pane, its replies, and the followed threads of the "Threads" view.

use leptos::prelude::*;
use leptos::task::spawn_local;
use mostik_core::*;

use crate::app::Ctx;
#[cfg(doc)]
use crate::bridge::LiveEvent;
use crate::bridge::{self, HistoryPage, Page};
use crate::i18n::tr;

use super::chats::{Done, connection_mark, is_deleted, load_latest, older_retry_pause, reacted_since, reactions_mark};
use super::failed;
use super::nav::Spot;
use super::snapshot::in_sight;
use super::thread_pages::{End, ThreadPages, covered, merge_replies, to_evict, total};
use super::unread::{self, Mark};

/// A thread: its chat and the message it is under.
pub type Thread = (ChatId, Timestamp);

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
    /// The number of the last load of a thread's replies ([`ThreadPages`]).
    static LOAD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The number of the last thread opened: a jump to a reply on its way ends with the next one.
    static OPENED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The reply a jump on its way is to show, and its thread: what the pane shows meanwhile is not
    /// what the user has come to read.
    static AWAITED: std::cell::RefCell<Option<(Thread, Timestamp)>> = const { std::cell::RefCell::new(None) };
    /// Where the thread opened is on its way to, when not to a reply jumped to.
    static GOING: std::cell::Cell<Option<Goal>> = const { std::cell::Cell::new(None) };
    /// The thread the user has opened at its first new reply: read once they come to the latest ones,
    /// whatever the setting, as one that opens at those is.
    static TO_READ: std::cell::RefCell<Option<Thread>> = const { std::cell::RefCell::new(None) };
    /// The end of the last load of the followed-thread list ([`load_threads`]).
    static LISTED: std::cell::RefCell<std::rc::Rc<Done>> = std::cell::RefCell::default();
    /// Chats the user has left this session, and how many times: a list of threads asked for before
    /// may have theirs still ([`drop_departed`]).
    static GONE: std::cell::RefCell<std::collections::HashMap<ChatId, u64>> = Default::default();
    /// The load of each thread's latest page on its way ([`load_latest_replies`]).
    static LATEST: std::cell::RefCell<std::collections::HashMap<Thread, LatestLoad>> = Default::default();
}

/// A load of a thread's latest page on its way: the connection it was asked over, whether the user
/// has opened the thread meanwhile, and the end that everyone waiting for the page waits for.
struct LatestLoad {
    connection: u64,
    by_user: bool,
    done: std::rc::Rc<Done>,
}

/// How many threads [`Ctx::thread_pages`] has; then one goes for each that comes ([`to_evict`]).
const PAGES_MAX: usize = 200;

fn next_load() -> u64 {
    LOAD.set(LOAD.get() + 1);
    LOAD.get()
}

/// The connection is new: pushes may have been missed, every thread's latest replies are asked for
/// again, and those loaded so far are not taken to go on with what comes now.
pub(super) fn forget_loaded(c: Ctx) {
    c.thread_pages.update(|all| {
        c.snap.with_untracked(|s| {
            for ((chat, parent), pages) in all.iter_mut() {
                pages.cut(|| {
                    s.messages
                        .iter()
                        .filter(|m| m.chat_id == *chat && m.thread_parent == Some(*parent))
                        .map(|m| m.ts)
                        .max()
                });
            }
        })
    });
}

/// Chat `id` is gone with its messages: nothing of its threads is loaded, and none is followed.
pub(super) fn forget_chat(c: Ctx, id: &ChatId) {
    forget_threads(c, |(chat, _)| chat == id);
    GONE.with_borrow_mut(|gone| *gone.entry(id.clone()).or_default() += 1);
    c.threads.try_maybe_update(|list| {
        let before = list.len();
        list.retain(|t| &t.parent.chat_id != id);
        (list.len() != before, ())
    });
}

/// Whether the user has left chat `id` this session and is not back in it.
pub(super) fn departed(s: &Snapshot, id: &ChatId) -> bool {
    s.chat(id).is_none() && departures(id) > 0
}

/// How many times the user has left chat `id` this session: what was asked for before the last one is
/// not for a chat joined again.
pub(super) fn departures(id: &ChatId) -> u64 {
    GONE.with_borrow(|gone| gone.get(id).copied().unwrap_or(0))
}

/// Takes the threads of chats the user has left out of a list from the backend.
fn drop_departed(s: &Snapshot, threads: &mut Vec<FollowedThread>) {
    threads.retain(|t| !departed(s, &t.parent.chat_id));
}

/// Message `parent` of chat `chat` is gone with the replies of its thread, if it had one.
pub(super) fn forget_thread(c: Ctx, chat: &ChatId, parent: Timestamp) {
    forget_threads(c, |(of, ts)| of == chat && *ts == parent);
}

/// A reply of the thread of message `parent` of chat `chat` was deleted: a count of its replies asked
/// for before that does not hold ([`total`]).
pub(super) fn reply_deleted(c: Ctx, chat: &ChatId, parent: Timestamp) {
    c.thread_pages.try_maybe_update(|all| {
        if let Some(pages) = all.get_mut(&(chat.clone(), parent)) {
            pages.reply_deleted();
        }
        // Nothing shown depends on it.
        (false, ())
    });
}

/// The number of the last deletion of a reply of thread `thread`.
fn deletions(c: Ctx, thread: &Thread) -> u64 {
    c.thread_pages
        .with_untracked(|all| all.get(thread).map_or(0, ThreadPages::deletions))
}

/// Nothing of the threads `gone` is loaded: the pages of them on their way are not taken, and no one
/// waits for them.
fn forget_threads(c: Ctx, gone: impl Fn(&Thread) -> bool) {
    c.thread_pages.try_maybe_update(|all| {
        let before = all.len();
        all.retain(|thread, _| !gone(thread));
        (all.len() != before, ())
    });
    let loads: Vec<_> = LATEST.with_borrow_mut(|l| l.extract_if(|thread, _| gone(thread)).collect());
    for (_, load) in loads {
        load.done.finish();
    }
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

/// Opens the thread of message `parent` of the current chat at its reply `ts` and calls `then` once
/// the reply is there to be shown: one no page has brought yet comes with a page from it on. Not if
/// it is gone or the page fails, nor if the user has gone elsewhere or jumped again meanwhile.
pub(super) fn open_thread_at(c: Ctx, parent: Timestamp, ts: Timestamp, then: impl FnOnce() + 'static) {
    // Not of a date, though the jump may have opened a stretch of history to reach the parent: the
    // user asked for the reply, and the thread stays as that stretch goes.
    let thread = open_pane(c, parent, false);
    let opened = OPENED.get();
    if !c.live || show_reply(c, &thread, ts) {
        load_opened(c, thread);
        return then();
    }
    AWAITED.set(Some((thread.clone(), ts)));
    let here = {
        let thread = thread.clone();
        move || jump_going(opened) && is_open(c, &thread)
    };
    let known = c
        .thread_pages
        .with_untracked(|all| all.get(&thread).is_some_and(ThreadPages::up_to_date));
    spawn_local(async move {
        // Once the jump is over, shown or not, the thread is read as any other.
        let over = || {
            if jump_going(opened) {
                AWAITED.set(None);
                read_shown(c);
            }
        };
        // It is mostly among the latest ones; with those there, it is not.
        if known {
            load_opened(c, thread.clone());
        } else {
            load_latest_replies(c, thread.clone(), true).await;
        }
        while here() && !show_reply(c, &thread, ts) {
            // The replies before it come as the pane, at the top of the page, asks for them.
            let asked = Asked::new(c, &thread, Page::After(ts.saturating_sub(1)));
            let page = asked.answer(&thread).await;
            match (page, jump_answer(here(), asked.up_to_date())) {
                (_, Answer::Dropped) => return over(),
                (Err(e), _) => {
                    over();
                    return failed(c, tr().err_jump_message, e);
                }
                (Ok(_), Answer::AskAgain) => {}
                (Ok(page), Answer::Counts) => {
                    take_page(c, &thread, &asked, page);
                    break;
                }
            }
        }
        let shown = here() && show_reply(c, &thread, ts);
        over();
        if shown {
            then();
        }
    });
}

/// A jump to a reply on its way is dropped: another one, to any message, takes its place, or the
/// user leaves the chat, even to come back to the same thread.
pub(super) fn drop_jump() {
    OPENED.set(OPENED.get() + 1);
    AWAITED.set(None);
    GOING.set(None);
    TO_READ.set(None);
}

/// Whether the jump that opened thread number `opened` ([`OPENED`]) is still on its way.
fn jump_going(opened: u64) -> bool {
    OPENED.get() == opened
}

/// What becomes of the page a jump to a reply asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Answer {
    Counts,
    AskAgain,
    Dropped,
}

/// The page a jump asked for has come: it counts while the jump is still `going` in the thread open,
/// else it is not put in, since the page of a later jump may be newer and have fewer replies (one was
/// deleted). Asked for over a connection lost since (not `up_to_date`), it is asked for again.
fn jump_answer(going: bool, up_to_date: bool) -> Answer {
    match (going, up_to_date) {
        (false, _) => Answer::Dropped,
        (true, false) => Answer::AskAgain,
        (true, true) => Answer::Counts,
    }
}

/// Has the pane show the stretch of replies with message `ts` of thread `thread` in it, if it is
/// loaded: a reply, or the parent, which always shows. Returns whether it is.
fn show_reply(c: Ctx, thread: &Thread, ts: Timestamp) -> bool {
    let (chat, parent) = thread;
    if ts == *parent {
        return true;
    }
    let there = c.snap.with_untracked(|s| {
        s.messages
            .iter()
            .any(|m| m.chat_id == *chat && m.ts == ts && m.thread_parent == Some(*parent))
    });
    // One that came by push with replies missing before it is in no stretch till its page comes.
    let shown = there
        && c.thread_pages
            .try_maybe_update(|all| match all.get_mut(thread) {
                Some(pages) if pages.has(ts) => {
                    pages.show(Some(ts));
                    (true, true)
                }
                pages => (false, pages.is_none_or(|pages| pages.shows(ts))),
            })
            .unwrap_or(false);
    if shown {
        // The user is at it from now on, not where the pane still is: the latest page may come
        // before the pane has moved.
        super::nav::keep_thread_spot(chat, *parent, Spot::At(ts, 0.0));
    }
    shown
}

/// Shows the thread of message `parent` of the current chat in the right pane, opened from a
/// stretch of history when `on_date`, and loads its replies. Open already, it stays where it is, or
/// goes on to where it was on its way (a double click).
fn show_thread(c: Ctx, parent: Timestamp, on_date: bool) {
    let thread = (c.current.get_untracked(), parent);
    let same = c.thread.get_untracked() == Some(parent);
    let goal = match awaited(&thread) {
        Some(_) if same => Some(GOING.get().unwrap_or_else(|| goal(c, &thread))),
        _ => (!same).then(|| goal(c, &thread)),
    };
    open_pane(c, parent, on_date);
    match goal.filter(|_| c.live) {
        Some(goal) => {
            let by_user = !take_restored(&thread);
            go_to(c, thread, goal, Some(by_user));
        }
        None => load_opened(c, thread),
    }
}

/// Where a thread shows as it opens.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Goal {
    /// Where the user left it: this reply this far below the top of the view.
    Left(Timestamp, f64),
    /// At the first new reply.
    New(Mark),
    /// At its start: the user does not follow it, so how far they have read it is not known.
    Start,
    Bottom,
}

/// Where thread `thread` is to show: where the user left it this session, if not at its bottom; else at
/// the first new reply.
fn goal(c: Ctx, thread: &Thread) -> Goal {
    let (chat, parent) = thread;
    let left = super::nav::thread_spot(chat, *parent);
    if let Some(Spot::At(ts, offset)) = left {
        return Goal::Left(ts, offset);
    }
    if let Some(mark) = untrack(|| unread::new_mark(c, &(chat.clone(), Some(*parent)))) {
        return Goal::New(mark);
    }
    // With no list of them (not come yet, or not at all) it may well be one the user follows.
    let followed = c.threads.with_untracked(|list| {
        list.is_empty() || list.iter().any(|t| t.parent.chat_id == *chat && t.parent.ts == *parent)
    });
    if left.is_some() || followed || !has_replies(c, thread) {
        Goal::Bottom
    } else {
        Goal::Start
    }
}

/// Has the pane of thread `thread`, which is open, show its first new reply.
pub(super) fn go_to_new(c: Ctx, thread: Thread, mark: Mark) {
    go_to(c, thread, Goal::New(mark), None);
}

/// Has the pane of thread `thread`, which is open, go to `goal`, with the replies there loaded. With
/// `opened` the thread has just been opened (by the user or not) and its latest replies are loaded
/// first, as [`load_thread`] does.
fn go_to(c: Ctx, thread: Thread, goal: Goal, opened: Option<bool>) {
    let parent = thread.1;
    if matches!(goal, Goal::New(_)) && opened == Some(true) {
        TO_READ.set(Some(thread.clone()));
    }
    let from = match goal {
        Goal::Left(ts, _) => ts,
        Goal::New(mark) => mark.ts.max(parent).saturating_add(1),
        Goal::Start | Goal::Bottom => parent.saturating_add(1),
    };
    if goal == Goal::Bottom || settle(c, &thread, goal, from) {
        if goal == Goal::Bottom {
            super::nav::keep_thread_spot(&thread.0, parent, Spot::Bottom);
        }
        c.thread_place.set(Some(thread.clone()));
        if let Some(by_user) = opened {
            spawn_local(load_latest_replies(c, thread, by_user));
        }
        return;
    }
    // What the pane shows till then is not what the user has come to read.
    AWAITED.set(Some((thread.clone(), from)));
    GOING.set(Some(goal));
    let number = OPENED.get();
    spawn_local(async move {
        let here = || jump_going(number) && is_open(c, &thread);
        if let Some(by_user) = opened {
            load_latest_replies(c, thread.clone(), by_user).await;
        }
        // Mostly they are among the latest ones; else they are a stretch of their own. Not after a
        // failure, which has been told.
        let up_to_date = c
            .thread_pages
            .with_untracked(|all| all.get(&thread).is_some_and(ThreadPages::up_to_date));
        let mut settled = here() && settle(c, &thread, goal, from);
        while here() && !settled && up_to_date {
            let asked = Asked::new(c, &thread, Page::After(from.saturating_sub(1)));
            let page = asked.answer(&thread).await;
            match (page, jump_answer(here(), asked.up_to_date())) {
                (_, Answer::Dropped) => break,
                (Err(e), _) => {
                    leptos::logging::warn!("thread page: {e}");
                    break;
                }
                (Ok(_), Answer::AskAgain) => {}
                (Ok(page), Answer::Counts) => {
                    take_page(c, &thread, &asked, page);
                    settled = settle(c, &thread, goal, from);
                    break;
                }
            }
        }
        if jump_going(number) {
            AWAITED.set(None);
            GOING.set(None);
            // Not there, the pane shows the latest replies with those to read not loaded: they are not
            // read for that, and the bar leads to them.
            if settled {
                c.thread_place.set(Some(thread));
                // Gone to from further up, they are read as the user gets to the last of them.
                if opened.is_some() {
                    read_shown(c);
                } else {
                    read_shown_end(c);
                }
            }
        }
    });
}

/// Has the pane show the replies of thread `thread` from time `from` on, if they are loaded, and keeps
/// where `goal` is among them as its place. Returns whether they are.
fn settle(c: Ctx, thread: &Thread, goal: Goal, from: Timestamp) -> bool {
    let (chat, parent) = thread;
    let loaded = c
        .thread_pages
        .try_maybe_update(|all| match all.get_mut(thread) {
            Some(pages) if pages.has(from) => {
                let moved = !pages.shows(from);
                pages.show(Some(from));
                (moved, true)
            }
            _ => (false, false),
        })
        .unwrap_or(false);
    if !loaded {
        return false;
    }
    let spot = match goal {
        Goal::Left(ts, offset) => Spot::At(ts, offset),
        Goal::New(mark) => {
            unread::first_in_thread(c, thread, mark).map_or(Spot::Bottom, |ts| Spot::At(ts, unread::BELOW_TOP))
        }
        Goal::Start => Spot::At(*parent, unread::BELOW_TOP),
        Goal::Bottom => Spot::Bottom,
    };
    super::nav::keep_thread_spot(chat, *parent, spot);
    true
}

/// Shows the thread of message `parent` of the current chat in the right pane, with the replies
/// loaded: the latest ones, or where it was if it is open already.
fn open_pane(c: Ctx, parent: Timestamp, on_date: bool) -> Thread {
    drop_jump();
    let thread = (c.current.get_untracked(), parent);
    let same = c.thread.get_untracked() == Some(parent);
    super::dates::thread_opened(&thread.0, parent, on_date, same);
    super::nav::show_thread(c, parent);
    if !same {
        show_latest_replies(c, &thread);
    }
    thread
}

/// Loads the latest replies of thread `thread`, which the user has just opened, or which opens again
/// at start.
fn load_opened(c: Ctx, thread: Thread) {
    let (id, parent) = thread;
    if !c.live {
        return read_thread(c, id, parent);
    }
    let by_user = !take_restored(&(id.clone(), parent));
    load_thread(c, id, parent, by_user);
}

/// Whether thread `thread` opens again at start ([`RESTORED`]): once.
fn take_restored(thread: &Thread) -> bool {
    RESTORED.with_borrow_mut(|r| r.take_if(|restored| restored == thread).is_some())
}

/// The pane shows the latest replies of thread `thread` loaded, not a stretch of older ones.
fn show_latest_replies(c: Ctx, thread: &Thread) {
    c.thread_pages.try_maybe_update(|all| {
        let away = all.get_mut(thread).filter(|pages| !pages.at_latest());
        let changed = away.is_some();
        if let Some(pages) = away {
            pages.show(None);
        }
        (changed, ())
    });
}

/// A reply is being sent to thread `thread` of chat `chat`: it shows at the bottom, with the latest
/// ones, so a stretch of older replies gives way to them.
pub(super) fn to_latest_for(c: Ctx, chat: &ChatId, thread: Option<Timestamp>) {
    if let Some(parent) = thread {
        show_latest_replies(c, &(chat.clone(), parent));
        read_shown(c);
    }
}

/// The thread of message `parent` comes back with its chat `id`, as the user left it. Pushes kept
/// its replies up to date meanwhile, unless they were never loaded over this connection (a
/// reconnection, a load that failed): then they are asked for again. It is read as its chat is
/// once it shows (`chats::front_changed`), not here: another thread may open in its place (a reply
/// jumped to).
pub(super) fn restore_thread(c: Ctx, id: ChatId, parent: Timestamp) {
    let thread = (id, parent);
    if !c.live {
        return;
    }
    let loaded = c
        .thread_pages
        .with_untracked(|all| all.get(&thread).is_some_and(ThreadPages::up_to_date));
    // Left at its bottom, it shows the first of the replies that came meanwhile.
    match goal(c, &thread) {
        goal @ Goal::New(_) => go_to(c, thread, goal, (!loaded).then_some(false)),
        _ if !loaded => load_thread(c, thread.0, parent, false),
        _ => {}
    }
}

/// Whether the pane of thread `thread` has the latest replies in it: the new ones are there to be
/// read. Not while it shows a stretch of older ones or a jump is on its way to a reply not among
/// those shown, nor before the latest page has come over this connection. The demo has them all.
fn at_latest(c: Ctx, thread: &Thread) -> bool {
    if !c.live {
        return true;
    }
    let awaited = awaited(thread);
    c.thread_pages.with_untracked(|all| {
        all.get(thread)
            .is_some_and(|pages| pages.shows_present() && awaited.is_none_or(|ts| pages.shows(ts)))
    })
}

/// The reply of thread `thread` a jump on its way is to show.
fn awaited(thread: &Thread) -> Option<Timestamp> {
    AWAITED.with_borrow(|a| a.as_ref().filter(|(of, _)| of == thread).map(|(_, ts)| *ts))
}

/// The thread in front of the user, shown again (back in its chat or window, a profile or the
/// details over it closed) or come to its latest replies, is read as its chat is, if it has unread
/// ones.
pub(super) fn read_shown(c: Ctx) {
    let Some(parent) = super::nav::visible_thread(c) else {
        return;
    };
    let id = c.current.get_untracked();
    let unread = c.threads.with_untracked(|l| {
        l.iter()
            .any(|t| t.parent.chat_id == id && t.parent.ts == parent && t.unread > 0)
    });
    let thread = (id.clone(), parent);
    if !at_latest(c, &thread) {
        return;
    }
    let opened = TO_READ.with_borrow(|t| t.as_ref() == Some(&thread));
    if unread && (opened || c.settings.with_untracked(|s| s.mark_read_on_open)) && in_sight() {
        read_thread(c, id, parent);
    }
}

/// The same once the user is at the bottom of the thread, or while it has not been read since they opened
/// it: what comes while they are further up stays unread till they get to it.
pub(super) fn read_shown_end(c: Ctx) {
    let thread = super::nav::visible_thread(c).map(|parent| (c.current.get_untracked(), parent));
    let to_read = |thread: &Thread| TO_READ.with_borrow(|t| t.as_ref() == Some(thread));
    if thread.is_some_and(|thread| super::nav::thread_at_end(&thread.0, thread.1) || to_read(&thread)) {
        read_shown(c);
    }
}

/// Whether the right pane shows the thread of message `parent` of chat `id`.
fn shows(c: Ctx, id: &ChatId, parent: Timestamp) -> bool {
    c.current.with_untracked(|cur| cur == id) && super::nav::visible_thread(c) == Some(parent)
}

/// Whether thread `thread` is the one open, shown or with a profile or the details over it.
fn is_open(c: Ctx, (chat, parent): &Thread) -> bool {
    c.current.with_untracked(|cur| cur == chat) && c.thread.get_untracked() == Some(*parent)
}

/// A page of a thread's replies being asked for, with what its answer is put together with.
struct Asked {
    page: Page,
    /// The replies there when the page is asked for: what changed or came meanwhile stays.
    had: std::collections::HashMap<Timestamp, Message>,
    reactions: u64,
    connection: u64,
    deletions: u64,
}

impl Asked {
    fn new(c: Ctx, thread: &Thread, page: Page) -> Self {
        let (chat, parent) = thread;
        let had = c.snap.with_untracked(|s| {
            s.messages
                .iter()
                .filter(|m| m.chat_id == *chat && m.thread_parent == Some(*parent))
                .map(|m| (m.ts, m.clone()))
                .collect()
        });
        Self {
            page,
            had,
            reactions: reactions_mark(),
            connection: connection_mark(),
            deletions: deletions(c, thread),
        }
    }

    async fn answer(&self, (chat, parent): &Thread) -> Result<HistoryPage, String> {
        bridge::history(&chat.0, self.page, Some(*parent), None).await
    }

    /// Whether the connection the page was asked for over is still there. The answer is not taken
    /// otherwise: pushes may have been missed since, and newer pages may have come.
    fn up_to_date(&self) -> bool {
        self.connection == connection_mark()
    }
}

/// Puts a page of the replies of thread `thread` in, asked for over this connection. One that was
/// asked for before the thread was closed, or at another place in it, is as good: it says itself
/// which replies it has.
fn take_page(c: Ctx, thread: &Thread, asked: &Asked, page: HistoryPage) {
    let (id, parent) = thread;
    let new = covered(asked.page, &page);
    // None when the thread is gone meanwhile with its parent or its chat.
    let Some(whole) = c
        .thread_pages
        .try_update(|all| {
            all.get_mut(thread).map(|pages| {
                pages.join(new);
                pages.whole()
            })
        })
        .flatten()
    else {
        return;
    };
    let deleted = c.deleted.get_untracked();
    // Only a page up to the present tells the replies that came since from those counted.
    let told = page.replies.filter(|_| new.to == Timestamp::MAX);
    let newest = page.newest;
    let raced = asked.deletions != deletions(c, thread);
    let mut last = None;
    let mut summary = None;
    c.snap.update(|s| {
        s.learn_users(page.users);
        let now: Vec<Message> = s
            .messages
            .extract_if(.., |m| m.chat_id == *id && m.thread_parent == Some(*parent))
            .collect();
        let replies = merge_replies(
            page.messages,
            page.newest,
            new,
            now,
            &asked.had,
            &deleted,
            &reacted_since(asked.reactions),
        );
        if new.to == Timestamp::MAX {
            last = replies.iter().max_by_key(|m| m.ts).map(|m| (m.ts, m.seq_no));
        }
        // A thread loaded whole gives the exact reply count, without the deleted replies
        // Telemost's count still has; with those that came since. Of a longer one the latest page
        // says it: the parent, older than the feed loaded, may be from before a reconnection.
        let count = total(whole, told, raced, newest, &replies);
        let loaded = replies.len() as u32;
        s.messages.extend(replies);
        let participants = s.thread_participants(id, *parent);
        if let Some(p) = s.messages.iter_mut().find(|m| m.chat_id == *id && m.ts == *parent) {
            // Its first replies may have come while offline.
            if p.thread.is_none()
                && let Some((ts, _)) = last
            {
                p.thread = Some(ThreadSummary {
                    reply_count: loaded,
                    last_reply_ts: ts,
                    participants: vec![],
                });
            }
            if let Some(t) = p.thread.as_mut() {
                if !participants.is_empty() {
                    t.participants = participants;
                }
                if let Some(n) = count {
                    t.reply_count = n;
                }
                if let Some((ts, _)) = last {
                    t.last_reply_ts = t.last_reply_ts.max(ts);
                }
                summary = Some(t.clone());
            }
        }
    });
    c.threads.try_maybe_update(|list| {
        let Some(t) = list
            .iter_mut()
            .find(|t| t.parent.chat_id == *id && t.parent.ts == *parent)
        else {
            return (false, ());
        };
        if let Some((ts, seq)) = last.filter(|(ts, _)| *ts >= t.last_ts) {
            (t.last_ts, t.last_seq) = (ts, seq.max(t.last_seq));
        }
        if summary.is_some() {
            t.parent.thread = summary;
        }
        (true, ())
    });
}

/// Loads the latest replies of the open thread of message `parent` in chat `id` and marks it read:
/// at once if the user has opened it, else as the chat would be.
pub(super) fn load_thread(c: Ctx, id: ChatId, parent: Timestamp, by_user: bool) {
    spawn_local(load_latest_replies(c, (id, parent), by_user));
}

/// [`load_thread`]. One load per thread at a time, as of a chat's latest page
/// ([`load_latest`]): a call while one is on its way waits for it, and after a reconnection the
/// page is asked for again, for everyone waiting. Returns once the page is in, has failed or the
/// thread is gone.
async fn load_latest_replies(c: Ctx, thread: Thread, by_user: bool) {
    let (done, joined) = LATEST.with_borrow_mut(|l| join_load(l, &thread, connection_mark(), by_user));
    if joined {
        return done.wait().await;
    }
    make_room(c, &thread);
    let (asked, page) = loop {
        let number = next_load();
        c.thread_pages
            .update(|all| all.entry(thread.clone()).or_default().begin_latest(number));
        let asked = Asked::new(c, &thread, Page::Latest);
        let page = asked.answer(&thread).await;
        let taken = c
            .thread_pages
            .try_update(|all| all.get_mut(&thread).is_some_and(|pages| pages.finish_latest(number)))
            .unwrap_or(false);
        // Asked for again by another call after a reconnection, or the thread is gone.
        if !taken {
            return done.wait().await;
        }
        if asked.up_to_date() {
            break (asked, page);
        }
        LATEST.with_borrow_mut(|l| join_load(l, &thread, connection_mark(), by_user));
    };
    let by_user = LATEST
        .with_borrow_mut(|l| l.remove(&thread))
        .map_or(by_user, |load| load.by_user);
    match page {
        Ok(page) => take_latest(c, thread, &asked, page, by_user),
        // Nothing is missing: a thread is opened to write its first reply too, and what Telemost
        // answers for one that is not there yet may be no page.
        Err(e) if !has_replies(c, &thread) => leptos::logging::warn!("thread: {e}"),
        Err(e) => failed(c, tr().err_thread, e),
    }
    done.finish();
}

/// Joins the load of thread `thread`'s latest page on its way in `loads`, asked for over connection
/// `connection`, or begins one. Returns its end and whether to wait for it; else the page is to be
/// asked for: there is no load, or it is of a connection lost since.
fn join_load(
    loads: &mut std::collections::HashMap<Thread, LatestLoad>,
    thread: &Thread,
    connection: u64,
    by_user: bool,
) -> (std::rc::Rc<Done>, bool) {
    let Some(load) = loads.get_mut(thread) else {
        let done = std::rc::Rc::new(Done::default());
        let load = LatestLoad {
            connection,
            by_user,
            done: done.clone(),
        };
        loads.insert(thread.clone(), load);
        return (done, false);
    };
    load.by_user |= by_user;
    let joined = load.connection == connection;
    load.connection = connection;
    (load.done.clone(), joined)
}

/// Makes room in [`Ctx::thread_pages`] for thread `thread`: the one loaded longest ago goes with its
/// replies, not the one open nor one left open in its chat.
fn make_room(c: Ctx, thread: &Thread) {
    let old = c.thread_pages.with_untracked(|all| {
        if all.len() < PAGES_MAX || all.contains_key(thread) {
            return None;
        }
        to_evict(all, |t| is_open(c, t) || super::nav::left_thread(&t.0) == Some(t.1))
    });
    if let Some((chat, parent)) = old {
        forget_thread(c, &chat, parent);
        c.snap.try_maybe_update(|s| (forget_replies(s, &chat, parent), ()));
    }
}

/// The replies loaded of the thread of message `parent` of chat `chat` go; its parent keeps their
/// count. Returns whether there were any.
fn forget_replies(s: &mut Snapshot, chat: &ChatId, parent: Timestamp) -> bool {
    let before = s.messages.len();
    s.messages
        .retain(|m| m.thread_parent != Some(parent) || &m.chat_id != chat);
    s.messages.len() != before
}

/// Whether thread `thread` has replies, as far as known: loaded ones, or by its parent's count.
fn has_replies(c: Ctx, (chat, parent): &Thread) -> bool {
    c.snap.with_untracked(|s| {
        s.messages.iter().any(|m| {
            m.chat_id == *chat
                && (m.thread_parent == Some(*parent)
                    || (m.ts == *parent && m.thread.as_ref().is_some_and(|t| t.reply_count > 0)))
        })
    })
}

/// The latest page of thread `thread` is in: it is put in, and the thread read if it is to be.
fn take_latest(c: Ctx, thread: Thread, asked: &Asked, page: HistoryPage, by_user: bool) {
    take_page(c, &thread, asked, page);
    // A page that does not reach back to the replies the user is at (many came while offline) is a
    // stretch of its own: theirs stays, and the ones in between come as they scroll on.
    let (id, parent) = thread;
    let spot = super::nav::thread_spot(&id, parent);
    c.thread_pages.update(|all| {
        if let Some(pages) = all.get_mut(&(id.clone(), parent)) {
            pages.stay(spot);
        }
    });
    // The open thread is read, as in Slack. One opened again at start or loaded again after a
    // reconnection, as the chat: with the window in sight and the setting on, else when it comes
    // into sight. Not one the user has left meanwhile, or that a profile or the details cover: it
    // is read when it shows again; nor one showing older replies, till it comes to the latest.
    let unread = c.threads.with_untracked(|list| {
        list.iter()
            .any(|t| t.parent.chat_id == id && t.parent.ts == parent && t.unread > 0)
    });
    let latest = at_latest(c, &(id.clone(), parent));
    let seen = || in_sight() && super::nav::thread_at_end(&id, parent);
    let read = by_user || (c.settings.with_untracked(|s| s.mark_read_on_open) && seen());
    if unread && latest && read && shows(c, &id, parent) {
        read_thread(c, id, parent);
    }
}

/// Loads the next page of replies at end `end` of those the open thread shows, if some are missing
/// there: as the user scrolls near that end, or the replies do not fill the pane. One load at a
/// time at each end.
pub fn load_replies(c: Ctx, end: End) {
    let Some(parent) = c.thread.get_untracked() else {
        return;
    };
    if !c.live || !c.online.get_untracked() {
        return;
    }
    let thread = (c.current.get_untracked(), parent);
    let number = next_load();
    let begun = c
        .thread_pages
        .try_maybe_update(|all| {
            let begun = all.get_mut(&thread).is_some_and(|pages| pages.begin(end, number));
            (begun, begun)
        })
        .unwrap_or(false);
    if begun {
        ask_replies(c, thread, end, number, 0);
    }
}

/// Asks for the next page at end `end` of thread `thread` for load `number`, after `fails` failures
/// in a row: again after a pause if it fails, as older pages of a feed are, while the thread is open.
fn ask_replies(c: Ctx, thread: Thread, end: End, number: u64, fails: u32) {
    let finish = move |thread: &Thread| {
        c.thread_pages.update(|all| {
            if let Some(pages) = all.get_mut(thread) {
                pages.finish(end, number);
            }
        })
    };
    // Where the replies shown end now: a page that came meanwhile may have moved that.
    let next = c.thread_pages.with_untracked(|all| {
        let pages = all.get(&thread).filter(|pages| pages.going(end, number));
        pages.and_then(|pages| pages.next(end))
    });
    let Some(page) = next.filter(|_| is_open(c, &thread)) else {
        return finish(&thread);
    };
    let asked = Asked::new(c, &thread, page);
    spawn_local(async move {
        match asked.answer(&thread).await {
            // Not for a load that has ended meanwhile: the connection was lost, and newer pages may
            // have come since, or the thread is gone with its parent.
            Ok(page) => {
                let going = c
                    .thread_pages
                    .with_untracked(|all| all.get(&thread).is_some_and(|pages| pages.going(end, number)));
                if going {
                    take_page(c, &thread, &asked, page);
                    finish(&thread);
                    // It may have met the latest replies, which the thread was opened for.
                    read_shown_end(c);
                }
            }
            // No toast: the spinner stays while the page is asked for again.
            Err(e) => {
                leptos::logging::warn!("thread page: {e}");
                let fails = fails + 1;
                set_timeout(
                    move || ask_replies(c, thread, end, number, fails),
                    older_retry_pause(fails),
                );
            }
        }
    });
}

/// The thread list carries Muted. A synced setting can also silence personal mentions. The threads of
/// chats left meanwhile go, and those whose parent was deleted meanwhile.
fn apply_thread_settings(c: Ctx, threads: &mut Vec<FollowedThread>) {
    c.snap.with_untracked(|s| {
        drop_departed(s, threads);
        c.deleted.with_untracked(|deleted| {
            threads.retain(|t| !is_deleted(deleted, &t.parent));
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
                        seen_ts: 0,
                    })
                })
                .collect()
        });
        c.threads.set(list);
        return;
    }
    let load = LOADS.get() + 1;
    LOADS.set(load);
    let done = std::rc::Rc::new(Done::default());
    LISTED.set(done.clone());
    spawn_local(async move {
        match bridge::followed_threads().await {
            Ok(mut t) => {
                c.snap.try_maybe_update(|s| (s.learn_users(t.users), ()));
                settle_left(&mut t.threads, load);
                apply_thread_settings(c, &mut t.threads);
                c.threads.set(t.threads);
            }
            Err(e) => leptos::logging::warn!("threads: {e}"),
        }
        done.finish();
    });
}

/// Waits for the followed-thread list on its way ([`load_threads`]): where a thread opens goes by it.
pub(super) async fn listed() {
    let done = LISTED.with_borrow(|l| l.clone());
    done.wait().await;
}

/// Takes a freshly fetched thread list. A thread that got replies since the fetch went out
/// keeps its newer local state; one only known locally (just replied in) stays.
pub(super) fn merge_threads(c: Ctx, mut fresh: Vec<FollowedThread>) {
    // The backend checks the list against the threads left on its connection as it sends it:
    // it is newer than any departure the UI has seen.
    settle_left(&mut fresh, u64::MAX);
    apply_thread_settings(c, &mut fresh);
    c.threads.try_maybe_update(|list| (merge_thread_list(list, fresh), ()));
}

fn merge_thread_list(list: &mut Vec<FollowedThread>, mut out: Vec<FollowedThread>) -> bool {
    let same =
        |a: &FollowedThread, b: &FollowedThread| a.parent.chat_id == b.parent.chat_id && a.parent.ts == b.parent.ts;
    for t in &mut out {
        if let Some(old) = list.iter().find(|o| same(o, t))
            && old.last_ts > t.last_ts
        {
            t.personal_mentions
                .extend(old.personal_mentions.iter().filter(|&&ts| ts > t.last_ts));
            if old.unread == 0 {
                t.personal_mentions.clear();
            }
            (t.unread, t.last_ts, t.last_seq) = (old.unread, old.last_ts, old.last_seq);
            (t.seen_seq, t.seen_ts) = (old.seen_seq, old.seen_ts);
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
    if *list == out {
        return false;
    }
    *list = out;
    true
}

/// A new reply in the thread of message `parent`: the thread list follows it. Someone else's
/// reply is unread unless that thread is open in front of the user at its bottom, not further up nor at
/// a stretch of older ones, nor while a jump is on its way to a reply not shown yet. A thread not in the list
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
    let in_pane = c
        .thread_pages
        .with_untracked(|all| all.get(&key).is_none_or(|pages| pages.shows(m.ts)));
    let there = in_pane && (awaited(&key).is_none() || at_latest(c, &key));
    let read_on_open = c.settings.with_untracked(|s| s.mark_read_on_open);
    let at_end = !read_on_open || super::nav::thread_at_end(&m.chat_id, parent);
    let open = there && at_end && shows(c, &m.chat_id, parent) && in_sight();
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
                    seen_ts: 0,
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
    if read_now && read_on_open {
        read_thread(c, m.chat_id.clone(), parent);
    }
}

/// Marks a followed thread read up to its last known reply.
pub fn read_thread(c: Ctx, chat: ChatId, parent: Timestamp) {
    let mut last = None;
    TO_READ.with_borrow_mut(|t| _ = t.take_if(|(id, ts)| *id == chat && *ts == parent));
    unread::keep(c, (chat.clone(), Some(parent)));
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
/// Not one of a chat the user has left, nor one deleted since it was shown.
pub fn open_followed_thread(c: Ctx, parent: Message) {
    if c.snap.with_untracked(|s| departed(s, &parent.chat_id))
        || c.deleted.with_untracked(|deleted| is_deleted(deleted, &parent))
    {
        return;
    }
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
    // Not marked read while the "Threads" page covers it. The page keeps the parent of the thread
    // open (`dates::kept_parent`), unless it was deleted.
    if !c.live || super::chats::history_loaded(&parent.chat_id) {
        return;
    }
    spawn_local(async move { load_latest(c, &parent.chat_id).await });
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
            seen_ts: 0,
        }
    }

    #[test]
    fn a_thread_refresh_only_updates_a_changed_merge() {
        let fresh = thread(10);
        let newer = FollowedThread {
            unread: 2,
            last_ts: 40,
            last_seq: 2,
            ..fresh.clone()
        };
        let local = thread(20);
        let mut list = vec![newer.clone(), local.clone()];
        assert!(!merge_thread_list(&mut list, vec![fresh.clone()]));
        assert_eq!(list, [newer.clone(), local.clone()]);
        let newest = FollowedThread { last_ts: 50, ..fresh };
        assert!(merge_thread_list(&mut list, vec![newest.clone()]));
        assert_eq!(list, [newest, local]);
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

    /// A list asked for before the user left a chat does not bring its threads back; one of a chat
    /// the snapshot only does not have stays, and so do those of a chat the user is back in.
    #[test]
    fn threads_of_a_chat_left_stay_out_of_the_list() {
        let mut s = mostik_core::mock::demo(1_794_300_000_000_000);
        let general = s.chats.iter().position(|ch| ch.id.0 == "general").unwrap();
        let general = s.chats.remove(general);
        GONE.with_borrow_mut(|gone| gone.insert(general.id.clone(), 1));
        let of = |chat: &str, ts| {
            let mut t = thread(ts);
            t.parent.chat_id = ChatId(chat.into());
            t
        };
        let fetched = vec![of("general", 1), of("dev", 2), of("unlisted", 3)];
        let times = |list: &[FollowedThread]| list.iter().map(|t| t.parent.ts).collect::<Vec<_>>();
        let mut list = fetched.clone();
        drop_departed(&s, &mut list);
        assert_eq!(times(&list), [2, 3]);
        s.chats.push(general);
        let mut list = fetched;
        drop_departed(&s, &mut list);
        assert_eq!(times(&list), [1, 2, 3]);
    }

    /// A thread followed in a chat the chat list does not have goes when the user leaves the chat, and
    /// a list asked for before does not bring it back, nor does opening one still on screen.
    #[test]
    fn a_thread_of_an_unlisted_chat_goes_with_it() {
        let c = crate::ops::test_ctx();
        c.threads.set(vec![thread(10)]);
        let parent = thread(10).parent;
        assert!(c.snap.with_untracked(|s| s.chat(&parent.chat_id).is_none()));
        super::super::chats::drop_chat(c, &parent.chat_id);
        assert!(c.threads.with_untracked(Vec::is_empty));
        merge_threads(c, vec![thread(10)]);
        assert!(c.threads.with_untracked(Vec::is_empty));
        open_followed_thread(c, parent);
        assert!(c.thread.get_untracked().is_none() && c.snap.with_untracked(|s| s.messages.is_empty()));
    }

    /// A thread whose parent was deleted while a list of threads was on its way stays out, whichever
    /// way the list comes, and does not open from a card still on screen.
    #[test]
    fn a_thread_deleted_while_the_list_was_on_its_way_stays_out() {
        let c = crate::ops::test_ctx();
        let parent = thread(10).parent;
        super::super::snapshot::remove(c, &parent.chat_id, 10, None);
        let mut loaded = vec![thread(10), thread(20)];
        apply_thread_settings(c, &mut loaded);
        assert_eq!(loaded, [thread(20)]);
        merge_threads(c, vec![thread(10), thread(20)]);
        assert_eq!(c.threads.get_untracked(), [thread(20)]);
        open_followed_thread(c, parent);
        assert!(c.thread.get_untracked().is_none() && c.snap.with_untracked(|s| s.messages.is_empty()));
    }

    /// The latest replies count as shown only once they are: not before they have come, not over a
    /// connection lost, not while a jump to an older reply is on its way or shows it.
    #[test]
    fn a_thread_is_at_its_latest_replies_only_with_them_shown() {
        use super::super::thread_pages::Stretch;
        let mut c = crate::ops::test_ctx();
        c.live = true;
        let thread = (ChatId("c".into()), 10);
        let latest = || at_latest(c, &thread);
        let pages = |change: &dyn Fn(&mut ThreadPages)| {
            c.thread_pages
                .update(|all| change(all.entry(thread.clone()).or_default()))
        };
        assert!(!latest());
        pages(&|_| {});
        assert!(!latest());
        // A jump to an old reply: the latest page comes first, then that of the reply.
        AWAITED.set(Some((thread.clone(), 100)));
        pages(&|p| {
            p.join(Stretch {
                from: 500,
                to: Timestamp::MAX,
            })
        });
        assert!(!latest());
        pages(&|p| p.join(Stretch { from: 90, to: 200 }));
        pages(&|p| p.show(Some(100)));
        AWAITED.set(None);
        assert!(!latest());
        // Paged on to the latest.
        pages(&|p| p.join(Stretch { from: 201, to: 499 }));
        assert!(latest());
        // A jump to one among them.
        AWAITED.set(Some((thread.clone(), 600)));
        assert!(latest());
        drop_jump();
        // The connection is lost: what came meanwhile is not there.
        pages(&|p| p.cut(|| Some(700)));
        assert!(!latest());
    }

    /// A reply that comes while a jump to an old one is on its way stays unread, here and for
    /// Telemost; one that comes with the jump over, among the replies shown, is read.
    #[test]
    fn a_reply_during_a_jump_to_an_old_one_stays_unread() {
        use super::super::thread_pages::Stretch;
        let mut c = crate::ops::test_ctx();
        c.live = true;
        // Telemost would be told of a reply read: the tests have no backend for that, and a reply
        // marked read there would fail them.
        let telemost = |on: bool| c.settings.update(|s| s.mark_read_on_open = on);
        let key: Thread = (ChatId("c".into()), 10);
        c.snap.update(|s| s.me = UserId("me".into()));
        c.threads.set(vec![thread(10)]);
        c.current.set(key.0.clone());
        c.panes.set(vec![crate::app::Pane::Thread(10)]);
        let reply = |ts, seq_no| Message {
            author: UserId("anna".into()),
            thread_parent: Some(10),
            seq_no,
            ..thread(ts).parent
        };
        let unread = || c.threads.with_untracked(|l| (l[0].unread, l[0].seen_seq));
        // The latest page is in, that of the reply is not.
        let latest = Stretch {
            from: 500,
            to: Timestamp::MAX,
        };
        c.thread_pages
            .update(|all| all.entry(key.clone()).or_default().join(latest));
        AWAITED.set(Some((key.clone(), 100)));
        telemost(true);
        track_thread(c, &reply(600, 6), 10);
        assert_eq!(unread(), (1, None));
        drop_jump();
        telemost(false);
        track_thread(c, &reply(700, 7), 10);
        assert_eq!(unread().0, 0);
    }

    /// The replies of a thread evicted go, those of others and the parent with its count stay.
    #[test]
    fn an_evicted_thread_takes_its_replies_along() {
        let mut s = mostik_core::mock::demo(0);
        let message = |chat: &str, ts, parent| Message {
            chat_id: ChatId(chat.into()),
            thread_parent: parent,
            ..thread(ts).parent
        };
        let kept = [
            message("c", 1, None),
            message("c", 12, Some(2)),
            message("d", 13, Some(1)),
        ];
        s.messages = kept.to_vec();
        s.messages.insert(1, message("c", 10, Some(1)));
        s.messages.push(message("c", 11, Some(1)));
        assert!(forget_replies(&mut s, &ChatId("c".into()), 1));
        assert_eq!(s.messages, kept);
        assert!(!forget_replies(&mut s, &ChatId("c".into()), 1));
    }

    fn left(ts: Timestamp) -> bool {
        LEFT.with_borrow(|l| l.contains_key(&(ChatId("c".into()), ts)))
    }

    /// The latest page of a thread is asked for once, however many wait for it; after a
    /// reconnection, once more for all of them.
    #[test]
    fn one_load_of_the_latest_replies_at_a_time() {
        let mut loads = std::collections::HashMap::new();
        let (one, two) = ((ChatId("c".into()), 1), (ChatId("c".into()), 2));
        let (first, joined) = join_load(&mut loads, &one, 7, false);
        assert!(!joined);
        // Opened again meanwhile, now by the user: it is to be read.
        let (same, joined) = join_load(&mut loads, &one, 7, true);
        assert!(joined && std::rc::Rc::ptr_eq(&first, &same) && loads[&one].by_user);
        assert!(!join_load(&mut loads, &two, 7, false).1);
        let (again, joined) = join_load(&mut loads, &one, 8, false);
        assert!(!joined && std::rc::Rc::ptr_eq(&first, &again) && loads[&one].by_user);
        assert!(join_load(&mut loads, &one, 8, false).1);
    }

    /// A jump to a reply ends as the user leaves the chat, though the same thread is open again when
    /// its page comes.
    #[test]
    fn a_jump_does_not_outlive_leaving_the_chat() {
        let opened = OPENED.get();
        assert!(jump_going(opened));
        drop_jump();
        assert!(!jump_going(opened) && jump_going(OPENED.get()));
    }

    /// Two jumps ask for pages with the same replies: that of the first is not put in once the second
    /// is made, or it would bring back a reply the second page no longer has.
    #[test]
    fn the_page_of_a_jump_superseded_is_not_put_in() {
        let first = OPENED.get();
        assert_eq!(jump_answer(jump_going(first), true), Answer::Counts);
        assert_eq!(jump_answer(jump_going(first), false), Answer::AskAgain);
        drop_jump();
        let second = OPENED.get();
        assert_eq!(jump_answer(jump_going(second), true), Answer::Counts);
        assert_eq!(jump_answer(jump_going(first), true), Answer::Dropped);
        assert_eq!(jump_answer(jump_going(first), false), Answer::Dropped);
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

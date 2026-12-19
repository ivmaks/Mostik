//! Calls: starting one in a chat or with a person, bringing its window back, leaving it.

use leptos::prelude::*;
use leptos::task::spawn_local;
use mostik_core::*;

use crate::app::{CallInvite, ChatTab, Ctx, DetailsTab, Pane, Phase, ViewMode};
use crate::bridge;
use crate::i18n::tr;

use super::{failed, report};

thread_local! {
    /// How many times the user has moved on: see [`moved_on`].
    static MOVES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// How many times a call has opened or ended, or the session has changed (sign-in, sign-out):
    /// invitations under way are to the call and from the session they began in.
    static ERAS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The people being invited, by call window ([`bridge::CallInfo::generation`]): from picking
    /// them until their message is sent or has failed. They are neither offered nor sent another.
    static INVITING: std::cell::RefCell<std::collections::HashSet<(u64, UserId)>> = Default::default();
    /// What each "Invite" has failed to send so far, by person: one error does not hide another, also
    /// one that comes after the call is over.
    static FAILURES: std::cell::RefCell<std::collections::HashMap<u64, Vec<(String, String)>>> =
        Default::default();
    static BATCHES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// What each "Invite" still has on its way: its messages in the queue, and itself while it makes
    /// the direct chats. When nothing is, what it failed to send is forgotten.
    static PENDING: std::cell::RefCell<std::collections::HashMap<u64, usize>> = Default::default();
}

/// What marks a message in the queue as an invitation to a call: to whom, for which call window
/// and session, and which "Invite" it is of.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InviteTag {
    pub(super) call: u64,
    pub(super) era: u64,
    pub(super) me: UserId,
    pub(super) to: UserId,
    pub(super) name: String,
    pub(super) batch: u64,
}

/// The call and the session of now; [`ERAS`].
pub(crate) fn era() -> u64 {
    ERAS.get()
}

fn next_era() {
    ERAS.set(ERAS.get() + 1);
}

/// The user goes to another chat, view, pane, tab or message, a call opens or ends, they leave one
/// or sign out: an answer that "Invite" of the call window or a link waits for is for nobody any
/// more.
pub(super) fn moved_on() {
    MOVES.set(MOVES.get() + 1);
}

/// How many times the user has moved on so far: an answer asked for at one count is for nobody
/// at another.
pub(super) fn moves() -> u64 {
    MOVES.get()
}

/// Counts every change of where the user is, as it is made: a chat left and come back to is two.
/// A thread, profile or details opened in the chat, and its "Files" or "Pinned" tab, count too.
pub(super) fn count_moves(
    chat: RwSignal<ChatId>,
    view: RwSignal<ViewMode>,
    phase: RwSignal<Phase>,
    panes: RwSignal<Vec<Pane>>,
    tab: RwSignal<ChatTab>,
) {
    let count = ImmediateEffect::new_isomorphic(move || {
        chat.track();
        view.track();
        phase.track();
        panes.track();
        tab.track();
        moved_on();
    });
    let eras = ImmediateEffect::new_isomorphic(move || {
        phase.track();
        next_era();
    });
    on_cleanup(move || {
        count.dispose();
        eras.dispose();
    });
}

/// A call has opened, or the open one has ended.
pub(super) fn call_changed(c: Ctx, call: Option<bridge::CallInfo>) {
    moved_on();
    next_era();
    // Inviting to the call before has no call to invite to any more: what has not begun to go stays
    // so. What has (a message being sent, a direct chat being made) still says how it went.
    c.call_invite.set(None);
    super::messages::drop_invitations(c);
    INVITING.with_borrow_mut(|set| set.clear());
    if call.is_some() {
        c.notice.set(None);
    }
    c.call.set(call);
}

/// A call in a chat, like a Slack huddle: the chat meeting opens in the call window.
/// If this chat's call is already open, its window comes to the front.
pub fn start_call(c: Ctx, chat: ChatId) {
    if !c.live {
        return report(c, tr().only_in_app_calls.into());
    }
    if let Some(current) = c.call.get_untracked() {
        // One call at a time, as in Slack: bring the current one back instead.
        focus_call(c);
        if current.chat_id.as_ref() != Some(&chat) {
            report(c, tr().call_busy.into());
        }
        return;
    }
    let label = c.snap.with_untracked(|s| {
        s.chat(&chat).map_or_else(String::new, |ch| {
            let title = crate::app::display_title(s, ch);
            match ch.kind {
                ChatKind::Group { public: true } | ChatKind::Broadcast => format!("#{title}"),
                _ => title,
            }
        })
    });
    // The first call of a group call chat has no link in its notes: Telemost's report of the call
    // has it, or `create_meeting` finds it.
    let url = c
        .active_calls
        .with_untracked(|a| a.get(&chat).filter(|url| !url.is_empty()).cloned());
    c.notice.set(Some(tr().call_opening.into()));
    spawn_local(async move {
        if let Err(e) = bridge::start_call(&chat.0, &label, url.as_deref()).await {
            c.notice.set(None);
            failed(c, tr().err_call, e);
        }
    });
}

/// The call button of a chat whose call is already open, and the call bar in the sidebar: bring the
/// call window back.
pub fn focus_call(c: Ctx) {
    spawn_local(async move {
        if let Err(e) = bridge::focus_call().await {
            failed(c, tr().err_call, e);
        }
    });
}

/// "Leave" in the sidebar call bar: the bar goes away when the backend reports the call closed.
pub fn leave_call(c: Ctx) {
    moved_on();
    spawn_local(async move {
        if let Err(e) = bridge::leave_call().await {
            failed(c, tr().err_call, e);
        }
    });
}

/// "Chat" and "Invite to the meeting" in the call window, which Telemost leaves to the messenger
/// around the meeting page: the main window is already in front. "Chat" opens the chat of the
/// call; "Invite" opens adding people to it, as in Telemost. A call with no group chat to add
/// people to (a direct chat, a meeting link from a message) invites people with a direct message
/// with its link instead.
pub fn call_request(c: Ctx, r: bridge::CallRequest) {
    let group = r.chat_id.as_ref().is_some_and(|id| {
        c.snap.with_untracked(|s| {
            s.chat(id)
                .is_some_and(|ch| matches!(ch.kind, ChatKind::Group { .. } | ChatKind::Broadcast))
        })
    });
    match (r.action, r.chat_id, group) {
        // The chat itself, not the members or adding people left open over it by "Invite", nor a
        // thread or profile, which in a narrow window covers the chat. The chat left keeps what it
        // showed. An answer "Invite" still waits for takes the user nowhere.
        (bridge::CallAction::Chat, Some(id), _) => {
            moved_on();
            c.call_invite.set(None);
            super::open_chat(c, id);
            super::nav::close_all(c);
        }
        (bridge::CallAction::Chat, None, _) => {
            moved_on();
            c.call_invite.set(None);
            c.notice.set(Some(tr().call_no_chat.into()));
        }
        // Only for the call window open now: one closed meanwhile asks nothing.
        (bridge::CallAction::Invite, ..) if call_now(c) != Some(r.generation) => {
            leptos::logging::warn!("\"Invite\" of a call window no longer open");
        }
        // Only admins add people, as in the chat details; anyone else invites them by a message. So
        // does an admin with details open: going to the call's chat would close them, and with them
        // what is being edited there.
        (bridge::CallAction::Invite, Some(id), true) => spawn_local(async move {
            let asked = MOVES.get();
            let details = bridge::chat_details(&id.0).await;
            // Meanwhile the user has left the call, signed out or gone elsewhere.
            if MOVES.get() != asked {
                return;
            }
            let admin = known_admin(details, || {
                c.snap
                    .with_untracked(|s| s.chat(&id).and_then(|ch| ch.role).map(|r| r.admin))
            });
            if adds_people(admin, c.details.with_untracked(Option::is_some)) {
                super::open_chat(c, id);
                super::nav::open_details(c, DetailsTab::AddPeople);
            } else {
                pick_invited(c, r.url, r.generation, Some(&id), admin == Some(false));
            }
        }),
        (bridge::CallAction::Invite, id, _) => pick_invited(c, r.url, r.generation, id.as_ref(), false),
    }
}

/// Whether "Invite" in a group call takes an admin, `admin`, to adding people in its chat: not over
/// details open in the main window, which the way there would close.
fn adds_people(admin: Option<bool>, details_open: bool) -> bool {
    admin == Some(true) && !details_open
}

/// Whether the user is an admin of the chat, by its details, or else by `listed`, the role the
/// chat list gave: also when the details came without a role.
fn known_admin(details: Result<bridge::ChatDetails, String>, listed: impl FnOnce() -> Option<bool>) -> Option<bool> {
    match details {
        Ok(d) if !d.role.is_empty() => Some(d.role == "admin"),
        Ok(_) => listed(),
        Err(e) => {
            leptos::logging::warn!("chat_details: {e}");
            listed()
        }
    }
}

/// The call window open now, by its number.
fn call_now(c: Ctx) -> Option<u64> {
    c.call.with_untracked(|call| call.as_ref().map(|call| call.generation))
}

/// Opens picking the people to invite to the call of `url` (in `chat`, if any) by a direct message,
/// over anything else open in the main window, which stays as it is under it. Those still being
/// invited to it are not offered.
fn pick_invited(c: Ctx, url: String, call: u64, chat: Option<&ChatId>, not_admin: bool) {
    let me = c.snap.with_untracked(|s| s.me.clone());
    let mut exclude = not_invited(&me, chat);
    exclude.extend(being_invited(call));
    c.call_invite.set(Some(CallInvite {
        url,
        exclude,
        not_admin,
        call,
        era: era(),
    }));
}

/// The people being invited to call window `call` now.
fn being_invited(call: u64) -> Vec<UserId> {
    INVITING.with_borrow(|set| {
        set.iter()
            .filter(|(n, _)| *n == call)
            .map(|(_, id)| id.clone())
            .collect()
    })
}

/// Whom "Invite" does not offer: the user, and in a call with a person (a personal chat,
/// `<guid>_<guid>`) that person, who is in it already. Who else is in a call Telemost does not say.
fn not_invited(me: &UserId, chat: Option<&ChatId>) -> Vec<UserId> {
    let mut ids = vec![me.clone()];
    if let Some((a, b)) = chat.filter(|id| id.is_personal()).and_then(|id| id.0.split_once('_')) {
        ids.extend([a, b].into_iter().filter(|id| *id != me.0).map(|id| UserId(id.into())));
    }
    ids
}

/// What inviting people to a call came to: those whose message is in the queue, and those it could
/// not be put there for, each with why, in the words of the interface. The rest were not got to:
/// the call or the session changed first.
#[derive(Debug, Default)]
struct Invited {
    queued: Vec<UserProfile>,
    failed: Vec<(UserProfile, String)>,
}

/// The direct chat with a person: one in the list, or one `open_dm` has just made.
enum Dm {
    Known(ChatId),
    Opened(Box<mostik_ipc::DirectChat>),
}

/// Sends each of `people` a direct message inviting them to the call of `url` in window `call`, as
/// the user's own message from the field of that chat goes: through the queue, which shows it in
/// the chat. The direct chat is created where there is none yet. What fails, here or in the queue,
/// is said by person, all of this "Invite" together; to try again is to invite again. Once the call
/// or the session is not that of `call` and `era`, the rest is left, and the queue does not send
/// what it holds of it either; what had begun still says if it failed.
pub fn invite_to_call(c: Ctx, call: u64, era: u64, url: String, people: Vec<UserProfile>) {
    let me = c.snap.with_untracked(|s| s.me.clone());
    let still = {
        let me = me.clone();
        move || still_in(c, era, &me) && call_now(c) == Some(call)
    };
    if !still() {
        return;
    }
    let text = tr().call_invite_text(&url);
    if split::utf16_len(&text) > split::MESSAGE_LIMIT {
        return report(c, tr().err_invite_too_long.into());
    }
    let people = start_inviting(call, people);
    if people.is_empty() {
        return;
    }
    let batch = BATCHES.get() + 1;
    BATCHES.set(batch);
    PENDING.with_borrow_mut(|p| p.insert(batch, 1));
    spawn_local(async move {
        let ids: Vec<UserId> = people.iter().map(|p| p.id.clone()).collect();
        let open = |p: &UserProfile| {
            let known = c.snap.with_untracked(|s| super::people::direct_chat(s, &p.id));
            let user = p.id.clone();
            async move {
                match known {
                    Some(id) => Ok(Dm::Known(id)),
                    None => bridge::open_dm(&user.0).await.map(|dm| Dm::Opened(Box::new(dm))),
                }
            }
        };
        let send = |p: &UserProfile, dm: Dm| {
            let chat = match dm {
                Dm::Known(id) => id,
                Dm::Opened(dm) if is_direct_with(&dm, &me, &p.id) => super::people::add_direct_chat(c, *dm),
                Dm::Opened(_) => return Err(tr().err_not_their_chat.to_owned()),
            };
            let tag = InviteTag {
                call,
                era,
                me: me.clone(),
                to: p.id.clone(),
                name: p.display_name.clone(),
                batch,
            };
            PENDING.with_borrow_mut(|p| *p.entry(batch).or_default() += 1);
            super::messages::send_invitation(c, chat, text.clone(), tag);
            Ok(())
        };
        let done = invite_each(people, &still, open, send).await;
        // The queue lets go of those it holds; the others are not being invited any more.
        INVITING.with_borrow_mut(|set| {
            for id in ids.into_iter().filter(|id| !done.queued.iter().any(|p| p.id == *id)) {
                set.remove(&(call, id));
            }
        });
        if !done.queued.is_empty() && still() {
            let names: Vec<String> = done.queued.into_iter().map(|p| p.display_name).collect();
            c.notice.set(Some(tr().call_invite_queued(&names)));
        }
        for (p, why) in done.failed {
            report(c, tr().call_invite_failed(&note_failure(batch, p.display_name, why)));
        }
        batch_step_over(batch);
    });
}

/// Marks `people` as being invited to window `call`, leaving out those who already are.
fn start_inviting(call: u64, people: Vec<UserProfile>) -> Vec<UserProfile> {
    INVITING.with_borrow_mut(|set| {
        people
            .into_iter()
            .filter(|p| set.insert((call, p.id.clone())))
            .collect()
    })
}

/// Whether an invitation in the queue is still for the call window and the session open now.
pub(super) fn invite_current(c: Ctx, tag: &InviteTag) -> bool {
    still_in(c, tag.era, &tag.me) && call_now(c) == Some(tag.call)
}

/// The queue is done with an invitation: sent, failed (and said) or dropped.
pub(super) fn invite_done(tag: &InviteTag) {
    INVITING.with_borrow_mut(|set| set.remove(&(tag.call, tag.to.clone())));
    batch_step_over(tag.batch);
}

/// One more thing of "Invite" `batch` is over. Once all are, its failures, said by now, are
/// forgotten, and so are its messages (see [`super::messages::invitations_over`]).
fn batch_step_over(batch: u64) {
    let over = PENDING.with_borrow_mut(|p| {
        let Some(left) = p.get_mut(&batch) else { return false };
        *left = left.saturating_sub(1);
        if *left > 0 {
            return false;
        }
        p.remove(&batch);
        true
    });
    if over {
        FAILURES.with_borrow_mut(|all| all.remove(&batch));
        super::messages::invitations_over(batch);
    }
}

/// The queue could not send an invitation: said with the others of its "Invite" that failed.
pub(super) fn invite_failed(c: Ctx, tag: &InviteTag, why: String) {
    report(
        c,
        tr().call_invite_failed(&note_failure(tag.batch, tag.name.clone(), why)),
    );
}

/// Adds to what "Invite" `batch` failed to send, and gives all of it.
fn note_failure(batch: u64, name: String, why: String) -> Vec<(String, String)> {
    FAILURES.with_borrow_mut(|all| {
        let list = all.entry(batch).or_default();
        list.push((name, why));
        list.clone()
    })
}

/// Whether the call and the session are still those of `era`, and the user still `me`.
fn still_in(c: Ctx, era: u64, me: &UserId) -> bool {
    ERAS.get() == era && c.phase.with_untracked(|p| *p == Phase::Ready) && c.snap.with_untracked(|s| s.me == *me)
}

/// Invites `people` one after another: `open` finds or makes the direct chat, `send` puts the
/// message in it. One it fails for leaves the others to go. Once `still` says that the call or the
/// session has changed, the rest are left: it is asked before a chat is made and before each
/// message, so that none goes after that and no chat made after it is put in the list. A chat that
/// could not be made is a failure all the same: that had begun.
async fn invite_each<D, Fut>(
    people: Vec<UserProfile>,
    still: impl Fn() -> bool,
    mut open: impl FnMut(&UserProfile) -> Fut,
    mut send: impl FnMut(&UserProfile, D) -> Result<(), String>,
) -> Invited
where
    Fut: std::future::Future<Output = Result<D, String>>,
{
    let mut done = Invited::default();
    for p in people {
        if !still() {
            break;
        }
        let sent = match open(&p).await {
            Err(e) => Err(e),
            Ok(_) if !still() => break,
            Ok(dm) => send(&p, dm),
        };
        match sent {
            Ok(()) => done.queued.push(p),
            Err(e) => done.failed.push((p, super::in_own_words(&e))),
        }
    }
    done
}

/// Whether the chat `open_dm` gave for `user` is the user's direct chat with them: the message
/// with the link goes nowhere else.
fn is_direct_with(dm: &mostik_ipc::DirectChat, me: &UserId, user: &UserId) -> bool {
    let ours = [format!("{}_{}", me.0, user.0), format!("{}_{}", user.0, me.0)];
    me != user
        && matches!(&dm.chat.kind, ChatKind::Direct { peer } if peer == user)
        && dm.peer.id == *user
        && ours.contains(&dm.chat.id.0)
}

/// "Call" in a profile: a meeting in the direct chat with the person (the chat is created if needed).
pub fn call_user(c: Ctx, user: UserId) {
    if !c.live {
        return report(c, tr().only_in_app_calls.into());
    }
    let existing = c.snap.with_untracked(|s| super::people::direct_chat(s, &user));
    if let Some(id) = existing {
        return start_call(c, id);
    }
    spawn_local(async move {
        match bridge::open_dm(&user.0).await {
            Ok(dm) => start_call(c, super::people::add_direct_chat(c, dm)),
            Err(e) => failed(c, tr().err_open_dm, e),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A slow answer to "Invite" takes the user nowhere once they have moved on, even if they are back
    /// in the same chat by then.
    #[test]
    fn a_chat_left_and_come_back_to_is_a_move() {
        let moves = |go: &dyn Fn()| {
            let before = MOVES.get();
            go();
            MOVES.get() - before
        };
        Owner::new().with(|| {
            let chat = RwSignal::new(ChatId("a".into()));
            let view = RwSignal::new(ViewMode::Home);
            let phase = RwSignal::new(Phase::Ready);
            let panes = RwSignal::new(vec![]);
            let tab = RwSignal::new(ChatTab::Messages);
            count_moves(chat, view, phase, panes, tab);
            assert_eq!(moves(&|| ()), 0);
            let there_and_back = || {
                chat.set(ChatId("b".into()));
                chat.set(ChatId("a".into()));
            };
            assert_eq!(moves(&there_and_back), 2);
            assert_eq!(moves(&|| view.set(ViewMode::Threads)), 1);
            assert_eq!(moves(&|| phase.set(Phase::Loading("signing out"))), 1);
            // In the same chat: a thread, the "Files" tab.
            assert_eq!(moves(&|| panes.set(vec![Pane::Thread(5)])), 1);
            assert_eq!(moves(&|| tab.set(ChatTab::Files)), 1);
        });
    }

    /// The other person of a call with a person is in the call: not offered, whichever half of the
    /// chat id is theirs. Who is in a group call or a meeting from a link is not known.
    #[test]
    fn invite_offers_neither_the_user_nor_the_person_of_a_call_with_a_person() {
        let (me, peer) = (UserId("me".into()), UserId("peer".into()));
        for chat in ["me_peer", "peer_me"] {
            assert_eq!(not_invited(&me, Some(&ChatId(chat.into()))), [me.clone(), peer.clone()]);
        }
        let only_me = std::slice::from_ref(&me);
        assert_eq!(not_invited(&me, Some(&ChatId("me_me".into()))), only_me);
        assert_eq!(not_invited(&me, Some(&ChatId("0/0/team".into()))), only_me);
        assert_eq!(not_invited(&me, None), only_me);
    }

    fn person(id: &str, name: &str) -> UserProfile {
        UserProfile {
            id: UserId(id.into()),
            display_name: name.into(),
            email: None,
            position: None,
            department: None,
            organization: None,
            nickname: None,
            avatar: None,
        }
    }

    /// One whose chat could not be opened, or whose chat is not theirs, leaves the others to get
    /// the message, and is named with why.
    #[test]
    fn a_failed_invitation_leaves_the_rest_to_go() {
        use futures_util::FutureExt;
        let people = vec![
            person("a", "Ivan"),
            person("b", "Maria"),
            person("c", "Petr"),
            person("d", "Olga"),
        ];
        let mut sent = vec![];
        let done = invite_each(
            people,
            || true,
            |p| {
                std::future::ready(if p.id.0 == "b" {
                    Err("offline".to_owned())
                } else {
                    Ok(format!("dm-{}", p.id.0))
                })
            },
            |p, chat: String| {
                if p.id.0 == "c" {
                    return Err("not theirs".to_owned());
                }
                sent.push(chat);
                Ok(())
            },
        )
        .now_or_never()
        .unwrap();
        assert_eq!(sent, ["dm-a", "dm-d"]);
        let queued: Vec<&str> = done.queued.iter().map(|p| p.display_name.as_str()).collect();
        assert_eq!(queued, ["Ivan", "Olga"]);
        let failed: Vec<(&str, &str)> = done
            .failed
            .iter()
            .map(|(p, why)| (p.display_name.as_str(), why.as_str()))
            .collect();
        assert_eq!(failed, [("Maria", "offline"), ("Petr", "not theirs")]);
    }

    /// The call ends or the session changes while a direct chat is being made: neither that one nor
    /// the rest get the message, and no chat goes in the list. A chat that could not be made by then
    /// is still said.
    #[test]
    fn a_call_over_meanwhile_leaves_the_rest_uninvited() {
        use futures_util::FutureExt;
        use std::cell::{Cell, RefCell};
        let over = Cell::new(false);
        let (opened, sent) = (RefCell::new(vec![]), RefCell::new(vec![]));
        let done = invite_each(
            vec![person("a", "Ivan"), person("b", "Maria")],
            || !over.get(),
            |p| {
                opened.borrow_mut().push(p.id.0.clone());
                over.set(true);
                std::future::ready(Ok(()))
            },
            |p, ()| {
                sent.borrow_mut().push(p.id.0.clone());
                Ok(())
            },
        )
        .now_or_never()
        .unwrap();
        assert!(done.queued.is_empty() && done.failed.is_empty());
        assert_eq!(*opened.borrow(), ["a"]);
        assert!(sent.borrow().is_empty());
        let over = Cell::new(false);
        let done = invite_each(
            vec![person("a", "Ivan"), person("b", "Maria")],
            || !over.get(),
            |_| {
                over.set(true);
                std::future::ready(Err::<(), _>("offline".to_owned()))
            },
            |_, ()| Ok(()),
        )
        .now_or_never()
        .unwrap();
        let failed: Vec<&str> = done.failed.iter().map(|(p, _)| p.display_name.as_str()).collect();
        assert_eq!(failed, ["Ivan"]);
    }

    /// The message goes only to the direct chat of the user with the person picked.
    #[test]
    fn only_the_direct_chat_with_the_person_takes_the_invitation() {
        let (me, them) = (UserId("me".into()), UserId("them".into()));
        let dm = |id: &str, kind: ChatKind, peer: &str| {
            let mut chat = mostik_core::mock::demo(0).chats[0].clone();
            chat.id = ChatId(id.into());
            chat.kind = kind;
            mostik_ipc::DirectChat {
                chat,
                peer: User::named(UserId(peer.into()), "Them"),
            }
        };
        let direct = |peer: &str| ChatKind::Direct {
            peer: UserId(peer.into()),
        };
        assert!(is_direct_with(&dm("me_them", direct("them"), "them"), &me, &them));
        assert!(is_direct_with(&dm("them_me", direct("them"), "them"), &me, &them));
        assert!(!is_direct_with(&dm("me_other", direct("them"), "them"), &me, &them));
        assert!(!is_direct_with(&dm("me_them", direct("other"), "them"), &me, &them));
        assert!(!is_direct_with(&dm("me_them", direct("them"), "other"), &me, &them));
        let group = ChatKind::Group { public: false };
        assert!(!is_direct_with(&dm("me_them", group, "them"), &me, &them));
        assert!(!is_direct_with(&dm("me_me", ChatKind::Notes, "me"), &me, &me));
    }

    fn call(generation: u64) -> bridge::CallInfo {
        bridge::CallInfo {
            chat_id: None,
            label: String::new(),
            generation,
        }
    }

    /// A ready test page in call window `generation`.
    fn in_call(generation: u64) -> Ctx {
        let c = crate::ops::test_ctx();
        c.phase.set(Phase::Ready);
        count_moves(c.current, c.view, c.phase, c.panes, c.chat_tab);
        call_changed(c, Some(call(generation)));
        c
    }

    fn tag(c: Ctx, call: u64, to: &str, batch: u64) -> InviteTag {
        InviteTag {
            call,
            era: era(),
            me: c.snap.with_untracked(|s| s.me.clone()),
            to: UserId(to.into()),
            name: to.to_uppercase(),
            batch,
        }
    }

    /// An invitation in the queue goes only in the call window, the session and as the user it was
    /// made in: not after the call, not after a sign-out and back (Ready → Loading → Ready, the same
    /// user), not as another account.
    #[test]
    fn an_invitation_goes_only_in_its_call_and_session() {
        let c = in_call(7);
        let t = tag(c, 7, "a", 1);
        assert!(invite_current(c, &t));
        c.phase.set(Phase::Loading("signing out"));
        c.phase.set(Phase::Ready);
        assert!(!invite_current(c, &t), "a session gone and back");
        let t = tag(c, 7, "a", 1);
        assert!(invite_current(c, &t));
        c.snap.update(|s| s.me = UserId("someone-else".into()));
        assert!(!invite_current(c, &t), "another account");
        let c = in_call(7);
        let t = tag(c, 7, "a", 1);
        call_changed(c, None);
        assert!(!invite_current(c, &t), "the call over");
        call_changed(c, Some(call(8)));
        let t8 = InviteTag { era: era(), ..t };
        assert!(!invite_current(c, &t8), "another call window");
    }

    /// Two invitations of one "Invite" that the queue could not send: the error says both.
    #[test]
    fn the_failures_of_one_invite_are_said_together() {
        let c = in_call(3);
        invite_failed(c, &tag(c, 3, "ivan", 41), "offline".into());
        invite_failed(c, &tag(c, 3, "maria", 41), "forbidden".into());
        let shown = c.error.get_untracked().unwrap();
        assert!(
            shown.contains("IVAN (offline)") && shown.contains("MARIA (forbidden)"),
            "{shown}"
        );
        invite_failed(c, &tag(c, 3, "petr", 42), "x".into());
        let shown = c.error.get_untracked().unwrap();
        assert!(shown.contains("PETR") && !shown.contains("IVAN"), "{shown}");
        // One that fails after the call is over is said with the rest of its "Invite".
        let late = tag(c, 3, "olga", 41);
        call_changed(c, None);
        invite_failed(c, &late, "forbidden".into());
        let shown = c.error.get_untracked().unwrap();
        assert!(shown.contains("IVAN") && shown.contains("OLGA"), "{shown}");
    }

    /// What an "Invite" failed to send is said together until its last message is done with, then
    /// forgotten; one with nothing on its way any more keeps nothing.
    #[test]
    fn the_failures_of_an_invite_are_forgotten_once_it_is_over() {
        let c = in_call(4);
        let batch = 90;
        PENDING.with_borrow_mut(|p| p.insert(batch, 3));
        batch_step_over(batch);
        let (a, b) = (tag(c, 4, "ivan", batch), tag(c, 4, "maria", batch));
        invite_failed(c, &a, "offline".into());
        invite_done(&a);
        assert!(FAILURES.with_borrow(|f| f.contains_key(&batch)));
        invite_failed(c, &b, "forbidden".into());
        let shown = c.error.get_untracked().unwrap();
        assert!(shown.contains("IVAN") && shown.contains("MARIA"), "{shown}");
        invite_done(&b);
        assert!(!FAILURES.with_borrow(|f| f.contains_key(&batch)));
        assert!(!PENDING.with_borrow(|p| p.contains_key(&batch)));
    }

    /// Someone being invited is not offered again nor sent a second message until the queue is
    /// done with the first; then they may be invited again.
    #[test]
    fn someone_being_invited_is_not_invited_twice() {
        let c = in_call(5);
        let people = || vec![person("a", "Ivan"), person("b", "Maria")];
        assert_eq!(start_inviting(5, people()).len(), 2);
        assert!(start_inviting(5, people()).is_empty());
        call_request(
            c,
            bridge::CallRequest {
                action: bridge::CallAction::Invite,
                chat_id: None,
                url: "https://telemost.yandex.ru/j/1".into(),
                generation: 5,
            },
        );
        let offered = c.call_invite.get_untracked().unwrap();
        assert!(offered.exclude.contains(&UserId("a".into())) && offered.exclude.contains(&UserId("b".into())));
        invite_done(&tag(c, 5, "a", 1));
        let again: Vec<_> = start_inviting(5, people()).into_iter().map(|p| p.id.0).collect();
        assert_eq!(again, ["a"]);
        // The call over: nobody is being invited any more.
        call_changed(c, None);
        assert!(being_invited(5).is_empty());
    }

    /// "Invite" of a call window closed since, or with no call open, opens nothing.
    #[test]
    fn invite_of_a_window_closed_since_opens_nothing() {
        let c = in_call(9);
        let ask = |generation| {
            call_request(
                c,
                bridge::CallRequest {
                    action: bridge::CallAction::Invite,
                    chat_id: None,
                    url: "https://telemost.yandex.ru/j/1".into(),
                    generation,
                },
            )
        };
        ask(8);
        assert_eq!(c.call_invite.get_untracked(), None);
        ask(9);
        assert_eq!(c.call_invite.get_untracked().map(|i| i.call), Some(9));
        call_changed(c, None);
        ask(9);
        assert_eq!(c.call_invite.get_untracked(), None);
        // "Chat" in the call window closes inviting and drops an answer about the role.
        call_changed(c, Some(call(10)));
        ask(10);
        let moves = MOVES.get();
        call_request(
            c,
            bridge::CallRequest {
                action: bridge::CallAction::Chat,
                chat_id: None,
                url: String::new(),
                generation: 10,
            },
        );
        assert_eq!(c.call_invite.get_untracked(), None);
        assert_ne!(MOVES.get(), moves);
    }

    /// An admin adds people in the call's chat, unless details are open: they would close on the way,
    /// so the admin too invites by a message. Nobody else adds people.
    #[test]
    fn an_admin_adds_people_unless_details_are_open() {
        assert!(adds_people(Some(true), false));
        assert!(!adds_people(Some(true), true));
        assert!(!adds_people(Some(false), false));
        assert!(!adds_people(None, false));
    }

    /// Details that came without a role are no "not an admin": the chat list's role then.
    #[test]
    fn a_role_not_known_is_taken_from_the_chat_list() {
        let details = |role: &str| {
            Ok(bridge::ChatDetails {
                name: "T".into(),
                description: String::new(),
                role: role.into(),
                member_count: 1,
            })
        };
        assert_eq!(known_admin(details("admin"), || Some(false)), Some(true));
        assert_eq!(known_admin(details("member"), || Some(true)), Some(false));
        assert_eq!(known_admin(details(""), || Some(true)), Some(true));
        assert_eq!(known_admin(details(""), || None), None);
        assert_eq!(known_admin(Err("offline".into()), || Some(true)), Some(true));
    }

    #[test]
    fn a_call_that_did_not_open_says_so_in_the_language_of_the_ui() {
        let words = super::super::in_own_words;
        assert_eq!(words(mostik_ipc::cmd::CALL_NOT_LOADED), tr().err_call_not_loaded);
        assert_eq!(words(mostik_ipc::cmd::CALL_CLOSED), tr().err_call_closed);
        assert_eq!(words(mostik_ipc::cmd::CALL_IN_CHANNEL), tr().err_call_in_channel);
    }
}

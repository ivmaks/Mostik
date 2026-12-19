//! Calls: starting one in a chat or with a person, bringing its window back, leaving it.

use leptos::prelude::*;
use leptos::task::spawn_local;
use mostik_core::*;

use crate::app::{ChatTab, Ctx, DetailsTab, Pane, Phase, ViewMode};
use crate::bridge;
use crate::i18n::tr;

use super::{failed, report};

thread_local! {
    /// How many times the user has moved on: see [`moved_on`].
    static MOVES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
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
    on_cleanup(move || count.dispose());
}

/// A call has opened, or the open one has ended.
pub(super) fn call_changed(c: Ctx, call: Option<bridge::CallInfo>) {
    moved_on();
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
/// people to (a direct chat, a meeting link from a message) has its link copied to share instead.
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
        // showed.
        (bridge::CallAction::Chat, Some(id), _) => {
            super::open_chat(c, id);
            super::nav::close_all(c);
        }
        (bridge::CallAction::Chat, None, _) => c.notice.set(Some(tr().call_no_chat.into())),
        // Only admins add people, as in the chat details; anyone else shares the link.
        (bridge::CallAction::Invite, Some(id), true) => spawn_local(async move {
            let asked = MOVES.get();
            let admin = bridge::chat_details(&id.0).await.is_ok_and(|d| d.role == "admin");
            // Meanwhile the user has left the call, signed out or gone elsewhere.
            if MOVES.get() != asked {
                return;
            }
            if admin {
                super::open_chat(c, id);
                super::nav::open_details(c, DetailsTab::AddPeople);
            } else {
                share_call_link(c, r.url, true);
            }
        }),
        (bridge::CallAction::Invite, _, _) => share_call_link(c, r.url, false),
    }
}

/// Copies the link of the call and says so, adding that only admins add people to the chat when
/// the user is `not_admin`. The backend writes the clipboard: the click was in the call window,
/// and the main window may not have the focus a page needs for it. Where it cannot, the link is
/// shown in a dialog, to copy by hand (#76).
fn share_call_link(c: Ctx, url: String, not_admin: bool) {
    spawn_local(async move {
        let t = tr();
        match bridge::copy_call_link(&url).await {
            Ok(()) => {
                let note = if not_admin {
                    t.call_link_copied_not_admin
                } else {
                    t.call_link_copied
                };
                c.notice.set(Some(note.into()));
            }
            Err(e) => {
                leptos::logging::warn!("copy_call_link: {e}");
                let why = if not_admin {
                    t.call_link_not_copied_not_admin
                } else {
                    t.call_link_not_copied
                };
                c.call_link.set(Some((url, why)));
            }
        }
    });
}

/// "Call" in a profile: a meeting in the direct chat with the person (the chat is created if needed).
pub fn call_user(c: Ctx, user: UserId) {
    if !c.live {
        return report(c, tr().only_in_app_calls.into());
    }
    let existing = c.snap.with_untracked(|s| {
        s.chats
            .iter()
            .find(|ch| {
                matches!(&ch.kind, ChatKind::Direct { peer } if peer == &user)
                    || (ch.kind == ChatKind::Notes && user == s.me)
            })
            .map(|ch| ch.id.clone())
    });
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

    #[test]
    fn a_call_that_did_not_open_says_so_in_the_language_of_the_ui() {
        let words = super::super::in_own_words;
        assert_eq!(words(mostik_ipc::cmd::CALL_NOT_LOADED), tr().err_call_not_loaded);
        assert_eq!(words(mostik_ipc::cmd::CALL_CLOSED), tr().err_call_closed);
        assert_eq!(words(mostik_ipc::cmd::CALL_IN_CHANNEL), tr().err_call_in_channel);
    }
}

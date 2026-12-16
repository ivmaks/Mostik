//! Calls from a chat, like Slack huddles: starting or joining one, and the call window from the
//! sidebar.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use mostik_core::{CallNote, ChatId, ChatKind, Meeting, Message, Timestamp, UserId};
use mostik_ipc::cmd::{self, Args, Out, StartCallArgs};
use mostik_yandex::{convert, wire};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use super::{AppState, Live, live, rpc};
use crate::call;

/// What Telemost said of a call in a chat.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Known {
    /// The time of the latest note of it.
    ts: Timestamp,
    ended: bool,
    /// Telemost said so as it happened, on this connection: the history has nothing newer. A
    /// meeting may be used again after it ended, with the same link.
    live: bool,
    /// More than two people were in it at once, since it started last.
    crowded: bool,
}

/// A call with a person that the user started here or answered here: leaving it ends it for both (see
/// [`end_for_both`]), unless someone else has joined the two.
#[derive(Clone)]
pub(crate) struct Personal {
    /// The session and the account it is of: no other one ends it.
    session: u64,
    me: UserId,
    /// The meeting, by its number.
    meeting: String,
    /// Telemost has told of more than two people in this very call. The meeting may be used again for
    /// the next one, which has its own.
    crowded: Arc<AtomicBool>,
}

impl Personal {
    /// Whether leaving the call ends it.
    fn ends(&self) -> bool {
        !self.crowded.load(Ordering::SeqCst)
    }
}

/// The calls Telemost told of in the chats of one account. Only these are joined from a chat: a
/// script in the window cannot pass another meeting off as the call of a chat (#88).
#[derive(Default)]
pub(super) struct KnownCalls {
    owner: Option<UserId>,
    /// By chat and link.
    calls: BTreeMap<(String, String), Known>,
    /// The chat, the meeting's number and [`Personal::crowded`] of the calls with a person started
    /// or answered here, while they are open.
    personal: Vec<(String, String, Weak<AtomicBool>)>,
}

impl KnownCalls {
    /// The account of a new connection is `me`: the calls of another one go.
    pub(super) fn adopt(&mut self, me: &UserId) {
        if self.owner.as_ref() != Some(me) {
            self.clear();
            self.owner = Some(me.clone());
        }
    }

    /// Whether the calls are of account `me`: what another one was told, as a page of the history
    /// that comes late, is not written.
    fn are_of(&mut self, me: &UserId) -> bool {
        self.owner.get_or_insert_with(|| me.clone()) == me
    }

    /// Records the calls that start, ring or end in `messages` of account `me`, `live` ones or of the
    /// history.
    fn note<'a>(&mut self, me: &UserId, messages: impl IntoIterator<Item = &'a Message>, live: bool) {
        if !self.are_of(me) {
            return;
        }
        for m in messages {
            let Some(call) = m.call.as_ref().filter(|c| !c.url().is_empty()) else {
                continue;
            };
            // The ringing repeats, and a late repeat is no news.
            let live = live && !matches!(call, CallNote::Ringing { .. });
            let key = (m.chat_id.0.clone(), call.url().to_owned());
            let known = self.calls.entry(key).or_default();
            if live || (!known.live && m.ts > known.ts) {
                known.ended = matches!(call, CallNote::Ended { .. });
                known.crowded &= !known.ended;
                known.live = live;
            }
            known.ts = known.ts.max(m.ts);
        }
    }

    /// Records what Telemost says of a call going on.
    fn note_meeting(&mut self, me: &UserId, meeting: &Meeting) {
        if !self.are_of(me) {
            return;
        }
        let key = (meeting.chat_id.0.clone(), meeting.url.clone());
        let known = self.calls.entry(key).or_default();
        known.ts = known.ts.max(meeting.started);
        known.ended = meeting.ended;
        known.live = true;
        let crowd = meeting.participants > 2;
        known.crowded = !meeting.ended && (known.crowded || crowd);
        if crowd {
            let id = convert::meeting_id(&meeting.url);
            for (chat, meeting_id, crowded) in &self.personal {
                if *chat == meeting.chat_id.0
                    && *meeting_id == id
                    && let Some(crowded) = crowded.upgrade()
                {
                    crowded.store(true, Ordering::SeqCst);
                }
            }
        }
    }

    /// Account `me` of session `session` starts or answers a call with a person here. Someone else may
    /// be in it already.
    fn personal(&mut self, session: u64, me: &UserId, chat_id: &str, url: &str) -> Personal {
        let meeting = convert::meeting_id(url);
        let crowded = self
            .calls
            .iter()
            .any(|((chat, url), known)| chat == chat_id && known.crowded && convert::meeting_id(url) == meeting);
        let crowded = Arc::new(AtomicBool::new(crowded));
        self.personal.retain(|(.., crowded)| crowded.strong_count() > 0);
        self.personal
            .push((chat_id.to_owned(), meeting.clone(), Arc::downgrade(&crowded)));
        Personal {
            session,
            me: me.clone(),
            meeting,
            crowded,
        }
    }

    /// Whether `url` is a call of chat `chat_id` of account `me` that has not ended.
    fn knows(&self, me: &UserId, chat_id: &str, url: &str) -> bool {
        let call = self.calls.get(&(chat_id.to_owned(), url.to_owned()));
        self.owner.as_ref() == Some(me) && call.is_some_and(|c| !c.ended)
    }

    /// The connection broke: what happens in the calls now is not heard of.
    fn miss(&mut self) {
        for known in self.calls.values_mut() {
            known.live = false;
        }
    }

    pub(super) fn clear(&mut self) {
        self.owner = None;
        self.calls.clear();
        self.personal.clear();
    }
}

/// Changes the calls known, unless session `session` has ended (`None`): what comes late of it must
/// not land among those of the next one. Checked under the lock: a sign-out renews the session first
/// and clears the calls after.
pub(super) fn with_calls<T>(state: &AppState, session: u64, change: impl FnOnce(&mut KnownCalls) -> T) -> Option<T> {
    let mut known = state.known_calls.lock().ok()?;
    state.session.is_current(session).then(|| change(&mut known))
}

/// Records the calls in messages of account `me` of session `session`: see [`KnownCalls::note`].
pub(super) fn note_calls<'a>(
    state: &AppState,
    session: u64,
    me: &UserId,
    messages: impl IntoIterator<Item = &'a Message>,
    live: bool,
) {
    with_calls(state, session, |known| known.note(me, messages, live));
}

/// Records a call of account `me` going on, from `meeting_updated`: see [`KnownCalls`].
pub(super) fn note_meeting(state: &AppState, session: u64, me: &UserId, meeting: &Meeting) {
    with_calls(state, session, |known| known.note_meeting(me, meeting));
}

/// The connection of session `session` closed: see [`KnownCalls::miss`].
pub(super) fn note_calls_missed(state: &AppState, session: u64) {
    with_calls(state, session, KnownCalls::miss);
}

/// The person a call started in chat `chat_id` rings: the other side of a direct chat of `me`, `None`
/// in any other chat. A direct chat of two other people is refused.
fn person_to_ring(chat_id: &str, me: &UserId) -> Result<Option<UserId>, String> {
    let ChatKind::Direct { peer } = convert::chat_kind(chat_id, Some(me), false) else {
        return Ok(None);
    };
    let mine = [format!("{}_{}", me.0, peer.0), format!("{}_{}", peer.0, me.0)];
    if mine.iter().any(|id| id == chat_id) {
        Ok(Some(peer))
    } else {
        Err(cmd::CALL_NOT_MEMBER.into())
    }
}

/// Whether the user is in chat `chat_id`: one of their list, which a chat they leave goes from, or
/// their `own` direct chat, which may not be there yet. Not a service chat, which the UI never shows.
fn has_chat(live: &Live, chat_id: &str, own: bool) -> bool {
    live.shared
        .lock()
        .is_ok_and(|sh| !sh.service.contains(chat_id) && (own || sh.titles.contains_key(chat_id)))
}

/// Whether what the user asked for over connection `live` of session `session` may still be done:
/// they have not signed out, and no reconnection came back as another account.
async fn still_theirs(state: &AppState, session: u64, live: &Live) -> bool {
    let same = state.live.lock().await.as_ref().is_some_and(|l| l.me == live.me);
    same && state.session.is_current(session)
}

/// A call from a chat, like a Slack huddle: the meeting bound to the chat (`create_meeting`) opens
/// in the call window (`call.rs`). In a direct chat it is a call to the person, as in the web
/// client: `create_personal_meeting` rings them. `meeting_id` is the meeting link itself. `label` is what the
/// window title and the sidebar show: `#dev` or the person's name. `url` is the link of a call
/// already going on in the chat: joining it needs no `create_meeting`. Neither is taken on trust:
/// the chat must be the user's and the link a call Telemost told of there.
#[tauri::command]
pub async fn start_call(app: AppHandle, args: Args<cmd::StartCall>) -> Result<Out<cmd::StartCall>, String> {
    let StartCallArgs {
        chat_id: ChatId(chat_id),
        label,
        url,
    } = args;
    open_call(&app, chat_id, label, url).await
}

/// See [`start_call`]. Joining a call that rings for the user answers it, but only once its window
/// is open: with another call open, no connection or a window that does not start it goes on
/// ringing, and the refusal comes back, rather than stopping on every device for a call that never
/// opens. Here the ringtone is silent meanwhile.
///
/// Leaving ends a call with a person for both, one started here or answered here (see
/// [`end_for_both`]). A meeting merely joined goes on without the user (#88).
pub(crate) async fn open_call(
    app: &AppHandle,
    chat_id: String,
    label: String,
    url: Option<String>,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let session = state.session.current();
    let info = call::CallInfo {
        chat_id: Some(ChatId(chat_id.clone())),
        label,
    };
    // The connection the user asked over: while the call waits for another one to open, they may
    // sign in as someone else.
    let asked = live(&state).await;
    let ring = url.as_deref().and_then(|url| crate::ring::answer(app, &chat_id, url));
    let joined = url.clone();
    // Runs only when no call is open: `create_meeting` announces the call in the chat. An open
    // call comes to the front even without a connection.
    let prepare = || async {
        let live = asked?;
        if !still_theirs(&state, session, &live).await {
            return Err(call::SIGNED_OUT.into());
        }
        let peer = person_to_ring(&chat_id, &live.me)?;
        if !has_chat(&live, &chat_id, peer.is_some()) {
            return Err(cmd::CALL_NOT_MEMBER.into());
        }
        let jar = live.web.jar().clone();
        let personal = |url: &str| {
            with_calls(&state, session, |known| {
                known.personal(session, &live.me, &chat_id, url)
            })
        };
        if let Some(url) = url {
            // A call that rings is there, unless the caller hung up while this one waited its turn.
            let rings = ring.as_deref().is_some_and(|id| crate::ring::rings(app, id));
            let known = || with_calls(&state, session, |known| known.knows(&live.me, &chat_id, &url));
            if !rings && known() != Some(true) {
                return Err(cmd::CALL_UNKNOWN.into());
            }
            return Ok(call::Prepared {
                personal: if rings && peer.is_some() { personal(&url) } else { None },
                url,
                jar,
                rings: false,
            });
        }
        let Some(UserId(peer)) = peer else {
            let v = rpc(
                &live,
                "create_meeting",
                json!({ "chat_id": chat_id, "supported_features": [] }),
            )
            .await?;
            let id = v
                .pointer("/data/meeting_id")
                .and_then(Value::as_str)
                .ok_or("Telemost did not return the meeting link")?;
            let url = convert::meeting_url(id);
            return Ok(call::Prepared {
                url,
                jar,
                personal: None,
                rings: false,
            });
        };
        // `create_meeting` in a direct chat opens a meeting the person never hears of.
        let v = rpc(
            &live,
            "create_personal_meeting",
            json!({ "call_type": "audio", "user_guid": peer, "supported_features": ["end_action"] }),
        )
        .await?;
        let id = v
            .pointer("/data/meeting_info/meeting_id")
            .and_then(Value::as_str)
            .ok_or("Telemost did not return the meeting link")?;
        let url = convert::meeting_url(id);
        Ok(call::Prepared {
            personal: personal(&url),
            url,
            jar,
            rings: true,
        })
    };
    let opened = call::open_chat_call(app, info, joined.as_deref(), session, prepare).await;
    if let Some(id) = ring {
        crate::ring::answered(app, &id, opened.is_ok());
    }
    opened
}

/// The call window comes to the front (where the desktop lets an app raise its windows:
/// Windows and X11 do, Wayland compositors usually do not).
#[tauri::command]
pub async fn focus_call(app: AppHandle) -> Out<cmd::FocusCall> {
    call::focus(&app).await;
}

/// "Leave" in the sidebar call bar: the call window closes.
#[tauri::command]
pub fn leave_call(app: AppHandle) -> Out<cmd::LeaveCall> {
    call::close(&app);
}

/// The current call, for a UI that has just loaded.
#[tauri::command]
pub fn current_call(app: AppHandle) -> Out<cmd::CurrentCall> {
    call::info(&app)
}

/// "Invite" in the call window with no chat to add people to: the link of the call goes to the
/// clipboard from here, as the main window may not have the focus the page needs for it (#76).
/// Only the link of the call still open: one left since the click is not copied as if it were.
#[tauri::command]
pub async fn copy_call_link(app: AppHandle, args: Args<cmd::CopyCallLink>) -> Result<Out<cmd::CopyCallLink>, String> {
    if call::link(&app).as_deref() != Some(args.url.as_str()) {
        return Err("the call of this link is not open".into());
    }
    crate::clipboard::write_text(&app, &args.url).await
}

/// The user left call `call` with a person: it ends for the other side too, which otherwise goes on
/// ringing or waits alone in the meeting. Supported by `end_action` in `create_personal_meeting`, as
/// the web client does on hanging up. Once Telemost has told of someone else there, the call goes on
/// without the user instead (#88).
pub(crate) async fn end_for_both(app: &AppHandle, call: Personal) {
    let state = app.state::<AppState>();
    // The connection may be a newer one by now, of another account even.
    let Some(live) = live(&state).await.ok().filter(|live| live.me == call.me) else {
        return;
    };
    if !still_theirs(&state, call.session, &live).await {
        return;
    }
    if !call.ends() {
        eprintln!("call: others have joined the call, it goes on without the user");
        return;
    }
    let params = wire::end_personal_meeting(&call.meeting);
    if let Err(e) = rpc(&live, "end_personal_meeting", params).await {
        eprintln!("call: could not end the call with the person: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(chat: &str, call: CallNote) -> Message {
        Message {
            chat_id: ChatId(chat.into()),
            ts: 1,
            author: UserId("bb".into()),
            text: String::new(),
            thread_parent: None,
            edited: false,
            important: false,
            reactions: vec![],
            thread: None,
            seq_no: 0,
            attachments: vec![],
            forwarded: vec![],
            call: Some(call),
            system: None,
            media: None,
            reads: None,
        }
    }

    fn link(id: u32) -> String {
        format!("https://telemost.360.yandex.ru/j/{id}")
    }

    fn meeting(chat: &str, id: u32, participants: u32) -> Meeting {
        Meeting {
            chat_id: ChatId(chat.into()),
            url: link(id),
            started: 1,
            participants,
            ended: false,
        }
    }

    /// Only a call Telemost told of in that very chat is joined from it, and only by the account it
    /// told (#88).
    #[test]
    fn a_chat_has_only_the_calls_telemost_told_of() {
        let me = UserId("aa".into());
        let mut known = KnownCalls::default();
        assert!(!known.knows(&me, "aa_bb", &link(1)));
        let started = note("0/0/c", CallNote::Started { url: link(1) });
        let ringing = note("aa_bb", CallNote::Ringing { url: link(2) });
        // The first call of a group call chat has no link in its note.
        let nameless = note("0/58/g", CallNote::Started { url: String::new() });
        known.note(&me, [&started, &ringing, &nameless], true);
        known.note_meeting(&me, &meeting("0/58/g", 3, 1));
        assert!(known.knows(&me, "0/0/c", &link(1)));
        assert!(known.knows(&me, "aa_bb", &link(2)));
        assert!(known.knows(&me, "0/58/g", &link(3)));
        assert!(!known.knows(&me, "0/58/g", ""));
        assert!(!known.knows(&me, "aa_bb", &link(1)), "a call of another chat");
        assert!(!known.knows(&me, "aa_bb", &link(4)));
        let other = UserId("cc".into());
        assert!(!known.knows(&other, "aa_bb", &link(2)));
        known.adopt(&other);
        assert!(!known.knows(&me, "aa_bb", &link(2)));
    }

    /// What the account before was told, come late, neither lands among the calls of the next one
    /// nor drops them.
    #[test]
    fn a_late_answer_of_another_account_changes_nothing() {
        let (me, before) = (UserId("aa".into()), UserId("cc".into()));
        let mut known = KnownCalls::default();
        known.adopt(&me);
        known.note_meeting(&me, &meeting("aa_bb", 1, 2));
        let over = Meeting {
            ended: true,
            ..meeting("aa_bb", 1, 0)
        };
        known.note(&before, [&note("cc_bb", CallNote::Started { url: link(2) })], false);
        known.note_meeting(&before, &over);
        assert!(known.knows(&me, "aa_bb", &link(1)));
        assert_eq!(known.calls.len(), 1);

        // Nor does anything of a session that has ended, the same account signed in again or not.
        let state = AppState::default();
        let session = state.session.current();
        let started = note("aa_bb", CallNote::Started { url: link(1) });
        note_calls(&state, session + 1, &me, [&started], false);
        assert!(!state.known_calls.lock().unwrap().knows(&me, "aa_bb", &link(1)));
        note_calls(&state, session, &me, [&started], false);
        assert!(state.known_calls.lock().unwrap().knows(&me, "aa_bb", &link(1)));
    }

    /// A call that has ended is not joined by its old link, whatever the history brings again; one
    /// started anew in the same meeting is.
    #[test]
    fn an_old_link_does_not_stay_good() {
        let me = UserId("aa".into());
        let at = |ts, call| Message {
            ts,
            ..note("0/0/c", call)
        };
        let started = |ts| at(ts, CallNote::Started { url: link(1) });
        let ended = |ts| {
            let (url, reason, seconds) = (link(1), None, None);
            at(ts, CallNote::Ended { url, reason, seconds })
        };
        let mut known = KnownCalls::default();
        let knows = |known: &KnownCalls| known.knows(&me, "0/0/c", &link(1));
        // The history brings the latest first.
        known.note(&me, [&ended(20), &started(10)], false);
        assert!(!knows(&known));
        known.note(&me, [&started(30), &ended(20)], false);
        assert!(knows(&known));
        let over = Meeting {
            ended: true,
            ..meeting("0/0/c", 1, 0)
        };
        known.note_meeting(&me, &over);
        known.note(&me, [&ended(40)], true);
        assert!(!knows(&known));
        // A late repeat of its ringing is no new call; people in the meeting again are, whose
        // creation is the old one, and the history read again does not end that.
        known.note(&me, [&at(5, CallNote::Ringing { url: link(1) })], true);
        assert!(!knows(&known));
        known.note_meeting(&me, &meeting("0/0/c", 1, 1));
        known.note(&me, [&ended(40), &started(30)], false);
        assert!(knows(&known));
        // It ended while the connection was down: only the history tells.
        known.miss();
        known.note(&me, [&ended(50)], false);
        assert!(!knows(&known));
    }

    /// A call with a person ends as one of the two leaves, answered or not, whatever Telemost has said
    /// of it but that a third one was there: then it never does, whoever is left (#88).
    #[test]
    fn a_call_with_a_person_ends_unless_others_have_joined() {
        let me = UserId("aa".into());
        for (people, ends) in [
            (&[][..], true),
            (&[0], true),
            (&[1], true),
            (&[1, 2], true),
            (&[1, 2, 1, 0], true),
            (&[3], false),
            (&[1, 2, 3], false),
            (&[1, 2, 3, 2, 1, 0], false),
        ] {
            let mut known = KnownCalls::default();
            let call = known.personal(1, &me, "aa_bb", &link(7));
            for &n in people {
                known.note_meeting(&me, &meeting("aa_bb", 7, n));
            }
            // The connection broke: what was said stands.
            known.miss();
            assert_eq!(call.ends(), ends, "{people:?}");
        }
        // Of another chat or another meeting.
        let mut known = KnownCalls::default();
        let call = known.personal(1, &me, "aa_bb", &link(7));
        known.note_meeting(&me, &meeting("aa_cc", 7, 3));
        known.note_meeting(&me, &meeting("aa_bb", 8, 3));
        assert!(call.ends());
    }

    /// What Telemost said of a call is of that one alone, not of the next one in the same meeting; and
    /// it counts if it came before the user answered.
    #[test]
    fn a_call_with_a_person_is_told_from_the_next_one() {
        let me = UserId("aa".into());
        let mut known = KnownCalls::default();
        known.note_meeting(&me, &meeting("aa_bb", 7, 3));
        known.note_meeting(&me, &meeting("aa_bb", 7, 2));
        let first = known.personal(1, &me, "aa_bb", &link(7));
        assert!(!first.ends(), "others were there before the user");
        let over = Meeting {
            ended: true,
            ..meeting("aa_bb", 7, 0)
        };
        known.note_meeting(&me, &over);
        let second = known.personal(1, &me, "aa_bb", &link(7));
        assert!(second.ends() && !first.ends());
        // The same where only the note of its end came.
        known.note_meeting(&me, &meeting("aa_bb", 7, 3));
        assert!(!second.ends());
        let (url, reason, seconds) = (link(7), None, None);
        let ended = note("aa_bb", CallNote::Ended { url, reason, seconds });
        known.note(&me, [&ended], true);
        assert!(known.personal(1, &me, "aa_bb", &link(7)).ends());
        // Calls that are gone are not kept.
        drop((first, second));
        let _last = known.personal(1, &me, "aa_bb", &link(7));
        assert_eq!(known.personal.len(), 1);
    }

    /// The person to ring is the other side of the user's own direct chat, never one of a chat
    /// between two others (#88).
    #[test]
    fn a_call_rings_only_the_other_side_of_ones_own_chat() {
        let me = UserId("aa".into());
        let bb = Ok(Some(UserId("bb".into())));
        assert_eq!(person_to_ring("aa_bb", &me), bb);
        assert_eq!(person_to_ring("bb_aa", &me), bb);
        for other in ["aa_aa", "0/0/aa_bb", "1/0/x", "0/58/x"] {
            assert_eq!(person_to_ring(other, &me), Ok(None), "{other}");
        }
        assert!(person_to_ring("bb_cc", &me).is_err());
        assert!(person_to_ring("bb_cc_aa", &me).is_err());
    }
}

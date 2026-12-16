//! The session: startup, backend subscriptions, reconnection, sign-out and the app update.

use leptos::prelude::*;
use leptos::task::spawn_local;
use mostik_core::*;

use crate::app::{BootRetry, Ctx, Phase};
use crate::bridge::{self, LiveEvent};
use crate::i18n::tr;

use super::call_activity::{check_calls, observe_notes};
use super::chats::{forget_fresh, jump_to_message, load_latest, open_chat};
use super::events::handle_event;
use super::people::refresh_presence;
use super::snapshot::{keep_known, recount_loaded};
use super::threads::{load_thread, load_threads};

/// Startup retries the password store once after a pause. A click on either login action
/// changes the phase immediately and cancels that pending attempt.
pub fn bootstrap(c: Ctx, auto_retry: bool) {
    if !auto_retry && !matches!(c.phase.get_untracked(), Phase::Login { retry: Some(_), .. }) {
        return;
    }
    c.phase.set(Phase::Loading(tr().connecting));
    spawn_local(async move {
        apply_boot_result(c, bridge::bootstrap().await, auto_retry);
        if waiting_to_retry(&c.phase.get_untracked()) {
            set_timeout(
                move || {
                    if c.phase.try_with_untracked(waiting_to_retry) == Some(true) {
                        bootstrap(c, false);
                    }
                },
                std::time::Duration::from_secs(4),
            );
        }
    });
}

fn waiting_to_retry(phase: &Phase) -> bool {
    matches!(
        phase,
        Phase::Login {
            retry: Some(BootRetry::Automatic),
            ..
        }
    )
}

pub fn apply_boot(c: Ctx, boot: Result<bridge::Boot, String>) {
    apply_boot_result(c, boot, false);
}

fn apply_boot_result(c: Ctx, boot: Result<bridge::Boot, String>, auto_retry: bool) {
    match boot {
        Ok(bridge::Boot::Ready { mut snapshot }) => {
            // Another account than the one `localStorage` is of (a session expired and someone
            // else signed in): its keys go and the page loads again, as at a sign-out.
            if !same_owner(&snapshot.me.0) && window().location().reload().is_ok() {
                return;
            }
            super::events::apply_held_roles(&mut snapshot.chats);
            recount_loaded(&mut snapshot);
            forget_gone_chats(c, &snapshot);
            // The chat open when Mostik closed, with its thread, if the user is still in it; else
            // the first one. Read before anything opens: opening saves what is open.
            // Not one the user hid with "×": opening it would bring it back to the sidebar.
            let open = crate::opened::load_open().filter(|o| {
                snapshot
                    .chats
                    .iter()
                    .any(|ch| ch.id == o.chat && !c.hidden.with_untracked(|h| crate::hidden::hides(h, ch)))
            });
            let first = snapshot.sections.iter().flat_map(|s| s.chats.first()).next().cloned();
            observe_notes(c, &snapshot.messages, false);
            c.snap.set(*snapshot);
            c.phase.set(Phase::Ready);
            if let Some(note) = sign_out_note(false) {
                c.error.set(Some(note));
            }
            c.online.set(true);
            check_calls(c);
            refresh_presence(c);
            load_threads(c);
            super::plugins::load_plugins(c);
            match open {
                Some(crate::opened::Open { chat, thread }) => {
                    crate::opened::set_restoring(thread.is_some());
                    open_chat(c, chat.clone());
                    if let Some(parent) = thread {
                        reopen_thread(c, chat, parent);
                    }
                }
                None => {
                    if let Some(id) = first {
                        open_chat(c, id);
                    }
                }
            }
        }
        Ok(bridge::Boot::NeedLogin { reason }) => c.phase.set(Phase::Login {
            reason: sign_out_note(false).or(reason),
            retry: None,
        }),
        Err(e) => {
            let store_unavailable = e == mostik_ipc::cmd::SESSION_STORE_UNAVAILABLE;
            c.phase.set(failed_boot(
                session_note(e),
                sign_out_note(store_unavailable),
                store_unavailable,
                auto_retry,
            ));
        }
    }
}

fn failed_boot(error: String, note: Option<String>, store_unavailable: bool, auto_retry: bool) -> Phase {
    // If signing out failed, let the user decide whether to reopen the saved session.
    let retry = store_unavailable.then_some(if auto_retry && note.is_none() {
        BootRetry::Automatic
    } else {
        BootRetry::Manual
    });
    let reason = match note {
        Some(note) if store_unavailable => format!("{note} {error}"),
        Some(note) => note,
        None => error,
    };
    Phase::Login {
        reason: Some(reason),
        retry,
    }
}

fn session_note(reason: String) -> String {
    match reason.as_str() {
        mostik_ipc::cmd::SESSION_STORE_UNAVAILABLE => tr().session_store_unavailable.into(),
        mostik_ipc::cmd::SESSION_DELETE_FAILED => tr().session_delete_failed.into(),
        mostik_ipc::cmd::SAVED_SESSION_CORRUPT => tr().saved_session_corrupt.into(),
        mostik_ipc::cmd::SAVED_SESSION_MISSING => tr().saved_session_missing.into(),
        _ => reason,
    }
}

/// The thread open when Mostik closed opens again once the chat's history is in: from the feed,
/// or, with a parent older than the latest page, as from the "Threads" page, the parent asked for
/// alone. Not if the user has gone elsewhere meanwhile. What is open is saved again after it.
fn reopen_thread(c: Ctx, chat: ChatId, parent: Timestamp) {
    spawn_local(async move {
        if c.live {
            // Joins the load `open_chat` started.
            load_latest(c, &chat).await;
        }
        let still_here = {
            let chat = chat.clone();
            move || {
                c.current.with_untracked(|cur| cur == &chat)
                    && c.thread.with_untracked(Option::is_none)
                    && c.profile.with_untracked(Option::is_none)
                    && c.editing.with_untracked(Option::is_none)
                    && !c.view.get_untracked().is_home_page()
                    && c.phase.with_untracked(|p| *p == Phase::Ready)
            }
        };
        let in_feed = c.snap.with_untracked(|s| {
            s.messages
                .iter()
                .any(|m| m.chat_id == chat && m.ts == parent && m.thread_parent.is_none())
        });
        // A parent that could not be asked for (no connection) keeps the thread saved for the
        // next start.
        let mut failed = false;
        let restored = Some((chat.clone(), parent));
        if in_feed {
            if still_here() {
                super::threads::set_restored(restored);
                super::threads::open_thread(c, parent);
            }
        } else if c.live {
            match super::chats::pinned_message(c, &chat, parent).await {
                Ok(Some(m)) if still_here() => {
                    super::threads::set_restored(restored);
                    super::threads::open_followed_thread(c, m);
                }
                Ok(_) => {}
                Err(_) => failed = still_here(),
            }
        }
        super::threads::set_restored(None);
        crate::opened::set_restoring(false);
        // Not while signing out: the keys are being cleared.
        let (now, thread) = (c.current.get_untracked(), c.thread.get_untracked());
        if !failed && !now.0.is_empty() && c.phase.with_untracked(|p| *p == Phase::Ready) {
            crate::opened::save_open(&crate::opened::Open { chat: now, thread });
        }
    });
}

/// History can omit a newly opened personal chat until its first message arrives.
pub(super) fn gone_at_startup(id: &ChatId, known: &std::collections::HashSet<&ChatId>) -> bool {
    !id.is_personal() && !known.contains(id)
}

/// Drops drafts, outgoing messages and sidebar preferences for chats the user has left.
fn forget_gone_chats(c: Ctx, s: &Snapshot) {
    // An empty chat list is more likely a failure than an account without chats.
    if s.chats.is_empty() {
        return;
    }
    let known: std::collections::HashSet<&ChatId> = s.chats.iter().map(|ch| &ch.id).collect();
    crate::app::drafts::forget_chats(c, |id| gone_at_startup(id, &known));
    if c.hidden.with_untracked(|h| h.keys().any(|id| !known.contains(id))) {
        c.hidden.update(|h| h.retain(|id, _| known.contains(id)));
    }
    if c.kept.with_untracked(|k| k.iter().any(|id| !known.contains(id))) {
        c.kept.update(|k| k.retain(|id| known.contains(id)));
    }
    if c.chat_order
        .with_untracked(|o| o.values().flatten().any(|id| !known.contains(id)))
    {
        c.chat_order.update(|o| {
            o.retain(|_, ids| {
                ids.retain(|id| known.contains(id));
                !ids.is_empty()
            })
        });
    }
}

/// Keys of `localStorage` that outlive a sign-out: preferences of this computer rather than of
/// the account. The rest of Mostik's keys (drafts, hidden chats, the chat order, the chosen
/// organization, recent emoji…) belong to the account and go with it.
const DEVICE_KEYS: [&str; 3] = ["mostik.settings", "mostik.sidebar_w", "mostik.thread_w"];

/// What went wrong while signing out, kept in `sessionStorage` for the login screen after the
/// reload.
const SIGN_OUT_NOTE: &str = "mostik.sign_out_note";

/// Which account the keys of `localStorage` are of.
const OWNER_KEY: &str = "mostik.owner";

/// Whether the keys of `localStorage` are of account `me` (an account not known yet takes them,
/// one whose ID is not known, the stand-in `me`, changes nothing). For another account they go,
/// all but the device's, and `me` is noted: `false` then, for the page to load again.
fn same_owner(me: &str) -> bool {
    let Some(storage) = crate::storage::local() else {
        return true;
    };
    if me.len() < 16 {
        return true;
    }
    match storage.get_item(OWNER_KEY).ok().flatten() {
        Some(owner) if owner == me => true,
        None => {
            let _ = storage.set_item(OWNER_KEY, me);
            true
        }
        Some(_) => {
            forget_account_keys();
            let _ = storage.set_item(OWNER_KEY, me);
            false
        }
    }
}

/// Removes the account's keys from `localStorage`: all of Mostik's but the device's.
fn forget_account_keys() {
    if let Some(storage) = crate::storage::local() {
        let keys: Vec<String> = (0..storage.length().unwrap_or(0))
            .filter_map(|i| storage.key(i).ok().flatten())
            .filter(|k| k.starts_with("mostik.") && !DEVICE_KEYS.contains(&k.as_str()))
            .collect();
        for key in keys {
            let _ = storage.remove_item(&key);
        }
    }
}

/// "Sign out": the backend ends the Yandex ID session and clears what it kept; then the
/// account's keys leave `localStorage` and the page loads again, so nothing of the account stays
/// in memory either. The login screen shows any problem on the way.
pub fn sign_out(c: Ctx) {
    c.phase.set(Phase::Loading(tr().signing_out));
    spawn_local(async move {
        let problem = bridge::logout().await.err().map(session_note);
        forget_account_keys();
        if let (Some(problem), Some(session)) = (&problem, window().session_storage().ok().flatten()) {
            let _ = session.set_item(SIGN_OUT_NOTE, problem);
        }
        if window().location().reload().is_err() {
            c.phase.set(Phase::Login {
                reason: problem,
                retry: None,
            });
        }
    });
}

/// Keep the sign-out warning across password-store retries until startup has a definitive result.
fn sign_out_note(keep: bool) -> Option<String> {
    let session = window().session_storage().ok().flatten()?;
    let note = session.get_item(SIGN_OUT_NOTE).ok().flatten()?;
    if !keep {
        let _ = session.remove_item(SIGN_OUT_NOTE);
    }
    Some(note)
}

/// Subscriptions to backend events.
pub fn subscribe(c: Ctx) {
    spawn_local(async move {
        bridge::listen(bridge::EVENT, move |ev: LiveEvent| handle_event(c, ev)).await;
        bridge::listen(bridge::OPEN_EVENT, move |t: bridge::OpenTarget| {
            jump_to_message(c, t.chat_id, t.ts, t.thread_parent);
        })
        .await;
        bridge::listen(bridge::DRAG_EVENT, move |at: Option<(f64, f64)>| {
            let zone = at.and_then(|(x, y)| crate::compose::drop_zone_logical(c, x, y));
            crate::compose::highlight_drop(zone);
        })
        .await;
        bridge::listen(bridge::FILES_EVENT, move |d: bridge::Dropped| {
            crate::compose::highlight_drop(None);
            if let Some(zone) = crate::compose::drop_zone_logical(c, d.x, d.y) {
                super::attach_files(c, c.current.get_untracked(), zone.thread(c), d.files);
            }
        })
        .await;
        bridge::listen(bridge::CALL_ACTION_EVENT, move |r: bridge::CallRequest| {
            super::call_request(c, r)
        })
        .await;
        bridge::listen(bridge::CALL_EVENT, move |call: Option<bridge::CallInfo>| {
            if call.is_some() {
                c.notice.set(None);
            }
            c.call.set(call);
        })
        .await;
        if let Ok(call) = bridge::current_call().await {
            c.call.set(call);
        }
        let rang = std::rc::Rc::new(std::cell::Cell::new(false));
        let heard = rang.clone();
        bridge::listen(bridge::UPLOAD_EVENT, move |p: bridge::UploadProgress| {
            super::upload_progress(c, p)
        })
        .await;
        bridge::listen(bridge::DOWNLOAD_EVENT, move |p: bridge::DownloadProgress| {
            crate::app::download_progress(c, p)
        })
        .await;
        bridge::listen(bridge::VOICE_EVENT, move |v: bridge::VoiceEnded| {
            crate::app::voice_ended(c, &v.file_id)
        })
        .await;
        bridge::listen(bridge::RING_EVENT, move |ring: Option<bridge::Ring>| {
            heard.set(true);
            c.ring.set(ring)
        })
        .await;
        // A call may have started ringing before the subscription. An event that came meanwhile
        // is newer than the answer: the dialog it opened or closed stays so.
        if let Ok(ring) = bridge::ring_info().await
            && !rang.get()
        {
            c.ring.set(ring);
        }
        bridge::listen(bridge::SIGNED_OUT_EVENT, move |reason: String| {
            // What plugins offered for the chats, and a notice of the session's, go with it.
            c.offers.set(vec![]);
            c.notice.set(None);
            c.phase.set(Phase::Login {
                reason: Some(session_note(reason)),
                retry: None,
            });
        })
        .await;
        bridge::listen(bridge::PLUGINS_EVENT, move |ev: bridge::PluginEvent| {
            super::plugins::plugin_event(c, ev)
        })
        .await;
        bridge::listen(bridge::SNAPSHOT_EVENT, move |snapshot: Snapshot| {
            reconnected(c, snapshot)
        })
        .await;
        bridge::listen(
            bridge::EMOJI_EVENT,
            move |sets: Vec<mostik_core::custom_emoji::EmojiSet>| c.custom.set(sets),
        )
        .await;
        if let Ok(sets) = bridge::custom_emoji().await {
            c.custom.set(sets);
        }
        bridge::listen(bridge::UPDATE_EVENT, move |status: bridge::UpdateStatus| {
            c.update.set(status)
        })
        .await;
        // The first check may have finished before the subscription.
        if let Ok(status) = bridge::update_status().await {
            c.update.set(status);
        }
    });
}

/// The fresh snapshot after a reconnection. The chat list, counters and presence come from it
/// (a chat whose unread messages are all loaded counts them itself, see [`recount_loaded`]),
/// but the messages already shown stay (the snapshot has only the last one of each chat), so the
/// open chat does not blank out; it then gets its latest page in place, keeping an edit in
/// progress. An open thread stays and gets the replies missed while offline.
fn reconnected(c: Ctx, fresh: Snapshot) {
    forget_fresh(c);
    observe_notes(c, &fresh.messages, false);
    // Directory profiles may have changed meanwhile: they load again when opened, all but the
    // one on screen.
    let open = c.profile.get_untracked();
    c.profiles.update(|p| p.retain(|id, _| Some(id) == open.as_ref()));
    let deleted = c.deleted.get_untracked();
    // Chats the user is no longer in: nothing kept of them (their place, a search found in them).
    let gone: Vec<ChatId> = c.snap.with_untracked(|s| {
        s.chats
            .iter()
            .filter(|ch| !fresh.chats.is_empty() && fresh.chat(&ch.id).is_none())
            .map(|ch| ch.id.clone())
            .collect()
    });
    for id in &gone {
        super::nav::forget(id);
        super::threads::forget_chat(c, id);
    }
    c.kept_unread
        .with_untracked(|kept| c.snap.update(|s| merge_fresh(s, fresh, &deleted, kept)));
    check_calls(c);
    refresh_presence(c);
    load_threads(c);
    let current = c.current.get_untracked();
    if !current.0.is_empty() {
        if let Some(parent) = c.thread.get_untracked() {
            load_thread(c, current.clone(), parent, false);
        }
        spawn_local(async move { load_latest(c, &current).await });
    }
}

/// The fresh snapshot `fresh` in place of `s` after a reconnection (see [`reconnected`]). `deleted`
/// are the messages deleted this session: the snapshot may have been taken before a deletion came,
/// and would bring the message back. A chat the user keeps unread (`kept`, see `Ctx::kept_unread`)
/// keeps its read position here, whatever was read elsewhere meanwhile, and Telemost's count is
/// taken from it.
fn merge_fresh(
    s: &mut Snapshot,
    mut fresh: Snapshot,
    deleted: &std::collections::VecDeque<(ChatId, Timestamp)>,
    kept: &super::KeptUnread,
) {
    let old = std::mem::take(&mut s.messages);
    // The snapshot has no presence (everyone is offline in it): known people keep theirs
    // until the poll, otherwise every dot turns gray after each reconnection.
    for u in &mut fresh.users {
        if let Some(known) = s.users.iter().find(|x| x.id == u.id) {
            u.presence = known.presence;
            u.availability = known.availability;
            u.status = known.status.clone();
        }
    }
    fresh.learn_users(std::mem::take(&mut s.users));
    // A role change that came while the snapshot was on its way is newer than the snapshot's.
    super::events::apply_held_roles(&mut fresh.chats);
    for ch in &mut fresh.chats {
        ch.personal_mentions
            .retain(|ts| !deleted.contains(&(ch.id.clone(), *ts)));
        if let Some(known) = s.chat(&ch.id).and_then(|k| k.role) {
            ch.keep_newer_role(known);
        }
        if kept.contains_key(&ch.id)
            && let Some(seen) = s.chat(&ch.id).and_then(|k| k.seen_seq)
        {
            ch.seen_seq = Some(seen);
            ch.unread = u32::try_from(ch.last_seq.saturating_sub(seen)).unwrap_or(u32::MAX);
        }
    }
    let mut messages: Vec<Message> = fresh
        .messages
        .into_iter()
        .filter(|m| !deleted.contains(&(m.chat_id.clone(), m.ts)))
        .map(|m| keep_known(m, &old))
        .collect();
    // Not those of a chat the user is no longer in (left or removed while offline): search would
    // still find them. An empty chat list is more likely a failure than an account without chats.
    let known: std::collections::HashSet<ChatId> = fresh.chats.iter().map(|ch| ch.id.clone()).collect();
    let gone = |m: &Message| !known.is_empty() && !known.contains(&m.chat_id);
    for m in old {
        if !gone(&m) && !messages.iter().any(|x| x.chat_id == m.chat_id && x.ts == m.ts) {
            messages.push(m);
        }
    }
    fresh.messages = messages;
    *s = fresh;
    // Telemost's counts take in the messages deleted since they came.
    recount_loaded(s);
}

/// Installs the available update; the app restarts on success, so only an error comes back.
pub fn install_update(c: Ctx) {
    spawn_local(async move {
        if let Err(e) = bridge::install_update().await {
            let message = if e == mostik_ipc::cmd::UPDATE_FAILED {
                tr().update_failed.into()
            } else {
                e
            };
            c.error.set(Some(message));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_store_shows_the_sign_out_warning_and_offers_retries() {
        let failed = |automatic| failed_boot("Store locked.".into(), Some("Sign-out failed.".into()), true, automatic);
        assert!(waiting_to_retry(&failed_boot("Store locked.".into(), None, true, true)));
        assert!(!waiting_to_retry(&failed(true)));
        assert!(!waiting_to_retry(&failed(false)));
        assert!(!waiting_to_retry(&Phase::Loading("Connecting")));
        assert!(matches!(failed(false), Phase::Login {
            reason: Some(text), retry: Some(BootRetry::Manual),
        } if text == "Sign-out failed. Store locked."));
    }

    #[test]
    fn other_boot_errors_keep_the_sign_out_warning_without_a_retry() {
        let phase = failed_boot("Network error.".into(), Some("Sign-out failed.".into()), false, true);
        assert!(matches!(phase, Phase::Login { reason: Some(text), retry: None } if text == "Sign-out failed."));
    }

    fn message(ts: Timestamp, seq_no: u64, text: &str) -> Message {
        Message {
            chat_id: ChatId("general".into()),
            ts,
            author: UserId("anna".into()),
            text: text.into(),
            thread_parent: None,
            edited: false,
            important: false,
            reactions: vec![],
            thread: None,
            seq_no,
            attachments: vec![],
            forwarded: vec![],
            call: None,
            system: None,
            media: None,
            personal_mention: false,
            reads: None,
        }
    }

    #[test]
    fn unloaded_mentions_survive_startup_reconnect_and_partial_reads() {
        let id = ChatId("general".into());
        let mut s = mostik_core::mock::demo(1_794_300_000_000_000);
        s.chats.retain(|ch| ch.id == id);
        let ch = &mut s.chats[0];
        ch.set_notify_level(NotifyLevel::Mentions);
        (ch.unread, ch.last_seq, ch.seen_seq) = (20, 20, Some(0));
        ch.personal_mentions = [1600].into();
        ch.mentions = 1;
        s.messages = vec![message(2000, 20, "last")];
        recount_loaded(&mut s);
        assert_eq!(s.unread_badge(), (UnreadBadge::Mention, 1));
        assert!(s.chats[0].shows_unread());
        assert!(crate::hidden::came_back(&s.chats[0], 5));

        let mut fresh = s.clone();
        let ch = &mut fresh.chats[0];
        (ch.unread, ch.last_seq) = (30, 30);
        ch.personal_mentions.insert(2400);
        ch.mentions = 2;
        fresh.messages = vec![message(3000, 30, "@all")];
        merge_fresh(&mut s, fresh, &Default::default(), &Default::default());
        assert_eq!(s.unread_badge(), (UnreadBadge::Mention, 2));
        assert_eq!(s.chats[0].mentions, 3);

        // A partial page overlaps one server entry. It contributes exactly once.
        let mut m = message(2400, 24, "@Ivan Petrov");
        m.personal_mention = true;
        s.messages.push(m);
        crate::ops::snapshot::recount_chat(&mut s, &id, &[]);
        assert_eq!(s.chats[0].counted_mentions(), 2);
        // The marker is for an unloaded message between the two mentions.
        assert!(s.read_chat_to(&id, 17, 1700, &[]));
        assert_eq!(s.chats[0].personal_mentions, [2400].into());
        s.read_chat(&id);
        assert_eq!(s.unread_badge(), (UnreadBadge::None, 0));
        assert!(s.chats[0].personal_mentions.is_empty());
    }

    /// A deleted unread message stays out of the count after a reconnection, whether the loaded
    /// feed has every unread message or not, and the snapshot does not bring it back.
    #[test]
    fn a_deleted_unread_message_stays_out_of_the_count_after_a_reconnection() {
        let general = ChatId("general".into());
        // Loaded: 7 (read), 8 (a mention); 9 came and was deleted.
        let mut s = mostik_core::mock::demo(1_794_300_000_000_000);
        s.messages = vec![message(700, 7, "read"), message(800, 8, "@all news")];
        crate::ops::snapshot::note_deleted(&general, 9);
        let deleted = std::collections::VecDeque::from([(general.clone(), 900)]);
        let fresh = |last_seq, unread, last: Message| {
            let mut fresh = mostik_core::mock::demo(1_794_300_000_000_000);
            let ch = fresh.chats.iter_mut().find(|ch| ch.id == general).unwrap();
            (ch.unread, ch.mentions, ch.last_seq, ch.seen_seq) = (unread, 0, last_seq, Some(7));
            fresh.messages = vec![last];
            fresh
        };
        let counts = |s: &Snapshot| s.chat(&general).map(|ch| (ch.unread, ch.mentions));
        // The snapshot was taken before the deletion came: Telemost counts 8 and 9, and its last
        // message is 9. It does not come back, and only 8 counts, with its mention.
        let mut a = s.clone();
        merge_fresh(
            &mut a,
            fresh(9, 2, message(900, 9, "deleted")),
            &deleted,
            &Default::default(),
        );
        assert!(!a.messages.iter().any(|m| m.ts == 900));
        assert_eq!(counts(&a), Some((1, 1)));
        // 10 and 11 came while offline, the snapshot has only 11: Telemost's count of 4 less the
        // deletion known, the mention of what is loaded.
        merge_fresh(
            &mut s,
            fresh(11, 4, message(1100, 11, "last")),
            &deleted,
            &Default::default(),
        );
        assert_eq!(counts(&s), Some((3, 1)));
    }

    /// A chat the user keeps unread here stays unread through a reconnection, though it was read
    /// on another device meanwhile; what came while offline counts too.
    #[test]
    fn a_chat_kept_unread_stays_unread_through_a_reconnection() {
        let general = ChatId("general".into());
        let mut s = mostik_core::mock::demo(1_794_300_000_000_000);
        s.messages = vec![message(700, 7, "read"), message(800, 8, "@all news")];
        if let Some(ch) = s.chats.iter_mut().find(|ch| ch.id == general) {
            (ch.unread, ch.mentions, ch.last_seq, ch.seen_seq) = (1, 1, 8, Some(7));
        }
        let mut kept = crate::ops::KeptUnread::new();
        crate::ops::messages::mark_unread_in(&mut s, &mut kept, &message(800, 8, "@all news"), 1);
        // Read to the end on another device; 9 came while offline.
        let mut fresh = mostik_core::mock::demo(1_794_300_000_000_000);
        let ch = fresh.chats.iter_mut().find(|ch| ch.id == general).unwrap();
        (ch.unread, ch.mentions, ch.last_seq, ch.seen_seq) = (0, 0, 9, Some(9));
        fresh.messages = vec![message(900, 9, "last")];
        merge_fresh(&mut s, fresh, &Default::default(), &kept);
        let ch = s.chat(&general).unwrap();
        assert_eq!((ch.unread, ch.mentions, ch.seen_seq), (2, 1, Some(7)));
    }

    /// The messages of a chat the user left or was removed from while offline go with it after a
    /// reconnection: search would find them still.
    #[test]
    fn a_chat_lost_while_offline_takes_its_messages_along() {
        let general = ChatId("general".into());
        let mut s = mostik_core::mock::demo(1_794_300_000_000_000);
        s.messages = vec![message(700, 7, "private plans")];
        let mut fresh = mostik_core::mock::demo(1_794_300_000_000_000);
        fresh.chats.retain(|ch| ch.id != general);
        fresh.messages = vec![];
        merge_fresh(&mut s, fresh, &Default::default(), &Default::default());
        assert!(s.messages.iter().all(|m| m.chat_id != general));
        // Still in the chat: what was loaded stays.
        let mut s = mostik_core::mock::demo(1_794_300_000_000_000);
        s.messages = vec![message(700, 7, "plans")];
        let mut fresh = mostik_core::mock::demo(1_794_300_000_000_000);
        fresh.messages = vec![];
        merge_fresh(&mut s, fresh, &Default::default(), &Default::default());
        assert_eq!(s.messages.len(), 1);
    }
}

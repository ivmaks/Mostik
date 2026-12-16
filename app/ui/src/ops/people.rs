//! People: profiles, direct messages, presence and the user's own status.

use leptos::prelude::*;
use leptos::task::spawn_local;
use mostik_core::*;

use crate::app::{Ctx, Phase};
use crate::bridge;
use crate::i18n::tr;

use super::chats::open_chat;
use super::snapshot::sort_sections;
use super::{failed, now_mcs};

/// Opens the "Profile" panel (over the thread or the details, which come back when it closes) and
/// loads data from the directory.
pub fn open_profile(c: Ctx, user: UserId) {
    super::nav::open_profile(c, user.clone());
    if !c.live || c.profiles.with_untracked(|p| p.contains_key(&user)) {
        return;
    }
    spawn_local(async move {
        match bridge::user_profile(&user.0).await {
            Ok(p) => c.profiles.update(|m| {
                m.insert(user, p);
            }),
            Err(e) => failed(c, tr().err_profile, e),
        }
    });
}

/// "Message" in a profile: opens the direct chat, creating it if needed.
pub fn message_user(c: Ctx, user: UserId) {
    let existing = c.snap.with_untracked(|s| {
        s.chats
            .iter()
            .find(|ch| match &ch.kind {
                ChatKind::Direct { peer } => peer == &user,
                ChatKind::Notes => user == s.me,
                _ => false,
            })
            .map(|ch| ch.id.clone())
    });
    if let Some(id) = existing {
        // In the direct chat itself the profile closes: the field is under it. Opened elsewhere,
        // it stays with the chat it was opened in, to go back to.
        if c.current.with_untracked(|cur| *cur == id) && c.profile.with_untracked(|p| p.as_ref() == Some(&user)) {
            super::nav::close_profile(c);
        }
        return open_chat(c, id);
    }
    if !c.live {
        return;
    }
    spawn_local(async move {
        match bridge::open_dm(&user.0).await {
            Ok(dm) => open_chat(c, add_direct_chat(c, dm)),
            Err(e) => failed(c, tr().err_open_dm, e),
        }
    });
}

/// Puts a direct chat `open_dm` opened into the list, with its peer: a new chat is in neither
/// until the next start. A name or photo the directory did not give comes from the profile the
/// user opened the chat from. Returns the chat's id.
pub(super) fn add_direct_chat(c: Ctx, dm: mostik_ipc::DirectChat) -> ChatId {
    let mostik_ipc::DirectChat { mut chat, mut peer } = dm;
    super::events::apply_held_roles(std::slice::from_mut(&mut chat));
    if let Some(p) = c.profiles.with_untracked(|m| m.get(&peer.id).cloned()) {
        if !peer.has_name() && !p.display_name.is_empty() {
            peer.display_name = p.display_name;
        }
        peer.avatar = peer.avatar.or(p.avatar);
    }
    let id = chat.id.clone();
    c.snap.update(|s| {
        s.learn_users(vec![peer]);
        if s.chat(&id).is_some() {
            return;
        }
        let section = chat.home_section();
        if let Some(sec) = s.sections.iter_mut().find(|sec| sec.id == section)
            && !sec.chats.contains(&id)
        {
            sec.chats.push(id.clone());
        }
        s.chats.push(chat);
        sort_sections(s);
    });
    id
}

/// How long after their last `Heartbeat` a person stays online. Phones send it less often than once
/// a minute, so a short window would make the dot blink.
const ONLINE_WINDOW_MS: f64 = 10.0 * 60.0 * 1000.0;

/// How often everyone's presence is asked for. Telemost pushes only the heartbeats of a focused
/// window: someone working in another window is known online from these polls alone, so two of
/// them fit into [`ONLINE_WINDOW_MS`], should one fail. The subscription they renew lives 10 minutes.
pub const PRESENCE_EVERY: std::time::Duration = std::time::Duration::from_secs(4 * 60);

thread_local! {
    /// When the last `Heartbeat` of each person was (local time, ms), pushed or found by a poll.
    static LAST_HEARTBEAT: std::cell::RefCell<std::collections::HashMap<UserId, f64>> =
        Default::default();
    /// The people the last poll asked about, and those asked about since.
    static ASKED: std::cell::RefCell<std::collections::HashSet<UserId>> = Default::default();
    /// When the status shown of each person was told (local time, ms): a push when it came, a poll
    /// when it was asked for.
    static STATUS_AT: std::cell::RefCell<std::collections::HashMap<UserId, f64>> = Default::default();
}

/// Leaves out the statuses of `list`, told at `at`, that are older than those shown: a poll that
/// answers late, after a push or a poll asked later.
fn drop_stale_statuses(told: &mut std::collections::HashMap<UserId, f64>, list: &mut [PresenceInfo], at: f64) {
    for p in list.iter_mut().filter(|p| !p.status_unknown) {
        match told.get(&p.user) {
            Some(&shown) if shown > at => p.status_unknown = true,
            _ => _ = told.insert(p.user.clone(), at),
        }
    }
}

/// Records what a poll found, unless a push has brought a newer heartbeat.
fn note_polled(last: &mut std::collections::HashMap<UserId, f64>, list: &[PresenceInfo], now: f64) {
    for p in list {
        if let Some(ago) = p.heartbeat_ago_ms {
            let at = last.entry(p.user.clone()).or_insert(f64::MIN);
            *at = at.max(now - ago as f64);
        }
    }
}

/// Records freshness even when a heartbeat changes nothing the UI displays.
pub(super) fn heartbeat(snap: RwSignal<Snapshot>, user: UserId, now: f64) {
    LAST_HEARTBEAT.with_borrow_mut(|m| m.insert(user.clone(), now));
    snap.try_maybe_update(|s| (set_online(s, &user), ()));
}

fn set_online(s: &mut Snapshot, user: &UserId) -> bool {
    if let Some(u) = s.users.iter_mut().find(|u| &u.id == user)
        && u.presence != Presence::Online
    {
        u.presence = Presence::Online;
        return true;
    }
    false
}

/// Applies presence and statuses pushed or set now to the people of the snapshot.
pub fn apply_presence(c: Ctx, list: Vec<PresenceInfo>) {
    apply_told(c, list, js_sys::Date::now());
}

/// Applies presence and statuses to the people of the snapshot, as they were at `at`. We always count
/// ourselves as online: while Mostik runs, it sends `Heartbeat`. Others are online by their last
/// heartbeat, pushed or polled: the poll may lag behind the push.
fn apply_told(c: Ctx, mut list: Vec<PresenceInfo>, at: f64) {
    STATUS_AT.with_borrow_mut(|told| drop_stale_statuses(told, &mut list, at));
    let now = js_sys::Date::now();
    LAST_HEARTBEAT.with_borrow_mut(|m| {
        note_polled(m, &list, now);
        let fresh = |user: &UserId| m.get(user).is_some_and(|t| now - t < ONLINE_WINDOW_MS);
        c.snap.try_maybe_update(|s| (update_presence(s, list, fresh), ()));
    });
}

fn update_presence(s: &mut Snapshot, list: Vec<PresenceInfo>, fresh: impl Fn(&UserId) -> bool) -> bool {
    let mut changed = set_online(s, &s.me.clone());
    for mut p in list {
        let Some(u) = s.users.iter_mut().find(|u| u.id == p.user) else {
            continue;
        };
        if p.status_unknown {
            (p.availability, p.status) = (u.availability, u.status.clone());
        }
        // A pause echo carries no separate status timer. Keep the one we know only
        // while the same status is still set, including across presence polls.
        if u.id == s.me
            && p.availability == Availability::DoNotDisturb
            && let (Some(current), Some(incoming)) = (&u.status, &mut p.status)
            && incoming.until.is_none()
            && current.emoji == incoming.emoji
            && current.text == incoming.text
            && current.in_meeting == incoming.in_meeting
        {
            incoming.until = current.until;
        }
        let presence = match p.heartbeat_ago_ms {
            Some(_) if u.id != s.me => {
                if fresh(&u.id) {
                    Presence::Online
                } else {
                    Presence::Offline
                }
            }
            _ => u.presence,
        };
        if (u.presence, u.availability, &u.status) != (presence, p.availability, &p.status) {
            (u.presence, u.availability, u.status) = (presence, p.availability, p.status);
            changed = true;
        }
    }
    changed
}

/// Turns gray the people whose last `Heartbeat` is older than the online window: going offline is
/// not pushed.
pub fn expire_presence(c: Ctx) {
    let now = js_sys::Date::now();
    let stale: Vec<UserId> = LAST_HEARTBEAT.with_borrow(|m| {
        m.iter()
            .filter(|(_, t)| now - **t >= ONLINE_WINDOW_MS)
            .map(|(u, _)| u.clone())
            .collect()
    });
    if stale.is_empty() {
        return;
    }
    LAST_HEARTBEAT.with_borrow_mut(|m| m.retain(|u, _| !stale.contains(u)));
    let gone = c.snap.with_untracked(|s| {
        s.users
            .iter()
            .any(|u| u.id != s.me && u.presence == Presence::Online && stale.contains(&u.id))
    });
    if gone {
        c.snap.update(|s| {
            let me = s.me.clone();
            for u in s.users.iter_mut().filter(|u| u.id != me && stale.contains(&u.id)) {
                u.presence = Presence::Offline;
            }
        });
    }
}

fn direct_peers(s: &Snapshot) -> Vec<UserId> {
    let peer = |ch: &Chat| match &ch.kind {
        ChatKind::Direct { peer } => Some(peer.clone()),
        _ => None,
    };
    s.chats.iter().filter_map(peer).collect()
}

/// The people a poll asks about: the open profile, every direct chat peer and ourselves, then others
/// of the snapshot while there is room in one request.
fn to_poll(s: &Snapshot, profile: Option<UserId>) -> Vec<UserId> {
    let mut seen = std::collections::HashSet::new();
    // One not known would be asked about in vain, and seem asked about once they are.
    let profile = profile.filter(|id| s.user(id).is_some());
    let mut ids: Vec<UserId> = profile
        .into_iter()
        .chain(direct_peers(s))
        .chain([s.me.clone()])
        .filter(|id| seen.insert(id.clone()))
        .collect();
    let room = mostik_ipc::cmd::PRESENCE_MAX.saturating_sub(ids.len());
    let others = s.users.iter().map(|u| u.id.clone());
    ids.extend(others.filter(|id| seen.insert(id.clone())).take(room));
    ids
}

/// Requests the presence of everyone in the snapshot (the open profile and direct chat peers first).
pub fn refresh_presence(c: Ctx) {
    if !c.live {
        return;
    }
    let profile = c.profile.get_untracked();
    let ids = c.snap.with_untracked(|s| to_poll(s, profile));
    ASKED.set(ids.iter().cloned().collect());
    ask_presence(c, ids);
}

/// Asks about `ids` as many at a time as one request takes, one request after another.
fn ask_presence(c: Ctx, ids: Vec<UserId>) {
    spawn_local(async move {
        for batch in ids.chunks(mostik_ipc::cmd::PRESENCE_MAX) {
            let at = js_sys::Date::now();
            match bridge::presence(batch.iter().map(|id| id.0.clone()).collect()).await {
                Ok(list) => apply_told(c, list, at),
                Err(e) => return leptos::logging::warn!("presence: {e}"),
            }
        }
    });
}

/// Asks at once about a person the last poll did not cover, when their profile opens or a direct
/// chat with them appears: they would look offline until the next poll.
pub fn watch_new_people(c: Ctx) {
    let peers = Memo::new(move |_| c.snap.with(direct_peers));
    Effect::new(move |_| {
        let shown: Vec<UserId> = peers.get().into_iter().chain(c.profile.get()).collect();
        // The first poll of a session covers everyone.
        if !c.live || c.phase.get() != Phase::Ready || ASKED.with_borrow(|a| a.is_empty()) {
            return;
        }
        // One not in the snapshot is asked about once a direct chat brings them in.
        let known: Vec<UserId> = c
            .snap
            .with_untracked(|s| shown.into_iter().filter(|id| s.user(id).is_some()).collect());
        let new: Vec<UserId> = ASKED.with_borrow_mut(|a| known.into_iter().filter(|id| a.insert(id.clone())).collect());
        if !new.is_empty() {
            ask_presence(c, new);
        }
    });
}

/// Own name and photo from the directory, so a new profile picture shows up without a restart.
/// Runs when the window gets focus (the picture is changed in the browser or on another device),
/// at most once in 10 minutes.
pub fn refresh_me(c: Ctx) {
    thread_local! {
        static LAST: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
    }
    let now = js_sys::Date::now();
    if !c.live || c.phase.get_untracked() != Phase::Ready || now - LAST.get() < 10.0 * 60_000.0 {
        return;
    }
    LAST.set(now);
    let me = c.snap.with_untracked(|s| s.me.clone());
    spawn_local(async move {
        let Ok(p) = bridge::user_profile(&me.0).await else {
            return;
        };
        c.snap.update(|s| {
            if let Some(u) = s.users.iter_mut().find(|u| u.id == p.id) {
                if p.avatar.is_some() && u.avatar != p.avatar {
                    u.avatar = p.avatar.clone();
                }
                if !p.display_name.is_empty() && u.display_name != p.display_name {
                    u.display_name = p.display_name.clone();
                }
            }
        });
        c.profiles.update(|m| {
            m.insert(p.id.clone(), p);
        });
    });
}

/// Telemost has one duration for availability, the custom status and a notification pause.
pub enum StatusChange {
    Availability(Availability, Option<u64>),
    Custom(Option<CustomStatus>, Option<u64>),
}

impl StatusChange {
    fn resolve(self, s: &Snapshot, now: Timestamp) -> (Availability, Option<CustomStatus>, Option<Timestamp>) {
        let me = s.user(&s.me);
        let deadline = |seconds: u64| now + seconds * 1_000_000;
        match self {
            Self::Availability(availability, seconds) => {
                let status = me
                    .and_then(|u| u.status.as_ref())
                    .filter(|st| st.until.is_none_or(|t| t > now))
                    .cloned();
                // A new pause sets the wire duration but leaves the status timer intact.
                let until = seconds.map(deadline).or_else(|| status.as_ref()?.until);
                (availability, status, until)
            }
            Self::Custom(mut status, seconds) => {
                let pause = s.paused.filter(|p| p.active_at(now));
                let until = seconds.map(deadline);
                if let Some(st) = &mut status {
                    // The pause takes the wire duration. Keep the status timer for an early resume.
                    st.until = match me.and_then(|u| u.status.as_ref()) {
                        Some(old) if pause.is_some() && old.emoji == st.emoji && old.text == st.text => old.until,
                        _ => until,
                    };
                }
                if let Some(p) = pause {
                    return (Availability::DoNotDisturb, status, p.until);
                }
                // A stale availability must not restart a pause the clock already cleared.
                let availability = me
                    .map(|u| u.availability)
                    .filter(|&a| a != Availability::DoNotDisturb)
                    .unwrap_or_default();
                (availability, status, until)
            }
        }
    }
}

/// Even a fraction of a second left must not turn a timed status into an indefinite one.
fn remaining(until: Timestamp, now: Timestamp) -> u64 {
    (until - now).div_ceil(1_000_000)
}

pub fn set_status(c: Ctx, change: StatusChange) {
    let now = now_mcs();
    let (me, (availability, status, until)) = c.snap.with_untracked(|s| (s.me.clone(), change.resolve(s, now)));
    let duration = until.map(|t| remaining(t, now));
    let (emoji, text) = status
        .clone()
        .map_or((String::new(), String::new()), |s| (s.emoji, s.text));
    let apply = move |c: Ctx| {
        apply_presence(
            c,
            vec![PresenceInfo {
                user: me.clone(),
                heartbeat_ago_ms: None,
                availability,
                status: status.clone(),
                status_unknown: false,
            }],
        );
        // What Telemost will say in the `status` bucket a moment later.
        let pause = (availability == Availability::DoNotDisturb).then_some(Pause { until });
        if c.snap.with_untracked(|s| s.paused != pause) {
            c.snap.update(|s| s.paused = pause);
        }
    };
    if !c.live {
        return apply(c);
    }
    spawn_local(async move {
        match bridge::set_status(availability.code(), &emoji, &text, duration).await {
            Ok(()) => apply(c),
            Err(e) => failed(c, tr().err_status, e),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn saving_or_clearing_a_status_keeps_the_current_pause() {
        let mut s = mostik_core::mock::demo(0);
        let status = s.user(&s.me).unwrap().status.clone();
        let now = 100_000_000;
        let end = now + 3_600_000_000;
        s.paused = Some(Pause { until: Some(end) });
        for (st, seconds) in [(status.clone(), None), (status.clone(), Some(1800)), (None, None)] {
            let (a, saved, until) = StatusChange::Custom(st.clone(), seconds).resolve(&s, now);
            assert_eq!(a, Availability::DoNotDisturb);
            assert_eq!(remaining(until.unwrap(), now), 3600);
            assert_eq!(saved, st);
        }
        s.users.iter_mut().find(|u| u.id == s.me).unwrap().availability = Availability::DoNotDisturb;
        let (a, _, until) = StatusChange::Custom(status.clone(), Some(1800)).resolve(&s, end);
        assert_eq!(a, Availability::Default);
        assert_eq!(until, Some(end + 1_800_000_000));
        s.paused = Some(Pause { until: None });
        assert_eq!(StatusChange::Custom(status, Some(1800)).resolve(&s, now).2, None);
    }

    #[test]
    fn saving_during_a_pause_then_resuming_uses_only_the_status_timer() {
        let four_hours = Some(14_400_000_000);
        for (original, edit_text, edit_emoji, seconds, expected) in [
            (None, false, false, None, None),
            (four_hours, false, false, None, four_hours),
            (None, true, false, None, None),
            (four_hours, true, false, None, None),
            (four_hours, false, true, Some(3600), Some(3_700_000_000)),
        ] {
            let mut s = mostik_core::mock::demo(0);
            s.paused = Some(Pause {
                until: Some(1_800_000_000),
            });
            let me = s.users.iter_mut().find(|u| u.id == s.me).unwrap();
            me.availability = Availability::DoNotDisturb;
            let old = me.status.as_mut().unwrap();
            old.until = original;
            let mut edited = old.clone();
            edited.until = None;
            if edit_text {
                edited.text = "Vacation".into();
            }
            if edit_emoji {
                edited.emoji = "🏖".into();
            }
            let (availability, status, until) = StatusChange::Custom(Some(edited), seconds).resolve(&s, 100_000_000);
            assert_eq!(availability, Availability::DoNotDisturb);
            assert_eq!(until, Some(1_800_000_000));
            let mut echo = PresenceInfo {
                user: s.me.clone(),
                heartbeat_ago_ms: None,
                availability,
                status,
                status_unknown: false,
            };
            update_presence(&mut s, vec![echo.clone()], |_| false);
            echo.status.as_mut().unwrap().until = None;
            update_presence(&mut s, vec![echo], |_| false);
            let (_, saved, until) = StatusChange::Availability(Availability::Default, None).resolve(&s, 300_000_000);
            assert_eq!(saved.unwrap().until, expected);
            assert_eq!(until, expected);
        }
    }

    #[test]
    fn changing_availability_sends_only_the_time_left_on_the_status() {
        let mut s = mostik_core::mock::demo(0);
        let status = s.user(&s.me).unwrap().status.clone();
        let (_, timed, end) = StatusChange::Custom(status, Some(3600)).resolve(&s, 0);
        s.users.iter_mut().find(|u| u.id == s.me).unwrap().status = timed;
        for a in [Availability::Away, Availability::Default] {
            let now = 600_000_000;
            let (_, status, until) = StatusChange::Availability(a, None).resolve(&s, now);
            assert_eq!(status.unwrap().until, end);
            assert_eq!(remaining(until.unwrap(), now), 3000);
            assert_eq!(remaining(until.unwrap(), end.unwrap() - 1), 1);
            assert_eq!(
                StatusChange::Availability(a, None).resolve(&s, end.unwrap()),
                (a, None, None)
            );
        }
        let (_, status, until) = StatusChange::Availability(Availability::DoNotDisturb, Some(60)).resolve(&s, 0);
        assert_eq!(until, Some(60_000_000));
        assert_eq!(status.unwrap().until, end);
    }

    #[test]
    fn resuming_early_keeps_the_status_deadline_across_pause_echoes() {
        for seconds in [None, Some(4 * 3600), Some(60)] {
            let mut s = mostik_core::mock::demo(0);
            let original = s.user(&s.me).unwrap().status.clone();
            let (_, status, end) = StatusChange::Custom(original, seconds).resolve(&s, 0);
            s.users.iter_mut().find(|u| u.id == s.me).unwrap().status = status;
            let (availability, status, until) =
                StatusChange::Availability(Availability::DoNotDisturb, Some(1800)).resolve(&s, 0);
            assert_eq!(until, Some(1_800_000_000));
            assert_eq!(status.as_ref().unwrap().until, end);
            s.paused = Some(Pause { until });
            let mut echo = PresenceInfo {
                user: s.me.clone(),
                heartbeat_ago_ms: None,
                availability,
                status,
                status_unknown: false,
            };
            update_presence(&mut s, vec![echo.clone()], |_| false);
            echo.status.as_mut().unwrap().until = None;
            update_presence(&mut s, vec![echo.clone()], |_| false);
            let now = 300_000_000;
            for a in [Availability::Default, Availability::Away] {
                let (_, saved, until) = StatusChange::Availability(a, None).resolve(&s, now);
                if seconds == Some(60) {
                    assert_eq!((saved, until), (None, None));
                } else {
                    assert_eq!(saved.unwrap().until, end);
                    assert_eq!(until.map(|t| remaining(t, now)), seconds.map(|d| d - 300));
                }
            }
            // Another device changed the status during the pause. Its own timer is unknown.
            echo.status.as_mut().unwrap().text = "Other".into();
            update_presence(&mut s, vec![echo], |_| false);
            let (_, saved, until) = StatusChange::Availability(Availability::Default, None).resolve(&s, now);
            assert_eq!(saved.unwrap().text, "Other");
            assert_eq!(until, None);
        }
    }

    #[test]
    fn stale_availability_cannot_restart_a_cleared_pause() {
        let mut s = mostik_core::mock::demo(0);
        s.paused = None;
        let me = s.users.iter_mut().find(|u| u.id == s.me).unwrap();
        me.availability = Availability::DoNotDisturb;
        let status = me.status.clone();
        let (availability, _, until) = StatusChange::Custom(status, None).resolve(&s, 100);
        assert_eq!(availability, Availability::Default);
        assert_eq!(until, None);
    }

    #[test]
    fn duplicate_and_unknown_heartbeats_refresh_without_recomputing_snapshot_subscribers() {
        Owner::new().with(|| {
            let snap = RwSignal::new(mostik_core::mock::demo(0));
            let user = UserId("gleb".into());
            let unknown = UserId("unknown".into());
            let reads = std::sync::Arc::new(AtomicUsize::new(0));
            let observed = {
                let reads = reads.clone();
                let user = user.clone();
                Memo::new(move |_| {
                    reads.fetch_add(1, Ordering::Relaxed);
                    snap.with(|s| s.user(&user).unwrap().presence)
                })
            };
            assert_eq!(observed.get(), Presence::Offline);
            heartbeat(snap, user.clone(), 1.0);
            assert_eq!(observed.get(), Presence::Online);
            for now in 2..=1001 {
                heartbeat(snap, user.clone(), f64::from(now));
                assert_eq!(observed.get(), Presence::Online);
            }
            heartbeat(snap, unknown.clone(), 1002.0);
            assert_eq!(observed.get(), Presence::Online);
            assert_eq!(reads.load(Ordering::Relaxed), 2);
            LAST_HEARTBEAT.with_borrow(|m| {
                assert_eq!(m.get(&user), Some(&1001.0));
                assert_eq!(m.get(&unknown), Some(&1002.0));
            });
        });
    }

    /// Someone working in another window sends heartbeats that only a poll finds: they stay online
    /// though the last push (from when their window had the focus) is long past.
    #[test]
    fn a_polled_heartbeat_keeps_a_person_online_as_a_pushed_one_does() {
        let user = UserId("anna".into());
        let poll = |ago| PresenceInfo {
            user: user.clone(),
            heartbeat_ago_ms: ago,
            availability: Availability::Default,
            status: None,
            status_unknown: false,
        };
        let pushed = 1_000.0;
        let mut last = std::collections::HashMap::from([(user.clone(), pushed)]);
        let now = pushed + ONLINE_WINDOW_MS + 60_000.0;
        note_polled(&mut last, &[poll(None)], now);
        assert_eq!(last[&user], pushed);
        note_polled(&mut last, &[poll(Some(20_000))], now);
        assert_eq!(last[&user], now - 20_000.0);
        // A poll answered late does not take a newer heartbeat back.
        note_polled(&mut last, &[poll(Some(90_000))], now);
        assert_eq!(last[&user], now - 20_000.0);
        // The next poll comes before that heartbeat grows old, even if one fails.
        assert!(2.0 * PRESENCE_EVERY.as_millis() as f64 + 90_000.0 < ONLINE_WINDOW_MS);
    }

    /// Every direct chat peer is asked about in each poll, past what one request takes; the rest of
    /// the snapshot fills one request at most. A profile of someone not known is not asked about.
    #[test]
    fn a_poll_covers_every_direct_peer_and_fills_one_request_with_others() {
        let max = mostik_ipc::cmd::PRESENCE_MAX;
        let mut s = mostik_core::mock::demo(0);
        let dm = s
            .chats
            .iter()
            .find(|ch| matches!(ch.kind, ChatKind::Direct { .. }))
            .unwrap()
            .clone();
        let person = s.users[0].clone();
        s.chats.retain(|ch| !matches!(ch.kind, ChatKind::Direct { .. }));
        s.users.retain(|u| u.id == s.me);
        for i in 0..max + 30 {
            let id = UserId(format!("peer{i}"));
            s.users.push(User {
                id: id.clone(),
                ..person.clone()
            });
            s.chats.push(Chat {
                id: ChatId(format!("dm{i}")),
                kind: ChatKind::Direct { peer: id },
                ..dm.clone()
            });
        }
        for i in 0..40 {
            s.users.push(User {
                id: UserId(format!("other{i}")),
                ..person.clone()
            });
        }
        let ids = to_poll(&s, Some(UserId("stranger".into())));
        assert_eq!(ids.len(), max + 31);
        assert_eq!(ids[max + 29], UserId(format!("peer{}", max + 29)));
        assert_eq!(ids[max + 30], s.me);
        // With few peers, others fill the request.
        s.chats.truncate(s.chats.len() - (max + 30) + 10);
        let ids = to_poll(&s, Some(UserId("other39".into())));
        assert_eq!(ids.len(), max);
        assert_eq!(ids[0], UserId("other39".into()));
        assert!(!ids.contains(&UserId("stranger".into())));
    }

    /// A poll that answers after a push, or after a poll asked later, does not bring an older status back.
    #[test]
    fn a_late_poll_does_not_bring_an_older_status_back() {
        let anna = UserId("anna".into());
        let told = |availability| PresenceInfo {
            user: anna.clone(),
            heartbeat_ago_ms: Some(1_000),
            availability,
            status: None,
            status_unknown: false,
        };
        let mut at = std::collections::HashMap::new();
        let mut push = [told(Availability::Busy)];
        drop_stale_statuses(&mut at, &mut push, 100.0);
        assert!(!push[0].status_unknown);
        let mut late = [told(Availability::Default)];
        drop_stale_statuses(&mut at, &mut late, 50.0);
        assert!(late[0].status_unknown);
        let mut next = [told(Availability::Away)];
        drop_stale_statuses(&mut at, &mut next, 150.0);
        assert!(!next[0].status_unknown);
        assert_eq!(at[&anna], 150.0);
        // An unknown status leaves the one shown, but the heartbeat counts.
        let mut s = mostik_core::mock::demo(0);
        let user = s.users.iter().find(|u| u.id != s.me).unwrap().id.clone();
        s.users.iter_mut().find(|u| u.id == user).unwrap().availability = Availability::Busy;
        let status = s.user(&user).unwrap().status.clone();
        let p = PresenceInfo {
            user: user.clone(),
            status_unknown: true,
            ..told(Availability::Default)
        };
        update_presence(&mut s, vec![p], |_| true);
        let u = s.user(&user).unwrap();
        assert_eq!(
            (u.availability, &u.status, u.presence),
            (Availability::Busy, &status, Presence::Online)
        );
    }

    #[test]
    fn presence_updates_compare_status_availability_and_effective_presence() {
        let mut s = mostik_core::mock::demo(0);
        let user = UserId("anna".into());
        let status = s.user(&user).unwrap().status.clone();
        let mut poll = PresenceInfo {
            user: user.clone(),
            heartbeat_ago_ms: Some(3_600_000),
            availability: Availability::Default,
            status,
            status_unknown: false,
        };
        let me = PresenceInfo {
            user: s.me.clone(),
            heartbeat_ago_ms: Some(3_600_000),
            availability: Availability::Default,
            status: s.user(&s.me).unwrap().status.clone(),
            status_unknown: false,
        };
        assert!(!update_presence(&mut s, vec![poll.clone(), me], |_| true));
        assert!(update_presence(&mut s, vec![poll.clone()], |_| false));
        assert_eq!(s.user(&user).unwrap().presence, Presence::Offline);
        poll.heartbeat_ago_ms = None;
        poll.availability = Availability::Away;
        assert!(update_presence(&mut s, vec![poll.clone()], |_| true));
        assert_eq!(s.user(&user).unwrap().presence, Presence::Offline);
        assert!(!update_presence(&mut s, vec![poll.clone()], |_| true));
        poll.status = None;
        assert!(update_presence(&mut s, vec![poll.clone()], |_| true));
        assert!(!update_presence(&mut s, vec![poll], |_| true));
    }
}

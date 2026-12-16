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

/// How long after a pushed `Heartbeat` a person stays online, whatever a poll says
/// (the same window as `ONLINE_WINDOW_MCS` in `mostik-yandex`).
const ONLINE_WINDOW_MS: f64 = 10.0 * 60.0 * 1000.0;

thread_local! {
    /// When the last `Heartbeat` push of each person arrived (local time, ms).
    static LAST_HEARTBEAT: std::cell::RefCell<std::collections::HashMap<UserId, f64>> =
        Default::default();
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

/// Applies presence and statuses to the people of the snapshot. We always count ourselves as online:
/// while Mostik runs, it sends `Heartbeat`. A poll does not turn gray someone whose `Heartbeat`
/// push came within the online window: the poll may lag behind the push.
pub fn apply_presence(c: Ctx, list: Vec<PresenceInfo>) {
    let now = js_sys::Date::now();
    LAST_HEARTBEAT.with_borrow(|m| {
        let fresh = |user: &UserId| m.get(user).is_some_and(|t| now - t < ONLINE_WINDOW_MS);
        c.snap.try_maybe_update(|s| (update_presence(s, list, fresh), ()));
    });
}

fn update_presence(s: &mut Snapshot, list: Vec<PresenceInfo>, fresh: impl Fn(&UserId) -> bool) -> bool {
    let mut changed = set_online(s, &s.me.clone());
    for p in list {
        let Some(u) = s.users.iter_mut().find(|u| u.id == p.user) else {
            continue;
        };
        let presence = match p.online {
            Some(online) if u.id != s.me => {
                if online || fresh(&u.id) {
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

/// Turns gray the people whose last pushed `Heartbeat` is older than the online window: going
/// offline is not pushed. People known online only from a poll wait for the next poll.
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

/// Requests the presence of everyone in the snapshot (direct chat peers first).
pub fn refresh_presence(c: Ctx) {
    if !c.live {
        return;
    }
    let guids: Vec<String> = c.snap.with_untracked(|s| {
        let mut ids: Vec<String> = s
            .chats
            .iter()
            .filter_map(|ch| match &ch.kind {
                ChatKind::Direct { peer } => Some(peer.0.clone()),
                _ => None,
            })
            .collect();
        ids.push(s.me.0.clone());
        for u in &s.users {
            if !ids.contains(&u.id.0) {
                ids.push(u.id.0.clone());
            }
        }
        ids
    });
    spawn_local(async move {
        if let Ok(list) = bridge::presence(guids).await {
            apply_presence(c, list);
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

/// Own availability and status, for `duration` seconds or until changed. "Do not disturb" also
/// pauses notifications on every device, as in Telemost.
pub fn set_status(c: Ctx, availability: Availability, status: Option<CustomStatus>, duration: Option<u64>) {
    let me = c.snap.with_untracked(|s| s.me.clone());
    let (emoji, text) = status
        .clone()
        .map_or((String::new(), String::new()), |s| (s.emoji, s.text));
    let apply = move |c: Ctx| {
        apply_presence(
            c,
            vec![PresenceInfo {
                user: me.clone(),
                online: Some(true),
                availability,
                status: status.clone(),
            }],
        );
        // What Telemost will say in the `status` bucket a moment later.
        let pause = (availability == Availability::DoNotDisturb).then(|| Pause {
            until: duration.map(|d| now_mcs() + d * 1_000_000),
        });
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

    #[test]
    fn presence_updates_compare_status_availability_and_effective_presence() {
        let mut s = mostik_core::mock::demo(0);
        let user = UserId("anna".into());
        let status = s.user(&user).unwrap().status.clone();
        let mut poll = PresenceInfo {
            user: user.clone(),
            online: Some(false),
            availability: Availability::Default,
            status,
        };
        let me = PresenceInfo {
            user: s.me.clone(),
            online: Some(false),
            availability: Availability::Default,
            status: s.user(&s.me).unwrap().status.clone(),
        };
        assert!(!update_presence(&mut s, vec![poll.clone(), me], |_| true));
        assert!(update_presence(&mut s, vec![poll.clone()], |_| false));
        assert_eq!(s.user(&user).unwrap().presence, Presence::Offline);
        poll.online = None;
        poll.availability = Availability::Away;
        assert!(update_presence(&mut s, vec![poll.clone()], |_| true));
        assert_eq!(s.user(&user).unwrap().presence, Presence::Offline);
        assert!(!update_presence(&mut s, vec![poll.clone()], |_| true));
        poll.status = None;
        assert!(update_presence(&mut s, vec![poll.clone()], |_| true));
        assert!(!update_presence(&mut s, vec![poll], |_| true));
    }
}

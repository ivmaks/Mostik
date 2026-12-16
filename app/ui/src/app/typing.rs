//! Typing indicators expire at their deadlines, even if there are no more pushes.

use std::time::Duration;

use leptos::prelude::*;
use mostik_core::{ChatId, Snapshot, UserId};

use crate::i18n::tr;
use crate::ops::document_visible;

type Deadlines = Vec<(ChatId, UserId, f64)>;
type Typers = Memo<Vec<(ChatId, UserId)>>;

#[derive(Clone, Copy)]
pub(super) struct Typing {
    deadlines: RwSignal<Deadlines>,
    pub(super) shown: Typers,
}

impl Typing {
    pub(super) fn new() -> Self {
        let deadlines = RwSignal::new(Deadlines::new());
        let shown = Memo::new(move |_| {
            deadlines.with(|entries| entries.iter().map(|(ch, user, _)| (ch.clone(), user.clone())).collect())
        });
        Self { deadlines, shown }
    }

    fn note(self, chat: ChatId, user: UserId, now: f64) {
        self.deadlines.update(|entries| note(entries, chat, user, now));
    }

    pub(super) fn expire(self, now: f64) -> bool {
        self.deadlines
            .try_maybe_update(|entries| {
                let changed = prune(entries, now);
                (changed, changed)
            })
            .unwrap_or(false)
    }
}

const TYPING_MS: f64 = 5000.0;

pub(crate) fn note_typer(c: super::Ctx, chat: ChatId, user: UserId, now: f64) {
    c.typing.note(chat, user, now);
}

fn note(typers: &mut Deadlines, chat: ChatId, user: UserId, now: f64) {
    prune(typers, now);
    if let Some((_, _, until)) = typers.iter_mut().find(|(ch, u, _)| ch == &chat && u == &user) {
        *until = now + TYPING_MS;
    } else {
        typers.push((chat, user, now + TYPING_MS));
    }
}

fn prune(typers: &mut Deadlines, now: f64) -> bool {
    let before = typers.len();
    typers.retain(|(_, _, until)| *until > now);
    typers.len() != before
}

/// Names shown by both the sidebar and the composer. Deadline extensions keep these in place.
pub(super) fn typers(shown: Typers, snap: RwSignal<Snapshot>, chat: &ChatId) -> Vec<String> {
    shown.with(|entries| {
        let mut users = entries.iter().filter(|(ch, _)| ch == chat).map(|(_, u)| u).peekable();
        if users.peek().is_none() {
            return vec![];
        }
        snap.with(|s| {
            users
                .map(|u| {
                    s.user(u)
                        .map_or_else(|| tr().someone.to_owned(), |u| u.display_name.clone())
                })
                .collect()
        })
    })
}

fn next_expiry(typers: &Deadlines) -> Option<f64> {
    typers.iter().map(|(_, _, until)| *until).reduce(f64::min)
}

pub(super) fn watch(typing: Typing, visible: RwSignal<bool>) {
    let next = Memo::new(move |_| typing.deadlines.with(next_expiry));
    let retry = RwSignal::new(());
    Effect::new(move |_| {
        if !visible.get() {
            return;
        }
        let Some(until) = next.get() else {
            return;
        };
        retry.track();
        let delay = (until - js_sys::Date::now()).ceil().clamp(0.0, f64::from(i32::MAX));
        if let Ok(timer) = set_timeout_with_handle(
            move || {
                if document_visible() && !typing.expire(js_sys::Date::now()) {
                    // The clock may have moved back since this timeout was scheduled.
                    retry.set(());
                }
            },
            Duration::from_millis(delay as u64),
        ) {
            on_cleanup(move || timer.clear());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_expires_at_its_deadline_and_a_fresh_push_extends_it() {
        let first = ChatId("first".into());
        let second = ChatId("second".into());
        let user = UserId("user".into());
        let other = UserId("other".into());
        let mut typers = vec![];
        assert_eq!(next_expiry(&typers), None);
        note(&mut typers, first.clone(), user.clone(), 0.0);
        note(&mut typers, first.clone(), other.clone(), 500.0);
        note(&mut typers, second.clone(), user.clone(), 1000.0);
        note(&mut typers, first.clone(), user.clone(), 2000.0);
        assert_eq!(next_expiry(&typers), Some(5500.0));
        assert!(!prune(&mut typers, 5499.0));
        assert!(prune(&mut typers, 5500.0));
        assert_eq!(typers, [(first.clone(), user.clone(), 7000.0), (second, user, 6000.0)]);
        assert_eq!(next_expiry(&typers), Some(6000.0));
        // A push after time spent hidden discards expired entries too.
        note(&mut typers, first.clone(), other.clone(), 8000.0);
        assert_eq!(typers, [(first, other, 13_000.0)]);
        assert!(prune(&mut typers, 13_000.0));
        assert_eq!(next_expiry(&typers), None);
        assert!(!prune(&mut typers, 14_000.0));
    }

    #[test]
    fn typing_rows_skip_idle_checks_and_deadline_extensions() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        Owner::new().with(|| {
            let typing = Typing::new();
            let snap = RwSignal::new(mostik_core::mock::demo(0));
            let chat = ChatId("dev".into());
            let user = UserId("anna".into());
            let runs = Arc::new(AtomicUsize::new(0));
            let row = {
                let runs = runs.clone();
                let chat = chat.clone();
                Memo::new(move |_| {
                    runs.fetch_add(1, Ordering::Relaxed);
                    typers(typing.shown, snap, &chat)
                })
            };
            assert!(row.get().is_empty());
            for second in 1..=60 {
                assert!(!typing.expire(f64::from(second) * 1000.0));
                assert!(row.get().is_empty());
            }
            assert_eq!(runs.load(Ordering::Relaxed), 1);
            typing.note(chat.clone(), user.clone(), 61_000.0);
            assert_eq!(row.get(), ["Anna Smirnova"]);
            typing.note(chat, user, 62_000.0);
            assert!(!typing.expire(66_000.0));
            assert_eq!(row.get(), ["Anna Smirnova"]);
            assert_eq!(runs.load(Ordering::Relaxed), 2);
            assert!(typing.expire(67_000.0));
            assert!(row.get().is_empty());
            assert_eq!(runs.load(Ordering::Relaxed), 3);
        });
    }
}

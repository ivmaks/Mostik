//! What is common to what an agent's call puts to the user and waits on: its requests for access
//! ([`super::asks`]) and its messages ([`super::sends`]).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mostik_yandex::clock;
use tauri::AppHandle;
use tokio::sync::watch;

use super::{ForAgent, changed, t};

/// How long it waits for the user's word, and the agent's call for what becomes of it.
pub(super) const WAITS: Duration = Duration::from_secs(600);
const CALL_WAITS: Duration = Duration::from_secs(35);

/// Why the user is not asked now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pause {
    Refused,
    Full,
    Often,
}

/// The user refused a plugin's: how many times one after another, and until when, by both clocks, nothing of it
/// is put to them.
#[derive(Debug, Clone, Copy)]
pub(super) struct Refusal {
    pub(super) times: u32,
    pub(super) until: Instant,
    pub(super) until_ms: u64,
}

impl Refusal {
    /// The one after `before`: for `pause` the first time, twice as long each time after, `longest` at most.
    pub(super) fn after(before: Option<&Refusal>, now: Instant, pause: Duration, longest: Duration) -> Self {
        let times = before.map_or(0, |r| r.times);
        let pause = pause.saturating_mul(1 << times.min(8)).min(longest);
        Refusal {
            times: times.saturating_add(1),
            until: now + pause,
            until_ms: clock::now_ms() + pause.as_millis() as u64,
        }
    }
}

pub(super) fn not_answered(app: &AppHandle) -> String {
    t(
        app,
        "пользователь не ответил за 10 минут".into(),
        "the user did not answer within 10 minutes".into(),
    )
}

/// Notes one more of `of` at `now` among `times`: when there were fewer than `of_one` of it and `all` in all in
/// the last `time`.
pub(super) fn admit<K: PartialEq>(
    times: &mut VecDeque<(Instant, K)>,
    of: K,
    now: Instant,
    time: Duration,
    of_one: usize,
    all: usize,
) -> bool {
    while times.front().is_some_and(|(t, _)| now.duration_since(*t) > time) {
        times.pop_front();
    }
    let its = times.iter().filter(|(_, o)| *o == of).count();
    if its >= of_one || times.len() >= all {
        return false;
    }
    times.push_back((now, of));
    true
}

/// One more waits for the user: the page shows it, and again once it waits no more. The window is the app's,
/// which may be hidden: it comes up, but when `quiet`.
pub(super) fn asked(app: &AppHandle, quiet: bool) {
    changed(app);
    if !quiet {
        let shown = app.clone();
        let _ = app.run_on_main_thread(move || crate::show_main(&shown));
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(WAITS + Duration::from_secs(1)).await;
        changed(&app);
    });
}

/// What `became` says once it is `settled`, or as it is when the call is to answer before: by [`CALL_WAITS`],
/// `until`, or `agent` giving up on it, when `gave_up` runs.
pub(super) async fn answer<B: Clone>(
    became: &mut watch::Receiver<B>,
    agent: &ForAgent,
    until: Instant,
    settled: impl Fn(&B) -> bool,
    gave_up: impl FnOnce(),
) -> B {
    let wait = CALL_WAITS.min(until.saturating_duration_since(Instant::now()));
    tokio::select! {
        _ = tokio::time::timeout(wait, became.wait_for(settled)) => {}
        () = gives_up(&agent.cancelled) => gave_up(),
    }
    became.borrow().clone()
}

/// Once `cancelled` is: the agent gave up on its call.
pub(super) async fn gives_up(cancelled: &AtomicBool) {
    while !cancelled.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

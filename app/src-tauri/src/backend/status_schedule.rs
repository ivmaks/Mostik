//! The status that turns on by itself on selected weekdays and clears at the end time.
//!
//! The schedule is kept with the UI preferences and sent to the backend with them. A single
//! background task waits for the next start in local wall-clock time, sends the same `UserStatus`
//! push as the status dialog with a duration up to the end, and lets Telemost clear the status
//! itself. A start missed while Mostik was closed is applied on launch if its end is still ahead.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::{
    DateTime, Datelike, Duration as ChronoDuration, Local, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone,
};
use mostik_core::Availability;
use mostik_ipc::cmd::StatusSchedule;
use tauri::{AppHandle, Manager};

use super::{AppState, live};

/// How often the scheduler looks at the wall clock again, so a clock change or a slept computer
/// does not leave it waiting for a stale deadline.
const CHECK_EVERY: Duration = Duration::from_secs(60);
/// How soon a status that could not be sent is tried again.
const RETRY: Duration = Duration::from_secs(60);

/// The scheduler's own state: whether its task is running, the slot and schedule last applied,
/// and a wake-up signal for changed preferences or a new connection.
#[derive(Default)]
pub struct ScheduleState {
    running: AtomicBool,
    applied: std::sync::Mutex<Option<Applied>>,
    wake: tokio::sync::Notify,
}

impl ScheduleState {
    fn applied(&self) -> Option<Applied> {
        self.applied.lock().ok().and_then(|a| a.clone())
    }

    fn set_applied(&self, applied: Option<Applied>) {
        if let Ok(mut a) = self.applied.lock() {
            *a = applied;
        }
    }
}

#[derive(Clone)]
struct Applied {
    slot: i64,
    schedule: StatusSchedule,
}

/// Starts the one scheduler of the app.
pub fn start(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.schedule.running.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move { run(app).await });
}

/// The preferences or the connection changed: look at the schedule again now.
pub(super) fn wake(app: &AppHandle) {
    app.state::<AppState>().schedule.wake.notify_one();
}

async fn run(app: AppHandle) {
    loop {
        let state = app.state::<AppState>();
        let schedule = state.prefs.lock().ok().map(|p| p.status_schedule.clone());
        let now = Local::now();
        let mut pause = CHECK_EVERY;
        if let Some(schedule) = schedule.filter(usable) {
            match plan(&schedule, now, &Local) {
                Plan::Active { slot, end, remaining } => {
                    let done = state
                        .schedule
                        .applied()
                        .is_some_and(|a| a.slot == slot && a.schedule == schedule);
                    if done {
                        pause = wait_for(end);
                    } else if crate::call::info(&app).is_some() {
                        // Telemost shows "In meeting" while a call is on; leave it until the call ends.
                        pause = RETRY;
                    } else {
                        match apply(&app, &schedule, remaining).await {
                            Ok(()) => {
                                state.schedule.set_applied(Some(Applied {
                                    slot,
                                    schedule: schedule.clone(),
                                }));
                                pause = wait_for(end);
                            }
                            Err(e) => {
                                if e != mostik_ipc::cmd::RECONNECTING {
                                    eprintln!("status schedule: {e}");
                                }
                                pause = RETRY;
                            }
                        }
                    }
                }
                Plan::Waiting { start } => {
                    pause = wait_for(start);
                }
            }
        } else {
            // Enabling the schedule again in the same active window applies it afresh.
            state.schedule.set_applied(None);
        }
        let pause = pause.max(Duration::from_millis(50));
        tokio::select! {
            _ = tokio::time::sleep(pause) => {}
            _ = state.schedule.wake.notified() => {}
        }
    }
}

/// Whether the schedule can do anything at all.
fn usable(schedule: &StatusSchedule) -> bool {
    schedule.enabled && schedule.days & 0x7f != 0
}

/// How long to sleep before `until`, checked at least every [`CHECK_EVERY`].
fn wait_for(until: DateTime<Local>) -> Duration {
    (until - Local::now())
        .to_std()
        .unwrap_or(Duration::ZERO)
        .min(CHECK_EVERY)
}

async fn apply(app: &AppHandle, schedule: &StatusSchedule, remaining: ChronoDuration) -> Result<(), String> {
    let state = app.state::<AppState>();
    let live = live(&state).await?;
    let availability = if schedule.dnd {
        Availability::DoNotDisturb.code()
    } else {
        Availability::Default.code()
    };
    let duration = seconds(remaining);
    super::presence::send_status(&live, availability, &schedule.emoji, &schedule.text, Some(duration)).await
}

/// Whole seconds left, a fraction counted as one.
fn seconds(left: ChronoDuration) -> u64 {
    let ms = left.num_milliseconds();
    if ms <= 0 { 1 } else { ((ms + 999) / 1000) as u64 }
}

enum Plan<Tz: TimeZone> {
    Active {
        /// Start of the scheduled period, in milliseconds since the Unix epoch.
        slot: i64,
        end: DateTime<Tz>,
        remaining: ChronoDuration,
    },
    Waiting {
        start: DateTime<Tz>,
    },
}

/// When the schedule is active now (with the end of that period), or when its next period starts.
/// Only [`DateTime`]s of `tz` are made from the local dates; `now` is in the same zone.
fn plan<Tz: TimeZone>(schedule: &StatusSchedule, now: DateTime<Tz>, tz: &Tz) -> Plan<Tz> {
    let days = schedule.days & 0x7f;
    let start_minute = schedule.start_minute % 1440;
    let end_minute = schedule.end_minute % 1440;
    let today = now.date_naive();
    let mut active: Option<(DateTime<Tz>, DateTime<Tz>)> = None;
    let mut next: Option<DateTime<Tz>> = None;
    for offset in -8..=8 {
        let Some(date) = today.checked_add_signed(ChronoDuration::days(offset)) else {
            continue;
        };
        if !day_selected(days, date) {
            continue;
        }
        let Some(start) = local_at(tz, date, start_minute) else {
            continue;
        };
        let Some(end_date) = slot_end(days, date, start_minute, end_minute) else {
            continue;
        };
        let Some(end) = local_at(tz, end_date, end_minute) else {
            continue;
        };
        if end <= start {
            continue;
        }
        if start <= now && now < end {
            if active.as_ref().is_none_or(|(old, _)| start > *old) {
                active = Some((start, end));
            }
        } else if start > now && next.as_ref().is_none_or(|old| start < *old) {
            next = Some(start);
        }
    }
    if let Some((start, end)) = active {
        let remaining = end.clone() - now;
        return Plan::Active {
            slot: start.timestamp_millis(),
            end,
            remaining,
        };
    }
    // With days selected there is always a next start in the range searched; the fallback only
    // keeps the loop alive if a time zone refuses every date.
    let start = next.unwrap_or_else(|| now + ChronoDuration::minutes(1));
    Plan::Waiting { start }
}

/// Whether weekday `date` is selected by `days` (bit 0 is Monday).
fn day_selected(days: u8, date: NaiveDate) -> bool {
    let bit = 1u8 << date.weekday().num_days_from_monday();
    days & bit != 0
}

/// The local date the period beginning on `date` ends on: the same day when the end time is after
/// the start time, otherwise the next selected weekday.
fn slot_end(days: u8, date: NaiveDate, start_minute: u16, end_minute: u16) -> Option<NaiveDate> {
    if end_minute > start_minute {
        Some(date)
    } else {
        next_selected(days, date)
    }
}

/// The next selected date strictly after `date`.
fn next_selected(days: u8, date: NaiveDate) -> Option<NaiveDate> {
    (1..=7).find_map(|offset| {
        let day = date.checked_add_signed(ChronoDuration::days(offset))?;
        day_selected(days, day).then_some(day)
    })
}

/// A local date and minute as an instant in `tz`. An ambiguous time (the clock moved back) is read
/// at its first occurrence; a time skipped by the clock moving forward is read at the first minute
/// after the gap.
fn local_at<Tz: TimeZone>(tz: &Tz, date: NaiveDate, minute: u16) -> Option<DateTime<Tz>> {
    let minute = u32::from(minute % 1440);
    let naive = NaiveDateTime::new(date, NaiveTime::from_hms_opt(minute / 60, minute % 60, 0)?);
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(time) => Some(time),
        LocalResult::Ambiguous(earlier, _) => Some(earlier),
        LocalResult::None => (1..=180).find_map(|add| {
            let later = naive + ChronoDuration::minutes(add);
            match tz.from_local_datetime(&later) {
                LocalResult::Single(time) => Some(time),
                LocalResult::Ambiguous(earlier, _) => Some(earlier),
                LocalResult::None => None,
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    fn schedule(start: u16, end: u16, days: u8) -> StatusSchedule {
        StatusSchedule {
            enabled: true,
            start_minute: start,
            end_minute: end,
            days,
            emoji: "🌙".into(),
            text: "Сплю".into(),
            dnd: true,
        }
    }

    fn at(tz: &FixedOffset, y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<FixedOffset> {
        tz.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
    }

    fn active<Tz: TimeZone>(plan: Plan<Tz>) -> (i64, DateTime<Tz>, ChronoDuration) {
        match plan {
            Plan::Active { slot, end, remaining } => (slot, end, remaining),
            Plan::Waiting { .. } => panic!("expected an active schedule"),
        }
    }

    fn waiting<Tz: TimeZone>(plan: Plan<Tz>) -> DateTime<Tz> {
        match plan {
            Plan::Waiting { start } => start,
            Plan::Active { .. } => panic!("expected a waiting schedule"),
        }
    }

    #[test]
    fn friday_evening_lasts_until_monday_morning() {
        let tz = FixedOffset::east_opt(3 * 3600).unwrap();
        let s = schedule(19 * 60, 10 * 60, 0b0001_1111);
        let friday = at(&tz, 2027, 1, 1, 20, 0);
        let (slot, end, remaining) = active(plan(&s, friday, &tz));
        assert_eq!(slot, at(&tz, 2027, 1, 1, 19, 0).timestamp_millis());
        assert_eq!(end, at(&tz, 2027, 1, 4, 10, 0));
        assert_eq!(remaining.num_minutes(), 62 * 60);
        // Saturday is still the Friday period.
        let (_, end, _) = active(plan(&s, at(&tz, 2027, 1, 2, 9, 0), &tz));
        assert_eq!(end, at(&tz, 2027, 1, 4, 10, 0));
        // Monday morning before 10:00 is too.
        let (_, end, remaining) = active(plan(&s, at(&tz, 2027, 1, 4, 9, 0), &tz));
        assert_eq!(end, at(&tz, 2027, 1, 4, 10, 0));
        assert_eq!(remaining.num_minutes(), 60);
        // At 10:00 the period is over; the next one starts in the evening.
        assert_eq!(
            waiting(plan(&s, at(&tz, 2027, 1, 4, 10, 0), &tz)),
            at(&tz, 2027, 1, 4, 19, 0)
        );
    }

    #[test]
    fn before_the_start_waits_for_the_evening() {
        let tz = FixedOffset::east_opt(3 * 3600).unwrap();
        let s = schedule(19 * 60, 10 * 60, 0b0001_1111);
        let now = at(&tz, 2027, 1, 1, 18, 59);
        assert_eq!(waiting(plan(&s, now, &tz)), at(&tz, 2027, 1, 1, 19, 0));
    }

    #[test]
    fn a_same_day_schedule_ends_the_same_day() {
        let tz = FixedOffset::east_opt(3 * 3600).unwrap();
        let s = schedule(9 * 60, 18 * 60, 0b0001_1111);
        let monday = at(&tz, 2027, 1, 4, 10, 0);
        let (_, end, remaining) = active(plan(&s, monday, &tz));
        assert_eq!(end, at(&tz, 2027, 1, 4, 18, 0));
        assert_eq!(remaining.num_hours(), 8);
        assert_eq!(
            waiting(plan(&s, at(&tz, 2027, 1, 4, 18, 0), &tz)),
            at(&tz, 2027, 1, 5, 9, 0)
        );
    }

    #[test]
    fn selected_days_decide_when_the_next_period_starts() {
        let tz = FixedOffset::east_opt(3 * 3600).unwrap();
        let s = schedule(19 * 60, 10 * 60, 0b0010_0101); // Monday, Wednesday, Saturday
        // Monday evening lasts until the next selected day, Wednesday morning.
        let (_, end, _) = active(plan(&s, at(&tz, 2027, 1, 5, 12, 0), &tz));
        assert_eq!(end, at(&tz, 2027, 1, 6, 10, 0));
        assert_eq!(
            waiting(plan(&s, at(&tz, 2027, 1, 6, 10, 0), &tz)),
            at(&tz, 2027, 1, 6, 19, 0)
        );
        // Wednesday evening lasts until Saturday morning.
        let (_, end, _) = active(plan(&s, at(&tz, 2027, 1, 9, 1, 0), &tz));
        assert_eq!(end, at(&tz, 2027, 1, 9, 10, 0));
        // Saturday's own period starts in the evening and lasts until Monday morning.
        assert_eq!(
            waiting(plan(&s, at(&tz, 2027, 1, 9, 10, 0), &tz)),
            at(&tz, 2027, 1, 9, 19, 0)
        );
        let (_, end, _) = active(plan(&s, at(&tz, 2027, 1, 10, 12, 0), &tz));
        assert_eq!(end, at(&tz, 2027, 1, 11, 10, 0));
    }

    #[test]
    fn the_slot_end_skips_unselected_days() {
        let monday = NaiveDate::from_ymd_opt(2027, 1, 4).unwrap();
        let friday = NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
        let workdays = 0b0001_1111;
        assert_eq!(
            slot_end(workdays, friday, 19 * 60, 10 * 60),
            Some(NaiveDate::from_ymd_opt(2027, 1, 4).unwrap())
        );
        assert_eq!(
            slot_end(workdays, monday, 19 * 60, 10 * 60),
            Some(NaiveDate::from_ymd_opt(2027, 1, 5).unwrap())
        );
        assert_eq!(slot_end(workdays, monday, 9 * 60, 18 * 60), Some(monday));
        assert_eq!(slot_end(0, monday, 19 * 60, 10 * 60), None);
    }

    #[test]
    fn duration_counts_a_fraction_as_a_second() {
        assert_eq!(seconds(ChronoDuration::milliseconds(1)), 1);
        assert_eq!(seconds(ChronoDuration::milliseconds(1000)), 1);
        assert_eq!(seconds(ChronoDuration::milliseconds(1001)), 2);
        assert_eq!(seconds(ChronoDuration::milliseconds(-5)), 1);
    }
}

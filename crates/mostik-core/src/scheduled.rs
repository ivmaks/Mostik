//! Scheduled messages ("Send later", as in Slack): Telemost keeps them and sends each at its time,
//! with Mostik closed too. Here are what the UI shows of them and the days the user picks from;
//! the wire format is `mostik_yandex::scheduled`.

use serde::{Deserialize, Serialize};

use crate::{ChatId, Timestamp};

/// The id Telemost gives a scheduled message: the JSON of it as it came (`"a1"` or `42`). The
/// web client passes it back untouched, so the backend sends back that very value, and the UI,
/// which reads numbers as JavaScript does, never holds it as a number.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ScheduledId(pub String);

/// A message Telemost is to send later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledMessage {
    pub id: ScheduledId,
    pub chat_id: ChatId,
    /// When Telemost sends it, in microseconds like a message time.
    pub send_at: Timestamp,
    /// As it goes, with mentions as `@<guid>`; a caption for images.
    pub text: String,
    pub important: bool,
    /// Goes without a sound (`NotificationBehaviour` MUTED).
    pub silent: bool,
    /// Telemost could not send it at its time (`FAILED`): it waits to be sent, moved or deleted.
    pub failed: bool,
    /// It replies to a message or forwards one.
    pub reply: bool,
    /// It carries more than a text and a reply (images, a file, a poll…, scheduled in the web
    /// client), or what Mostik does not know: shown as it is, its text is not changed here.
    pub attachments: bool,
    /// The payload id it was scheduled with: a field's attempt not answered is known by it.
    #[serde(default)]
    pub payload_id: Option<String>,
}

/// What a chat's field needs of its scheduled messages, without the list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledHint {
    /// Telemost schedules messages here: the organization has the feature on. `false` asks
    /// for nothing more and hides "Send later".
    pub enabled: bool,
    /// How many messages are scheduled in the chat.
    pub count: u32,
    /// Some of them could not be sent at their time.
    pub failed: bool,
    /// The most that may be scheduled in one chat, when Telemost said.
    pub limit: Option<u32>,
    /// How many the user has scheduled in all chats, when Telemost said: "Scheduled" looks for
    /// the chats it does not know of while it has found fewer.
    #[serde(default)]
    pub total: Option<u32>,
}

/// How far ahead a message may be scheduled, in days of the calendar, as the web client allows.
pub const MAX_DAYS_AHEAD: i64 = 365;

/// The hour of the preset times, "Tomorrow at 9:00" and "Monday at 9:00", as in Slack.
pub const PRESET_HOUR: u32 = 9;

/// A day of the local calendar; the month counts from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl Day {
    pub fn new(year: i32, month: u32, day: u32) -> Self {
        Self { year, month, day }
    }

    /// Days since 1970-01-01 (proleptic Gregorian calendar).
    fn number(self) -> i64 {
        let (m, d) = (i64::from(self.month), i64::from(self.day));
        let y = i64::from(self.year) - i64::from(m <= 2);
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    fn from_number(n: i64) -> Self {
        let z = n + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = (yoe + era * 400 + i64::from(month <= 2)) as i32;
        Self { year, month, day }
    }

    /// The day `days` days later (earlier for a negative number).
    pub fn plus(self, days: i64) -> Self {
        Self::from_number(self.number() + days)
    }

    /// Days from `self` to `later`.
    pub fn days_to(self, later: Day) -> i64 {
        later.number() - self.number()
    }

    /// The day of the week: 0 for Sunday, as in JavaScript's `Date`.
    pub fn weekday(self) -> u32 {
        // 1970-01-01 was a Thursday.
        (self.number() + 4).rem_euclid(7) as u32
    }
}

/// "Tomorrow at 9:00": the day after `today`.
pub fn tomorrow(today: Day) -> Day {
    today.plus(1)
}

/// "Monday at 9:00": the next Monday, a week on when today is one, as in Slack.
pub fn next_monday(today: Day) -> Day {
    let ahead = match (8 - today.weekday()) % 7 {
        0 => 7,
        n => n,
    };
    today.plus(i64::from(ahead))
}

/// The last day a message may be scheduled for.
pub fn last_day(today: Day) -> Day {
    today.plus(MAX_DAYS_AHEAD)
}

/// Why a time cannot be picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadTime {
    /// It has passed: a day before today, or a minute of today up to the current one.
    Past,
    /// More than [`MAX_DAYS_AHEAD`] days ahead.
    TooFar,
    /// The local clock skips it that day: the clocks go forward.
    Skipped,
}

/// Whether a message may be scheduled for `day` at `hour:minute`, `today` at `now` (hours and
/// minutes): as in the web client, a time of today must be after the current minute, and the
/// day no later than [`last_day`].
pub fn check(today: Day, now: (u32, u32), day: Day, at: (u32, u32)) -> Result<(), BadTime> {
    if day > last_day(today) {
        return Err(BadTime::TooFar);
    }
    if day < today || (day == today && at <= now) {
        return Err(BadTime::Past);
    }
    Ok(())
}

/// `HH:MM` typed or picked, as the time field gives it; `None` for anything else.
pub fn parse_hm(text: &str) -> Option<(u32, u32)> {
    let (h, m) = text.trim().split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 {
        return None;
    }
    let (h, m) = (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?);
    (h < 24 && m < 60).then_some((h, m))
}

/// The local clock: what moment a day and time are, and the day and time of a moment.
pub trait LocalClock {
    /// The moment, in milliseconds, of `day` at `at`, as JavaScript's `Date` makes it: a time the
    /// clocks skip gives a moment that reads otherwise, a time they repeat the first of the two.
    fn moment(&self, day: Day, at: (u32, u32)) -> i64;
    /// The day and the hour and minute of a moment.
    fn read(&self, ms: i64) -> (Day, (u32, u32));
}

/// The moment to send at for `day` at `at` on the local clock, `now_ms` being now: the day within
/// [`last_day`] and the moment ahead. A time the clocks skip that day cannot be picked. Of a time
/// they repeat (the clocks go back) the first still ahead is taken: once the first has passed,
/// the second.
pub fn moment(clock: &impl LocalClock, now_ms: i64, day: Day, at: (u32, u32)) -> Result<i64, BadTime> {
    let (today, now) = clock.read(now_ms);
    check(today, now, day, at)?;
    let first = clock.moment(day, at);
    if clock.read(first) != (day, at) {
        return Err(BadTime::Skipped);
    }
    if first > now_ms {
        return Ok(first);
    }
    // The clocks go back by half an hour in a few places, by an hour elsewhere.
    [30, 60]
        .into_iter()
        .map(|minutes| first + minutes * 60_000)
        .find(|&later| later > now_ms && clock.read(later) == (day, at))
        .ok_or(BadTime::Past)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> Day {
        Day::new(y, m, day)
    }

    #[test]
    fn days_count_across_months_years_and_leap_days() {
        assert_eq!(d(1970, 1, 1).number(), 0);
        assert_eq!(d(2026, 12, 31).plus(1), d(2027, 1, 1));
        assert_eq!(d(2028, 2, 28).plus(1), d(2028, 2, 29));
        assert_eq!(d(2027, 2, 28).plus(1), d(2027, 3, 1));
        assert_eq!(d(2027, 3, 1).plus(-1), d(2027, 2, 28));
        assert_eq!(d(2026, 12, 19).days_to(d(2027, 12, 19)), 365);
        // 2026-12-19 is a Saturday, 2026-12-21 a Monday.
        assert_eq!(d(2026, 12, 19).weekday(), 6);
        assert_eq!(d(2026, 12, 21).weekday(), 1);
        assert_eq!(d(2026, 12, 20).weekday(), 0);
    }

    #[test]
    fn tomorrow_is_the_next_day_of_the_calendar() {
        assert_eq!(tomorrow(d(2026, 12, 19)), d(2026, 12, 20));
        assert_eq!(tomorrow(d(2026, 12, 31)), d(2027, 1, 1));
    }

    /// The next Monday; on a Monday, the one a week on, as in Slack.
    #[test]
    fn monday_is_the_next_one_never_today() {
        let monday = d(2026, 12, 21);
        for (today, expected) in [
            (d(2026, 12, 19), monday),          // Saturday
            (d(2026, 12, 20), monday),          // Sunday
            (monday, d(2026, 12, 28)),          // Monday: next week's
            (d(2026, 12, 22), d(2026, 12, 28)), // Tuesday
            (d(2026, 12, 27), d(2026, 12, 28)), // Sunday before New Year
            (d(2026, 12, 29), d(2027, 1, 4)),   // across the year
        ] {
            assert_eq!(next_monday(today), expected, "{today:?}");
            assert_eq!(next_monday(today).weekday(), 1);
        }
    }

    /// Up to 365 days ahead, counted in days of the calendar; a time of today must be later than
    /// the current minute.
    #[test]
    fn a_time_must_be_ahead_and_within_a_year() {
        let today = d(2026, 12, 19);
        let now = (10, 5);
        assert_eq!(check(today, now, today, (10, 6)), Ok(()));
        assert_eq!(check(today, now, today, (10, 5)), Err(BadTime::Past));
        assert_eq!(check(today, now, today, (9, 0)), Err(BadTime::Past));
        assert_eq!(check(today, now, d(2026, 12, 18), (23, 59)), Err(BadTime::Past));
        assert_eq!(check(today, now, tomorrow(today), (0, 0)), Ok(()));
        assert_eq!(last_day(today), d(2027, 12, 19));
        assert_eq!(check(today, now, d(2027, 12, 19), (23, 59)), Ok(()));
        assert_eq!(check(today, now, d(2027, 12, 20), (0, 0)), Err(BadTime::TooFar));
        // From a day before a leap day, the year ahead has 366 days, but only 365 may be taken.
        let leap = d(2027, 3, 1);
        assert_eq!(last_day(leap), d(2028, 2, 29));
        assert_eq!(check(leap, now, d(2028, 3, 1), (9, 0)), Err(BadTime::TooFar));
        // The presets are always allowed.
        assert_eq!(check(today, (23, 59), tomorrow(today), (PRESET_HOUR, 0)), Ok(()));
        assert_eq!(check(today, (23, 59), next_monday(today), (PRESET_HOUR, 0)), Ok(()));
    }

    #[test]
    fn the_time_field_reads_hours_and_minutes() {
        assert_eq!(parse_hm("09:00"), Some((9, 0)));
        assert_eq!(parse_hm(" 9:30 "), Some((9, 30)));
        assert_eq!(parse_hm("23:59"), Some((23, 59)));
        for bad in ["24:00", "12:60", "12:5", "1200", "", "ab:cd", "123:00"] {
            assert_eq!(parse_hm(bad), None, "{bad}");
        }
    }

    /// A zone like Berlin's in 2027: UTC+1, UTC+2 from 28 March 01:00 UTC to 31 October 01:00 UTC.
    struct Berlin;

    const HOUR: i64 = 3_600_000;

    fn utc(day: Day, (h, m): (u32, u32)) -> i64 {
        day.number() * 24 * HOUR + i64::from(h) * HOUR + i64::from(m) * 60_000
    }

    impl Berlin {
        fn offset(ms: i64) -> i64 {
            let summer = utc(d(2027, 3, 28), (1, 0))..utc(d(2027, 10, 31), (1, 0));
            if summer.contains(&ms) { 2 * HOUR } else { HOUR }
        }
    }

    impl LocalClock for Berlin {
        fn moment(&self, day: Day, at: (u32, u32)) -> i64 {
            let local = utc(day, at);
            // The first reading of a repeated time; a skipped one with the winter offset, as `Date`.
            [2 * HOUR, HOUR]
                .into_iter()
                .map(|offset| local - offset)
                .find(|&ms| Self::offset(ms) == local - ms)
                .unwrap_or(local - HOUR)
        }

        fn read(&self, ms: i64) -> (Day, (u32, u32)) {
            let local = ms + Self::offset(ms);
            let minutes = local.rem_euclid(24 * HOUR) / 60_000;
            (
                Day::from_number(local.div_euclid(24 * HOUR)),
                ((minutes / 60) as u32, (minutes % 60) as u32),
            )
        }
    }

    /// The clocks go forward: 02:30 is not there that day. They go back: 02:45 comes twice, and
    /// after the first has passed the second is taken; once both have, it is past.
    #[test]
    fn a_time_the_clocks_skip_is_refused_and_a_repeated_one_is_the_next_ahead() {
        let spring = d(2027, 3, 28);
        let now = Berlin.moment(d(2027, 3, 27), (12, 0));
        assert_eq!(moment(&Berlin, now, spring, (2, 30)), Err(BadTime::Skipped));
        assert_eq!(moment(&Berlin, now, spring, (3, 30)), Ok(utc(spring, (1, 30))));
        assert_eq!(moment(&Berlin, now, spring, (1, 30)), Ok(utc(spring, (0, 30))));

        let autumn = d(2027, 10, 31);
        let first = utc(autumn, (0, 45));
        let second = utc(autumn, (1, 45));
        let before = Berlin.moment(d(2027, 10, 30), (22, 0));
        assert_eq!(moment(&Berlin, before, autumn, (2, 45)), Ok(first));
        // In the second 02:30: the first 02:45 has passed, the second has not.
        let between = utc(autumn, (1, 30));
        assert_eq!(Berlin.read(between), (autumn, (2, 30)));
        assert_eq!(moment(&Berlin, between, autumn, (2, 45)), Ok(second));
        assert_eq!(moment(&Berlin, between, autumn, (2, 15)), Err(BadTime::Past));
        // A plain day: the moment of the clock, and the checks of the calendar.
        let plain = d(2027, 6, 1);
        let noon = Berlin.moment(plain, (12, 0));
        assert_eq!(moment(&Berlin, noon, plain, (12, 1)), Ok(utc(plain, (10, 1))));
        assert_eq!(moment(&Berlin, noon, plain, (12, 0)), Err(BadTime::Past));
        assert_eq!(moment(&Berlin, noon, plain.plus(366), (9, 0)), Err(BadTime::TooFar));
    }
}

//! Phase 7 daily level quota planner (`docs/manager-plan.md` §7).
//!
//! Pure planning over an injected clock (`now` in ms since the Unix epoch), an injected time
//! zone (`Zone`) and a seeded PRNG (`Rng`), so DST days and any local date are testable. The
//! plan lives in `<data_dir>/daily_plan.json` (written atomically) so a restart never re-rolls
//! a day's targets, session times or the week's rest days.
//!
//! - A plan day is one local calendar date per phone. A window that crosses midnight is cut at
//!   midnight: its tail belongs to the next date (progress is counted per calendar date too).
//! - Every placement works on UTC instants, so gaps are real elapsed time on DST days. A local
//!   time inside a spring-forward gap moves to the end of the gap; an ambiguous fall-back time
//!   takes its earlier instant.
//! - Session lengths are unknown in advance: `min_gap_minutes` spaces session *starts* on a
//!   phone (the larger gap of the two bots between neighbours). The daemon still runs one bot
//!   per phone at a time; a long session delays the next due one.

use crate::collect::RunRecord;
use crate::config::{BotConfig, DailySchedule, RangeSpec, Weekday, Window};
use crate::util::write_atomic;
use chrono::{Datelike, MappedLocalTime, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

pub const PLAN_FILE: &str = "daily_plan.json";
const PLAN_VERSION: u32 = 1;
const MINUTE_MS: i64 = 60_000;
const DATE_FMT: &str = "%Y-%m-%d";

// ---------------------------------------------------------------------------------------------
// Clock, time zone and random numbers.

/// Local time rules, injected so tests can use a zone with DST on fixed dates.
pub trait Zone {
    /// Wall-clock time of an instant (ms since the Unix epoch).
    fn local(&self, utc_ms: i64) -> Option<NaiveDateTime>;
    /// Instants showing `local` on the wall clock: none in a spring-forward gap, two in a
    /// fall-back overlap.
    fn instants(&self, local: NaiveDateTime) -> MappedLocalTime<i64>;
}

/// The PC's own time zone.
pub struct LocalZone;

impl Zone for LocalZone {
    fn local(&self, utc_ms: i64) -> Option<NaiveDateTime> {
        chrono::DateTime::from_timestamp_millis(utc_ms)
            .map(|d| d.with_timezone(&chrono::Local).naive_local())
    }

    fn instants(&self, local: NaiveDateTime) -> MappedLocalTime<i64> {
        chrono::Local
            .from_local_datetime(&local)
            .map(|d| d.timestamp_millis())
    }
}

/// The PC clock in ms since the Unix epoch.
pub fn now() -> i64 {
    i64::try_from(crate::util::now_ms()).unwrap_or(i64::MAX)
}

/// The instant a wall-clock time means: the earlier one when ambiguous, the end of the gap
/// when it does not exist (spring forward). `None` only for times out of range.
pub fn resolve(zone: &dyn Zone, local: NaiveDateTime) -> Option<i64> {
    let mut t = local;
    // DST gaps are at most a few hours; step to the next whole minute until the clock exists.
    for _ in 0..=24 * 60 {
        match zone.instants(t) {
            MappedLocalTime::Single(x) => return Some(x),
            MappedLocalTime::Ambiguous(a, b) => return Some(a.min(b)),
            MappedLocalTime::None => {}
        }
        t = t.with_second(0)?.with_nanosecond(0)? + chrono::Duration::minutes(1);
    }
    None
}

/// SplitMix64: small, fast, deterministic for a seed (no extra crates).
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    /// Seed from the clock and process id (production; tests use `new`).
    pub fn from_clock() -> Self {
        Rng::new(crate::util::now_ms() ^ (u64::from(std::process::id()) << 40))
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` without modulo bias (`0` when `n <= 1`).
    pub fn below(&mut self, n: u64) -> u64 {
        if n <= 1 {
            return 0;
        }
        let threshold = n.wrapping_neg() % n;
        loop {
            let x = self.next_u64();
            if x >= threshold {
                return x % n;
            }
        }
    }

    /// Uniform in the inclusive range.
    pub fn roll(&mut self, r: RangeSpec) -> u32 {
        let (lo, hi) = (r.min.min(r.max), r.max.max(r.min));
        let pick = self.below(u64::from(hi - lo) + 1);
        lo + u32::try_from(pick).unwrap_or(0)
    }

    /// Uniform in `[0, 1)`.
    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = self.below(i as u64 + 1) as usize;
            v.swap(i, j);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Plan file.

/// Why a bot has no sessions today, or why a session was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// `daily.enabled` is off.
    Disabled,
    /// Today is not one of `daily.days`.
    NotScheduled,
    /// One of this ISO week's random rest days.
    RestDay,
    /// Today is in `daily.skip_dates`.
    SkippedDate,
    /// Not enough window left today (a bot switched on late starts tomorrow).
    NoTimeLeft,
    /// Today's level target is reached (manual runs count).
    QuotaMet,
    /// The session's window closed before it started.
    Missed,
    /// The bot no longer has `daily` on this phone.
    Removed,
    /// Phase 7c pre-check: battery below `min_battery` and not charging (retried later).
    LowBattery,
    /// Phase 7c pre-check: someone was using the phone (deferred; dropped when no time is left).
    InUse,
    /// Phase 7c: a secure lock screen stayed up after waking the phone.
    DeviceLocked,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Disabled => "disabled",
            Reason::NotScheduled => "not_scheduled",
            Reason::RestDay => "rest_day",
            Reason::SkippedDate => "skipped_date",
            Reason::NoTimeLeft => "no_time_left",
            Reason::QuotaMet => "quota_met",
            Reason::Missed => "missed",
            Reason::Removed => "removed",
            Reason::LowBattery => "low_battery",
            Reason::InUse => "in_use",
            Reason::DeviceLocked => "device_locked",
        }
    }

    /// A bot skipped for this reason is planned again once it becomes eligible the same day.
    fn replannable(self) -> bool {
        matches!(
            self,
            Reason::Disabled
                | Reason::NotScheduled
                | Reason::RestDay
                | Reason::SkippedDate
                | Reason::Removed
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    /// Unique within its day plan.
    pub id: u32,
    pub bot: String,
    pub start_ms: i64,
    /// Local wall time of `start_ms`, for people reading the file.
    pub start_local: String,
    /// End of the window segment the session starts in; not started by then means `missed`.
    pub window_end_ms: i64,
    /// Planned levels; unplayed levels of earlier sessions are added when it runs.
    pub share: u64,
    /// Set by the daemon when the session's run starts (Phase 7b).
    #[serde(default)]
    pub started_ms: Option<i64>,
    #[serde(default)]
    pub dropped: Option<Reason>,
    /// The newest pre-check skip, deferral or lock-screen result (Phase 7c), for the log and
    /// the dashboard timeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<SessionNote>,
}

/// Why a session did not run when planned (`low_battery`, `in_use`, `device_locked`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionNote {
    pub reason: Reason,
    /// When it happened (ms since the Unix epoch).
    pub at_ms: i64,
    pub detail: String,
    /// How many times this session hit a skip or deferral.
    #[serde(default)]
    pub count: u32,
}

impl Session {
    /// Planned and not yet started or dropped.
    pub fn pending(&self) -> bool {
        self.started_ms.is_none() && self.dropped.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotDay {
    pub bot: String,
    /// Today's rolled level total (`None` until the bot is first eligible today).
    pub target: Option<u64>,
    pub min_gap_minutes: u32,
    pub skip: Option<Reason>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayPlan {
    pub device: String,
    /// Local date, `YYYY-MM-DD`.
    pub date: String,
    pub bots: Vec<BotDay>,
    /// Sorted by `start_ms`.
    pub sessions: Vec<Session>,
    pub next_id: u32,
}

impl DayPlan {
    pub fn bot(&self, name: &str) -> Option<&BotDay> {
        self.bots.iter().find(|b| b.bot == name)
    }

    fn gap_ms(&self, bot: &str) -> i64 {
        i64::from(self.bot(bot).map_or(1, |b| b.min_gap_minutes)) * MINUTE_MS
    }
}

/// Rest days rolled once per ISO week per phone and bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestWeek {
    pub device: String,
    pub bot: String,
    pub iso_year: i32,
    pub iso_week: u32,
    pub days: Vec<Weekday>,
}

/// Contents of `daily_plan.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanFile {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub days: Vec<DayPlan>,
    #[serde(default)]
    pub rest: Vec<RestWeek>,
}

pub fn plan_path(data_dir: &Path) -> PathBuf {
    data_dir.join(PLAN_FILE)
}

/// Reads the plan file; a missing file is an empty plan.
pub fn load(path: &Path) -> Result<PlanFile, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PlanFile::default()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// Writes the plan file atomically (temp file, flush, rename).
pub fn save(path: &Path, plan: &PlanFile) -> Result<(), String> {
    let mut plan = plan.clone();
    plan.version = PLAN_VERSION;
    let json = serde_json::to_vec_pretty(&plan).map_err(|e| e.to_string())?;
    write_atomic(path, &json).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

impl PlanFile {
    /// The phone's plan for the local date of `now`, if one was made.
    pub fn today(&self, device: &str, now: i64, zone: &dyn Zone) -> Option<&DayPlan> {
        let date = zone.local(now)?.date().format(DATE_FMT).to_string();
        self.days
            .iter()
            .find(|d| d.device == device && d.date == date)
    }

    pub fn rest_days(&self, device: &str, bot: &str, date: NaiveDate) -> Option<&[Weekday]> {
        let w = date.iso_week();
        self.rest
            .iter()
            .find(|r| {
                r.device == device
                    && r.bot == bot
                    && r.iso_year == w.year()
                    && r.iso_week == w.week()
            })
            .map(|r| r.days.as_slice())
    }

    /// Drops other dates' plans and other weeks' rest days.
    fn prune(&mut self, today: NaiveDate) {
        let date = today.format(DATE_FMT).to_string();
        let w = today.iso_week();
        self.days.retain(|d| d.date == date);
        self.rest
            .retain(|r| r.iso_year == w.year() && r.iso_week == w.week());
    }
}

// ---------------------------------------------------------------------------------------------
// Inputs and progress.

/// A bot with `schedule.daily` as the planner sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyBot {
    pub name: String,
    pub daily: DailySchedule,
    pub windows: Vec<Window>,
}

impl DailyBot {
    pub fn from_config(b: &BotConfig) -> Option<Self> {
        let daily = b.schedule.daily.clone()?;
        let windows = b.schedule.parsed().ok()?;
        Some(DailyBot {
            name: b.name.clone(),
            daily,
            windows,
        })
    }

    fn gap_ms(&self) -> i64 {
        i64::from(self.daily.min_gap_minutes) * MINUTE_MS
    }
}

/// Levels done per bot on one phone on a local date: every `history.jsonl` record counts,
/// scheduled or manual (`run-once`, dashboard), by the local date its run started.
pub fn progress_on(
    records: &[RunRecord],
    device: &str,
    date: NaiveDate,
    zone: &dyn Zone,
) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for r in records.iter().filter(|r| r.device == device) {
        let Ok(ms) = i64::try_from(r.started_ts) else {
            continue;
        };
        if zone.local(ms).map(|t| t.date()) == Some(date) {
            *out.entry(r.bot.clone()).or_insert(0) += r.levels_done;
        }
    }
    out
}

/// Levels a session may play when it starts: its share plus levels earlier sessions left
/// unplayed, capped by what is left of today's target. Earlier sessions count once they
/// started or were missed; one still pending runs first and plays its own share.
pub fn session_levels(day: &DayPlan, session: &Session, progress: u64) -> u64 {
    let Some(target) = day.bot(&session.bot).and_then(|b| b.target) else {
        return 0;
    };
    let left = target.saturating_sub(progress);
    let earlier: u64 = day
        .sessions
        .iter()
        .filter(|s| s.bot == session.bot && s.id != session.id)
        .filter(|s| (s.start_ms, s.id) < (session.start_ms, session.id))
        .filter(|s| {
            s.started_ms.is_some() || matches!(s.dropped, Some(Reason::Missed | Reason::InUse))
        })
        .map(|s| s.share)
        .sum();
    let carried = earlier.saturating_sub(progress);
    (session.share + carried).min(left)
}

/// A session that should start now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    pub id: u32,
    pub bot: String,
    /// `--max-levels` for this run.
    pub max_levels: u64,
}

/// The earliest pending session whose start has passed and whose window is still open.
pub fn due(day: &DayPlan, progress: &BTreeMap<String, u64>, now: i64) -> Option<Due> {
    due_all(day, progress, now).into_iter().next()
}

/// Every session `due` could return, earliest first (the daemon tries the next one when the
/// first one's bot cannot start right now).
pub fn due_all(day: &DayPlan, progress: &BTreeMap<String, u64>, now: i64) -> Vec<Due> {
    day.sessions
        .iter()
        .filter(|s| s.pending() && s.start_ms <= now && now < s.window_end_ms)
        .filter_map(|s| {
            let done = progress.get(&s.bot).copied().unwrap_or(0);
            let max_levels = session_levels(day, s, done);
            (max_levels > 0).then(|| Due {
                id: s.id,
                bot: s.bot.clone(),
                max_levels,
            })
        })
        .collect()
}

impl PlanFile {
    /// Marks a session of the phone's plan for the local date of `now` as started.
    pub fn mark_started(&mut self, device: &str, id: u32, now: i64, zone: &dyn Zone) -> bool {
        let Some(date) = zone
            .local(now)
            .map(|t| t.date().format(DATE_FMT).to_string())
        else {
            return false;
        };
        let session = self
            .days
            .iter_mut()
            .filter(|d| d.device == device && d.date == date)
            .flat_map(|d| d.sessions.iter_mut())
            .find(|s| s.id == id && s.pending());
        match session {
            Some(s) => {
                s.started_ms = Some(now);
                true
            }
            None => false,
        }
    }

    /// The session `id` in the phone's plan for the local date of `at`.
    fn session_mut(
        &mut self,
        device: &str,
        id: u32,
        at: i64,
        zone: &dyn Zone,
    ) -> Option<&mut Session> {
        let date = zone.local(at)?.date().format(DATE_FMT).to_string();
        self.days
            .iter_mut()
            .filter(|d| d.device == device && d.date == date)
            .flat_map(|d| d.sessions.iter_mut())
            .find(|s| s.id == id)
    }

    /// Records a pre-check skip on a pending session (it stays pending).
    pub fn note_skip(
        &mut self,
        device: &str,
        id: u32,
        now: i64,
        zone: &dyn Zone,
        reason: Reason,
        detail: &str,
    ) -> bool {
        match self
            .session_mut(device, id, now, zone)
            .filter(|s| s.pending())
        {
            Some(s) => {
                set_note(s, reason, now, detail);
                true
            }
            None => false,
        }
    }

    /// Someone is using the phone: moves the pending session `delay_ms` later when it still
    /// starts before its window closes, otherwise drops it as `in_use`.
    pub fn defer_in_use(
        &mut self,
        device: &str,
        id: u32,
        now: i64,
        delay_ms: i64,
        zone: &dyn Zone,
        detail: &str,
    ) -> Deferral {
        let Some(s) = self
            .session_mut(device, id, now, zone)
            .filter(|s| s.pending())
        else {
            return Deferral::NotFound;
        };
        set_note(s, Reason::InUse, now, detail);
        let start = now.saturating_add(delay_ms);
        if start >= s.window_end_ms {
            s.dropped = Some(Reason::InUse);
            return Deferral::Dropped;
        }
        s.start_ms = start;
        s.start_local = zone
            .local(start)
            .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default();
        for d in self.days.iter_mut().filter(|d| d.device == device) {
            d.sessions.sort_by_key(|s| (s.start_ms, s.id));
        }
        Deferral::Moved(start)
    }

    /// The started session `id` found a secure lock screen: dropped as `device_locked`. Its
    /// planned levels carry over to the bot's next session like a missed one.
    pub fn mark_device_locked(
        &mut self,
        device: &str,
        id: u32,
        started_ms: i64,
        now: i64,
        zone: &dyn Zone,
    ) -> bool {
        match self
            .session_mut(device, id, started_ms, zone)
            .filter(|s| s.started_ms.is_some())
        {
            Some(s) => {
                s.dropped = Some(Reason::DeviceLocked);
                set_note(
                    s,
                    Reason::DeviceLocked,
                    now,
                    "secure lock screen after waking",
                );
                true
            }
            None => false,
        }
    }
}

fn set_note(s: &mut Session, reason: Reason, now: i64, detail: &str) {
    let count = s.note.as_ref().map_or(0, |n| n.count) + 1;
    s.note = Some(SessionNote {
        reason,
        at_ms: now,
        detail: detail.to_string(),
        count,
    });
}

/// What `defer_in_use` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deferral {
    /// New start time.
    Moved(i64),
    /// Not enough window left: dropped as `in_use`.
    Dropped,
    /// No such pending session today.
    NotFound,
}

/// A random 10–15 minute deferral for a phone in use.
pub fn in_use_delay(rng: &mut Rng) -> i64 {
    const SPREAD: u64 = 5 * MINUTE_MS as u64;
    10 * MINUTE_MS + i64::try_from(rng.below(SPREAD + 1)).unwrap_or(0)
}

// ---------------------------------------------------------------------------------------------
// Window segments (UTC instants, half-open `[start, end)`).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seg {
    start: i64,
    end: i64,
}

/// The bot's windows on a local date as instants, cut at the date's midnights.
fn day_segments(windows: &[Window], date: NaiveDate, zone: &dyn Zone) -> Vec<Seg> {
    let midnight = NaiveTime::MIN;
    let Some(next) = date.succ_opt() else {
        return Vec::new();
    };
    let mut local = Vec::new();
    for w in windows {
        if w.start < w.end {
            local.push((date.and_time(w.start), date.and_time(w.end)));
        } else {
            local.push((date.and_time(midnight), date.and_time(w.end)));
            local.push((date.and_time(w.start), next.and_time(midnight)));
        }
    }
    let mut segs: Vec<Seg> = local
        .into_iter()
        .filter_map(|(a, b)| {
            let seg = Seg {
                start: resolve(zone, a)?,
                end: resolve(zone, b)?,
            };
            (seg.start < seg.end).then_some(seg)
        })
        .collect();
    segs.sort_by_key(|s| s.start);
    let mut merged: Vec<Seg> = Vec::new();
    for s in segs {
        match merged.last_mut() {
            Some(last) if s.start <= last.end => last.end = last.end.max(s.end),
            _ => merged.push(s),
        }
    }
    merged
}

/// The part of the segments at or after `from`.
fn clip_from(segs: &[Seg], from: i64) -> Vec<Seg> {
    segs.iter()
        .filter(|s| s.end > from)
        .map(|s| Seg {
            start: s.start.max(from),
            end: s.end,
        })
        .collect()
}

/// The segments minus `[lo, hi)`.
fn subtract(segs: &[Seg], lo: i64, hi: i64) -> Vec<Seg> {
    let mut out = Vec::new();
    for s in segs {
        if hi <= s.start || lo >= s.end {
            out.push(*s);
            continue;
        }
        if s.start < lo {
            out.push(Seg {
                start: s.start,
                end: lo,
            });
        }
        if hi < s.end {
            out.push(Seg {
                start: hi,
                end: s.end,
            });
        }
    }
    out
}

/// Earliest start at or after `t`.
fn earliest_in(segs: &[Seg], t: i64) -> Option<i64> {
    segs.iter().find(|s| s.end > t).map(|s| s.start.max(t))
}

/// Latest start at or before `t`.
fn latest_in(segs: &[Seg], t: i64) -> Option<i64> {
    segs.iter()
        .rev()
        .find(|s| s.start <= t)
        .map(|s| t.min(s.end - 1))
}

fn seg_end(segs: &[Seg], t: i64) -> i64 {
    segs.iter()
        .find(|s| s.start <= t && t < s.end)
        .map_or(t + 1, |s| s.end)
}

/// The point at fraction `frac` of the measure of `segs ∩ [lo, hi]`.
fn sample_in(segs: &[Seg], lo: i64, hi: i64, frac: f64) -> Option<i64> {
    let pieces: Vec<(i64, i64)> = segs
        .iter()
        .map(|s| (s.start.max(lo), (s.end - 1).min(hi)))
        .filter(|(a, b)| a <= b)
        .collect();
    let total: i128 = pieces.iter().map(|(a, b)| i128::from(b - a) + 1).sum();
    if total == 0 {
        return None;
    }
    let mut off = ((frac.clamp(0.0, 1.0) * total as f64) as i128).min(total - 1);
    for (a, b) in pieces {
        let len = i128::from(b - a) + 1;
        if off < len {
            return Some(a + i64::try_from(off).ok()?);
        }
        off -= len;
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Placement.

struct Cand {
    segs: Vec<Seg>,
    gap: i64,
    want: u32,
}

/// The session before the ones being placed.
#[derive(Clone, Copy)]
struct Prev {
    cand: Option<usize>,
    start: i64,
    gap: i64,
}

/// Picks a mixed order and the earliest feasible start for each session. Among bots whose
/// next possible start is close (within the largest gap, i.e. overlapping windows), the
/// previous bot is excluded while another one can go, then one is drawn weighted by sessions
/// left. A bot that no longer fits stops early (fewer sessions).
fn pack_mixed(cands: &[Cand], prev: Option<Prev>, rng: &mut Rng) -> Vec<(usize, i64)> {
    let horizon = cands.iter().map(|c| c.gap).max().unwrap_or(0);
    let mut left: Vec<u32> = cands.iter().map(|c| c.want).collect();
    let mut prev = prev;
    let mut out = Vec::new();
    loop {
        let mut feasible = Vec::new();
        for (i, c) in cands.iter().enumerate() {
            if left[i] == 0 {
                continue;
            }
            let lo = prev.map_or(i64::MIN, |p| p.start + p.gap.max(c.gap));
            match earliest_in(&c.segs, lo) {
                Some(e) => feasible.push((i, e)),
                None => left[i] = 0,
            }
        }
        let Some(first) = feasible.iter().map(|&(_, e)| e).min() else {
            break;
        };
        let mut near: Vec<(usize, i64)> = feasible
            .into_iter()
            .filter(|&(_, e)| e <= first.saturating_add(horizon))
            .collect();
        let last = prev.and_then(|p| p.cand);
        if near.iter().any(|&(i, _)| Some(i) != last) {
            near.retain(|&(i, _)| Some(i) != last);
        }
        let total: u64 = near.iter().map(|&(i, _)| u64::from(left[i])).sum();
        let mut pick = rng.below(total);
        let mut chosen = near[0];
        for &(i, e) in &near {
            let w = u64::from(left[i]);
            if pick < w {
                chosen = (i, e);
                break;
            }
            pick -= w;
        }
        let (i, e) = chosen;
        left[i] -= 1;
        out.push((i, e));
        prev = Some(Prev {
            cand: Some(i),
            start: e,
            gap: cands[i].gap,
        });
    }
    out
}

/// Moves a feasible earliest-start sequence to random times, keeping its order, the gaps
/// between neighbours and each start inside its segments. The latest feasible start of each
/// session is computed backwards; going forwards, each start is drawn like the first of the
/// remaining `k` uniform points, so sessions spread over the whole remaining window.
fn spread(items: &[(&[Seg], i64)], gaps: &[i64], rng: &mut Rng) -> Vec<i64> {
    let n = items.len();
    if n == 0 {
        return Vec::new();
    }
    let mut late = vec![0i64; n];
    late[n - 1] = latest_in(items[n - 1].0, i64::MAX).unwrap_or(items[n - 1].1);
    for i in (0..n - 1).rev() {
        late[i] = latest_in(items[i].0, late[i + 1] - gaps[i])
            .unwrap_or(items[i].1)
            .max(items[i].1);
    }
    let mut out: Vec<i64> = Vec::with_capacity(n);
    for i in 0..n {
        let (segs, earliest) = items[i];
        let lo = match out.last() {
            Some(&p) => earliest.max(p + gaps[i - 1]),
            None => earliest,
        };
        let k = (n - i) as f64;
        let frac = 1.0 - (1.0 - rng.unit()).powf(1.0 / k);
        out.push(sample_in(segs, lo, late[i], frac).unwrap_or(lo));
    }
    out
}

/// Earliest-start packing of one bot's sessions with its own gap.
fn pack_single(segs: &[Seg], gap: i64, max: u32) -> Vec<i64> {
    let mut out = Vec::new();
    let mut next = earliest_in(segs, i64::MIN);
    while let Some(t) = next {
        if out.len() >= max as usize {
            break;
        }
        out.push(t);
        next = earliest_in(segs, t + gap);
    }
    out
}

/// Places a bot switched on (or re-enabled) mid-day around the sessions already planned,
/// without moving them: at least the larger gap from each, never two of its own sessions in
/// a row while another bot's pending session follows (at most one per gap between them),
/// any number after the last one.
fn fit_around(day: &DayPlan, w: &Want, now: i64, rng: &mut Rng) -> Vec<i64> {
    let (bot, gap, want) = (w.bot.name.as_str(), w.bot.gap_ms(), w.sessions);
    let live: Vec<&Session> = day
        .sessions
        .iter()
        .filter(|s| s.dropped.is_none())
        .collect();
    let mut free = w.segs.clone();
    for s in &live {
        let g = gap.max(day.gap_ms(&s.bot));
        free = subtract(&free, s.start_ms - g + 1, s.start_ms + g);
    }
    let mut others: Vec<i64> = live
        .iter()
        .filter(|s| s.bot != bot && s.started_ms.is_none())
        .map(|s| s.start_ms)
        .collect();
    others.sort_unstable();
    let n_others = others.len();
    let first_slot = others.partition_point(|&f| f <= now);
    let last_is_self = live
        .iter()
        .filter(|s| s.start_ms <= now || s.started_ms.is_some())
        .max_by_key(|s| s.start_ms)
        .is_some_and(|s| s.bot == bot);
    let mut slots: BTreeMap<usize, Vec<Seg>> = BTreeMap::new();
    for s in free {
        slots
            .entry(others.partition_point(|&f| f < s.start))
            .or_default()
            .push(s);
    }
    let trailing = slots.remove(&n_others).unwrap_or_default();
    let tail = pack_single(&trailing, gap, want);
    let mut units: Vec<Option<usize>> = slots
        .keys()
        .copied()
        .filter(|&k| k < n_others && !(last_is_self && k == first_slot))
        .map(Some)
        .collect();
    units.extend(std::iter::repeat_n(None, tail.len()));
    rng.shuffle(&mut units);
    units.truncate(want as usize);
    let mut out = Vec::new();
    let mut tail_count = 0usize;
    for u in units {
        match u {
            Some(k) => {
                let frac = rng.unit();
                if let Some(t) = slots
                    .get(&k)
                    .and_then(|s| sample_in(s, i64::MIN, i64::MAX, frac))
                {
                    out.push(t);
                }
            }
            None => tail_count += 1,
        }
    }
    let items: Vec<(&[Seg], i64)> = tail[..tail_count]
        .iter()
        .map(|&p| (trailing.as_slice(), p))
        .collect();
    out.extend(spread(
        &items,
        &vec![gap; tail_count.saturating_sub(1)],
        rng,
    ));
    out.sort_unstable();
    out
}

/// Splits `total` levels into `n` random shares of at least 1 that sum to `total`
/// (each roughly `total / n`, ±30%).
fn split_levels(total: u64, n: usize, rng: &mut Rng) -> Vec<u64> {
    if n == 0 {
        return Vec::new();
    }
    let n64 = n as u64;
    let extra = total.saturating_sub(n64);
    let weights: Vec<u64> = (0..n).map(|_| 70 + rng.below(61)).collect();
    let sum_w: u64 = weights.iter().sum();
    let mut shares: Vec<u64> = weights
        .iter()
        .map(|&w| {
            1 + u64::try_from(u128::from(extra) * u128::from(w) / u128::from(sum_w)).unwrap_or(0)
        })
        .collect();
    let mut rest = total.max(n64) - shares.iter().sum::<u64>();
    let mut order: Vec<usize> = (0..n).collect();
    rng.shuffle(&mut order);
    for &i in order.iter().cycle() {
        if rest == 0 {
            break;
        }
        shares[i] += 1;
        rest -= 1;
    }
    shares
}

// ---------------------------------------------------------------------------------------------
// Refresh: the one entry point the daemon (Phase 7b) and `status` call.

fn eligibility(b: &DailyBot, date: NaiveDate, rest: &[Weekday]) -> Result<(), Reason> {
    let day = Weekday::from_chrono(date.weekday());
    if !b.daily.enabled {
        Err(Reason::Disabled)
    } else if !b.daily.days.contains(&day) {
        Err(Reason::NotScheduled)
    } else if rest.contains(&day) {
        Err(Reason::RestDay)
    } else if b.daily.skips(date) {
        Err(Reason::SkippedDate)
    } else {
        Ok(())
    }
}

/// Rolls this ISO week's rest days for the bot once; later calls keep them.
fn ensure_rest(file: &mut PlanFile, device: &str, b: &DailyBot, date: NaiveDate, rng: &mut Rng) {
    if file.rest_days(device, &b.name, date).is_some() {
        return;
    }
    let w = date.iso_week();
    let mut days = b.daily.days.clone();
    let k = (rng.roll(b.daily.rest_days_per_week) as usize).min(days.len());
    rng.shuffle(&mut days);
    days.truncate(k);
    days.sort();
    file.rest.push(RestWeek {
        device: device.into(),
        bot: b.name.clone(),
        iso_year: w.year(),
        iso_week: w.week(),
        days,
    });
}

/// Brings the phone's plan for today up to date at `now`:
///
/// - prunes other dates and weeks; rolls this week's rest days once per bot;
/// - drops pending sessions of bots that were switched off, skipped, removed or met their
///   quota, and sessions whose window closed (`missed`); started sessions are never touched;
/// - plans every bot that is eligible and not planned yet (start of day, daemon started
///   mid-window, or switched on mid-day). With nothing pending on the phone all such bots are
///   mixed on one timeline; otherwise each is fitted around the existing sessions, which keep
///   their times and shares.
///
/// `records` is the run history (`history.jsonl`); today's levels on this phone count.
pub fn refresh(
    file: &mut PlanFile,
    device: &str,
    bots: &[DailyBot],
    records: &[RunRecord],
    now: i64,
    zone: &dyn Zone,
    rng: &mut Rng,
) -> Result<(), String> {
    let today = zone
        .local(now)
        .ok_or_else(|| format!("time {now} is out of range"))?
        .date();
    file.prune(today);
    for b in bots {
        ensure_rest(file, device, b, today, rng);
    }
    let eligible: HashMap<&str, Result<(), Reason>> = bots
        .iter()
        .map(|b| {
            let rest = file.rest_days(device, &b.name, today).unwrap_or(&[]);
            (b.name.as_str(), eligibility(b, today, rest))
        })
        .collect();
    let progress = progress_on(records, device, today, zone);
    let done = |bot: &str| progress.get(bot).copied().unwrap_or(0);

    let date = today.format(DATE_FMT).to_string();
    let idx = match file
        .days
        .iter()
        .position(|d| d.device == device && d.date == date)
    {
        Some(i) => i,
        None => {
            file.days.push(DayPlan {
                device: device.into(),
                date,
                bots: Vec::new(),
                sessions: Vec::new(),
                next_id: 1,
            });
            file.days.len() - 1
        }
    };
    let day = &mut file.days[idx];

    // Drop pending sessions that should no longer run.
    let targets: HashMap<String, Option<u64>> =
        day.bots.iter().map(|b| (b.bot.clone(), b.target)).collect();
    for s in day.sessions.iter_mut().filter(|s| s.pending()) {
        let reason = match eligible.get(s.bot.as_str()) {
            None => Some(Reason::Removed),
            Some(Err(r)) => Some(*r),
            Some(Ok(())) => None,
        }
        .or_else(|| (now >= s.window_end_ms).then_some(Reason::Missed))
        .or_else(|| {
            let target = targets.get(&s.bot).copied().flatten()?;
            (done(&s.bot) >= target).then_some(Reason::QuotaMet)
        });
        s.dropped = reason;
    }
    for entry in day.bots.iter_mut() {
        if !eligible.contains_key(entry.bot.as_str()) {
            entry.skip = Some(Reason::Removed);
        }
    }

    // Decide who needs planning now.
    let mut to_plan: Vec<&DailyBot> = Vec::new();
    for b in bots {
        let has_pending = day.sessions.iter().any(|s| s.bot == b.name && s.pending());
        let pos = match day.bots.iter().position(|e| e.bot == b.name) {
            Some(p) => p,
            None => {
                day.bots.push(BotDay {
                    bot: b.name.clone(),
                    target: None,
                    min_gap_minutes: b.daily.min_gap_minutes,
                    skip: None,
                });
                day.bots.len() - 1
            }
        };
        let entry = &mut day.bots[pos];
        match eligible.get(b.name.as_str()) {
            Some(Err(r)) => entry.skip = Some(*r),
            _ => {
                let fresh = entry.target.is_none() && entry.skip.is_none();
                let back = entry.skip.is_some_and(Reason::replannable);
                if !has_pending && (fresh || back) {
                    to_plan.push(b);
                }
            }
        }
    }
    if to_plan.is_empty() {
        return Ok(());
    }

    // Roll targets and session counts.
    let mut wants: Vec<Want> = Vec::new();
    for b in to_plan {
        let Some(entry) = day.bots.iter_mut().find(|e| e.bot == b.name) else {
            continue;
        };
        let target = match entry.target {
            Some(t) => t,
            None => u64::from(rng.roll(b.daily.levels)),
        };
        entry.target = Some(target);
        entry.min_gap_minutes = b.daily.min_gap_minutes;
        let levels = target.saturating_sub(done(&b.name));
        if levels == 0 {
            entry.skip = Some(Reason::QuotaMet);
            continue;
        }
        let sessions = u64::from(rng.roll(b.daily.sessions)).min(levels);
        wants.push(Want {
            bot: b,
            levels,
            sessions: u32::try_from(sessions).unwrap_or(u32::MAX),
            segs: clip_from(&day_segments(&b.windows, today, zone), now),
        });
    }

    if !day.sessions.iter().any(Session::pending) {
        // Nothing pending on the phone: mix all of them on one timeline.
        let cands: Vec<Cand> = wants
            .iter()
            .map(|w| Cand {
                segs: w.segs.clone(),
                gap: w.bot.gap_ms(),
                want: w.sessions,
            })
            .collect();
        let prev = day
            .sessions
            .iter()
            .filter(|s| s.dropped.is_none())
            .max_by_key(|s| s.start_ms)
            .map(|s| Prev {
                cand: wants.iter().position(|w| w.bot.name == s.bot),
                start: s.start_ms,
                gap: day.gap_ms(&s.bot),
            });
        let order = pack_mixed(&cands, prev, rng);
        let items: Vec<(&[Seg], i64)> = order
            .iter()
            .map(|&(i, e)| (cands[i].segs.as_slice(), e))
            .collect();
        let gaps: Vec<i64> = order
            .windows(2)
            .map(|p| cands[p[0].0].gap.max(cands[p[1].0].gap))
            .collect();
        let starts = spread(&items, &gaps, rng);
        for (i, w) in wants.iter().enumerate() {
            let mine: Vec<i64> = order
                .iter()
                .zip(&starts)
                .filter(|((c, _), _)| *c == i)
                .map(|(_, &t)| t)
                .collect();
            commit(day, w, mine, zone, rng);
        }
    } else {
        // Fit each newcomer around what is already planned, in random order.
        rng.shuffle(&mut wants);
        for w in &wants {
            let starts = fit_around(day, w, now, rng);
            commit(day, w, starts, zone, rng);
        }
    }
    day.sessions.sort_by_key(|s| (s.start_ms, s.id));
    Ok(())
}

/// A bot being planned now.
struct Want<'a> {
    bot: &'a DailyBot,
    /// Levels to split over its sessions (target minus progress).
    levels: u64,
    sessions: u32,
    /// Its window segments today from `now` on.
    segs: Vec<Seg>,
}

/// Adds placed sessions with their level shares; a bot with no room left starts tomorrow.
fn commit(day: &mut DayPlan, w: &Want, starts: Vec<i64>, zone: &dyn Zone, rng: &mut Rng) {
    if let Some(entry) = day.bots.iter_mut().find(|e| e.bot == w.bot.name) {
        entry.skip = starts.is_empty().then_some(Reason::NoTimeLeft);
    }
    let shares = split_levels(w.levels, starts.len(), rng);
    for (start, share) in starts.into_iter().zip(shares) {
        let id = day.next_id;
        day.next_id += 1;
        day.sessions.push(Session {
            id,
            bot: w.bot.name.clone(),
            start_ms: start,
            start_local: zone
                .local(start)
                .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_default(),
            window_end_ms: seg_end(&w.segs, start),
            share,
            started_ms: None,
            dropped: None,
            note: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Schedule;
    use crate::util::testutil::TempDir;
    use std::collections::HashSet;

    const DEV: &str = "phone-1";
    const HOUR: i64 = 3_600_000;

    /// A zone with a standard and a DST offset (DST in `[from, until)` UTC).
    struct FakeZone {
        std: i64,
        dst: i64,
        from: i64,
        until: i64,
    }

    impl FakeZone {
        fn utc() -> Self {
            FakeZone {
                std: 0,
                dst: 0,
                from: 0,
                until: 0,
            }
        }

        /// US Eastern in 2026: EDT from 8 March 07:00Z to 1 November 06:00Z.
        fn eastern_2026() -> Self {
            FakeZone {
                std: -5 * HOUR,
                dst: -4 * HOUR,
                from: utc_ms(2026, 3, 8, 7, 0),
                until: utc_ms(2026, 11, 1, 6, 0),
            }
        }

        fn offset(&self, utc: i64) -> i64 {
            if self.from <= utc && utc < self.until {
                self.dst
            } else {
                self.std
            }
        }
    }

    impl Zone for FakeZone {
        fn local(&self, utc_ms: i64) -> Option<NaiveDateTime> {
            chrono::DateTime::from_timestamp_millis(utc_ms + self.offset(utc_ms))
                .map(|d| d.naive_utc())
        }

        fn instants(&self, local: NaiveDateTime) -> MappedLocalTime<i64> {
            let wall = local.and_utc().timestamp_millis();
            let mut c: Vec<i64> = [self.std, self.dst]
                .iter()
                .map(|o| wall - o)
                .filter(|&u| self.local(u) == Some(local))
                .collect();
            c.sort_unstable();
            c.dedup();
            match c[..] {
                [] => MappedLocalTime::None,
                [x] => MappedLocalTime::Single(x),
                [a, b, ..] => MappedLocalTime::Ambiguous(a, b),
            }
        }
    }

    fn naive(y: i32, m: u32, d: u32, h: u32, mi: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, m, d)
            .and_then(|d| d.and_hms_opt(h, mi, 0))
            .expect("valid date")
    }

    fn utc_ms(y: i32, m: u32, d: u32, h: u32, mi: u32) -> i64 {
        naive(y, m, d, h, mi).and_utc().timestamp_millis()
    }

    fn at(zone: &dyn Zone, y: i32, m: u32, d: u32, h: u32, mi: u32) -> i64 {
        resolve(zone, naive(y, m, d, h, mi)).expect("resolvable")
    }

    fn sched(levels: [u32; 2], sessions: [u32; 2], gap: u32) -> DailySchedule {
        DailySchedule {
            enabled: true,
            days: Weekday::ALL.to_vec(),
            rest_days_per_week: RangeSpec::exactly(0),
            levels: RangeSpec {
                min: levels[0],
                max: levels[1],
            },
            sessions: RangeSpec {
                min: sessions[0],
                max: sessions[1],
            },
            min_gap_minutes: gap,
            min_battery: 30,
            defer_if_in_use: true,
            skip_dates: Vec::new(),
        }
    }

    fn dbot(name: &str, windows: &[&str], daily: DailySchedule) -> DailyBot {
        let s = Schedule {
            every_minutes: None,
            windows: windows.iter().map(|w| w.to_string()).collect(),
            daily: Some(daily),
        };
        DailyBot {
            name: name.into(),
            windows: s.parsed().expect("windows"),
            daily: s.daily.clone().expect("daily"),
        }
    }

    fn rec(bot: &str, device: &str, start: i64, levels: u64) -> RunRecord {
        let mut r = crate::store::tests::run_record("1.0.0", "ok");
        r.bot = bot.into();
        r.device = device.into();
        r.started_ts = u64::try_from(start).expect("positive");
        r.levels_done = levels;
        r
    }

    fn plan(
        file: &mut PlanFile,
        bots: &[DailyBot],
        records: &[RunRecord],
        now: i64,
        zone: &dyn Zone,
        seed: u64,
    ) -> DayPlan {
        refresh(file, DEV, bots, records, now, zone, &mut Rng::new(seed)).expect("refresh");
        file.today(DEV, now, zone).expect("day plan").clone()
    }

    fn live(day: &DayPlan) -> Vec<&Session> {
        day.sessions
            .iter()
            .filter(|s| s.dropped.is_none())
            .collect()
    }

    fn in_windows(windows: &[Window], t: NaiveTime) -> bool {
        windows.iter().any(|w| {
            if w.start < w.end {
                t >= w.start && t < w.end
            } else {
                t >= w.start || t < w.end
            }
        })
    }

    /// New sessions start at or after `now`, inside the bot's windows, and neighbours on the
    /// phone are at least the larger of their two gaps apart (so never overlapping).
    fn assert_timeline(day: &DayPlan, bots: &[DailyBot], zone: &dyn Zone, now: i64) {
        let sessions = live(day);
        for s in &sessions {
            let b = bots.iter().find(|b| b.name == s.bot).expect("known bot");
            if s.started_ms.is_none() {
                assert!(s.start_ms >= now, "{s:?} before now");
            }
            let local = zone.local(s.start_ms).expect("local");
            assert!(in_windows(&b.windows, local.time()), "{s:?} outside window");
            assert!(s.start_ms < s.window_end_ms, "{s:?}");
            assert_eq!(s.start_local, local.format("%Y-%m-%d %H:%M:%S").to_string());
        }
        for p in sessions.windows(2) {
            let gap = day.gap_ms(&p[0].bot).max(day.gap_ms(&p[1].bot));
            assert!(
                p[1].start_ms - p[0].start_ms >= gap,
                "gap too small: {:?} -> {:?}",
                p[0],
                p[1]
            );
        }
    }

    /// The same bot never runs twice in a row while another bot still has sessions after.
    fn assert_mixed(day: &DayPlan) {
        let seq: Vec<&str> = live(day).iter().map(|s| s.bot.as_str()).collect();
        for i in 0..seq.len().saturating_sub(1) {
            if seq[i] == seq[i + 1] {
                assert!(
                    seq[i + 1..].iter().all(|b| *b == seq[i]),
                    "{} twice in a row with others left: {seq:?}",
                    seq[i]
                );
            }
        }
    }

    fn assert_shares(day: &DayPlan, bots: &[DailyBot], done: &BTreeMap<String, u64>) {
        for b in bots {
            let Some(entry) = day.bot(&b.name) else {
                continue;
            };
            let mine: Vec<&Session> = live(day).into_iter().filter(|s| s.bot == b.name).collect();
            if mine.is_empty() {
                continue;
            }
            let target = entry.target.expect("target rolled");
            assert!((b.daily.levels.min..=b.daily.levels.max).contains(&(target as u32)));
            assert!(mine.len() as u32 <= b.daily.sessions.max);
            assert!(mine.iter().all(|s| s.share >= 1));
            let sum: u64 = mine.iter().map(|s| s.share).sum();
            let left = target.saturating_sub(done.get(&b.name).copied().unwrap_or(0));
            assert_eq!(sum, left, "{}: shares sum to the levels left", b.name);
        }
    }

    fn three_bots() -> Vec<DailyBot> {
        vec![
            dbot("alpha", &["16:00-21:00"], sched([25, 35], [3, 5], 20)),
            dbot("beta", &["16:00-21:00"], sched([10, 20], [2, 4], 30)),
            dbot("gamma", &["16:00-21:00"], sched([5, 8], [1, 3], 20)),
        ]
    }

    #[test]
    fn rng_is_deterministic_and_in_range() {
        let a: Vec<u64> = (0..5)
            .scan(Rng::new(42), |r, _| Some(r.next_u64()))
            .collect();
        let b: Vec<u64> = (0..5)
            .scan(Rng::new(42), |r, _| Some(r.next_u64()))
            .collect();
        assert_eq!(a, b);
        assert_ne!(a[0], Rng::new(43).next_u64());
        let mut r = Rng::new(7);
        let mut seen = HashSet::new();
        for _ in 0..500 {
            let x = r.roll(RangeSpec { min: 3, max: 6 });
            assert!((3..=6).contains(&x));
            seen.insert(x);
            assert!(r.unit() < 1.0);
        }
        assert_eq!(seen.len(), 4, "every value is reachable");
        assert_eq!(r.roll(RangeSpec::exactly(9)), 9);
        assert_eq!(r.below(1), 0);
        assert_eq!(r.below(0), 0);
    }

    #[test]
    fn level_shares_sum_to_the_total() {
        let mut r = Rng::new(1);
        for total in 1..60u64 {
            for n in 1..=total.min(8) as usize {
                let s = split_levels(total, n, &mut r);
                assert_eq!(s.len(), n);
                assert_eq!(s.iter().sum::<u64>(), total);
                assert!(s.iter().all(|&x| x >= 1), "{total}/{n}: {s:?}");
            }
        }
        assert!(split_levels(5, 0, &mut r).is_empty());
    }

    #[test]
    fn sessions_are_inside_the_window_gapped_and_mixed() {
        let zone = FakeZone::utc();
        let bots = three_bots();
        let now = at(&zone, 2026, 12, 7, 8, 0);
        let mut firsts = HashSet::new();
        for seed in 0..300 {
            let mut file = PlanFile::default();
            let day = plan(&mut file, &bots, &[], now, &zone, seed);
            assert_eq!(day.date, "2026-12-07");
            assert!(day
                .sessions
                .windows(2)
                .all(|p| p[0].start_ms <= p[1].start_ms));
            assert_timeline(&day, &bots, &zone, now);
            assert_mixed(&day);
            assert_shares(&day, &bots, &BTreeMap::new());
            for b in &bots {
                assert!(
                    day.sessions.iter().any(|s| s.bot == b.name),
                    "seed {seed}: {} got no session",
                    b.name
                );
            }
            let ids: HashSet<u32> = day.sessions.iter().map(|s| s.id).collect();
            assert_eq!(ids.len(), day.sessions.len(), "unique ids");
            firsts.insert(day.sessions[0].start_ms);
        }
        assert!(firsts.len() > 250, "start times are random");
        // Same seed, same plan.
        let a = plan(&mut PlanFile::default(), &bots, &[], now, &zone, 5);
        let b = plan(&mut PlanFile::default(), &bots, &[], now, &zone, 5);
        assert_eq!(a, b);
    }

    #[test]
    fn a_mid_window_start_uses_the_remaining_window_only() {
        let zone = FakeZone::utc();
        let bots = three_bots();
        for seed in 0..100 {
            let now = at(&zone, 2026, 12, 7, 18, 30);
            let day = plan(&mut PlanFile::default(), &bots, &[], now, &zone, seed);
            assert!(!day.sessions.is_empty());
            assert!(day.sessions.iter().all(|s| s.start_ms >= now));
            assert_timeline(&day, &bots, &zone, now);
            assert_mixed(&day);
            assert_shares(&day, &bots, &BTreeMap::new());
        }
        // One minute left: room for a single session; the others start tomorrow.
        let now = at(&zone, 2026, 12, 7, 20, 59);
        let day = plan(&mut PlanFile::default(), &bots, &[], now, &zone, 3);
        assert_eq!(live(&day).len(), 1);
        let skipped = day
            .bots
            .iter()
            .filter(|b| b.skip == Some(Reason::NoTimeLeft))
            .count();
        assert_eq!(skipped, 2);
        // After the window: nothing today.
        let now = at(&zone, 2026, 12, 7, 21, 0);
        let day = plan(&mut PlanFile::default(), &bots, &[], now, &zone, 3);
        assert!(day.sessions.is_empty());
        assert!(day.bots.iter().all(|b| b.skip == Some(Reason::NoTimeLeft)));
    }

    #[test]
    fn separate_windows_run_in_time_order_and_midnight_windows_are_cut() {
        let zone = FakeZone::utc();
        let bots = vec![
            dbot("morning", &["08:00-10:00"], sched([6, 6], [3, 3], 20)),
            dbot("evening", &["16:00-21:00"], sched([6, 6], [3, 3], 20)),
            dbot("night", &["22:00-02:00"], sched([4, 4], [4, 4], 20)),
        ];
        let now = at(&zone, 2026, 12, 7, 0, 0);
        for seed in 0..50 {
            let day = plan(&mut PlanFile::default(), &bots, &[], now, &zone, seed);
            assert_timeline(&day, &bots, &zone, now);
            assert_eq!(live(&day).len(), 10);
            let morning: Vec<i64> = live(&day)
                .iter()
                .filter(|s| s.bot == "morning")
                .map(|s| s.start_ms)
                .collect();
            assert_eq!(
                morning.len(),
                3,
                "repeats allowed: nobody else can run then"
            );
            for s in live(&day).iter().filter(|s| s.bot == "night") {
                let t = zone.local(s.start_ms).expect("local");
                assert_eq!(t.date(), naive(2026, 12, 7, 0, 0).date(), "stays on today");
                assert!(s.window_end_ms <= at(&zone, 2026, 12, 8, 0, 0));
            }
        }
    }

    #[test]
    fn quota_carry_over_within_the_day_and_none_into_the_next() {
        let zone = FakeZone::utc();
        let bots = vec![dbot("alpha", &["16:00-21:00"], sched([30, 30], [3, 3], 20))];
        let mut file = PlanFile::default();
        let day = plan(
            &mut file,
            &bots,
            &[],
            at(&zone, 2026, 12, 7, 8, 0),
            &zone,
            11,
        );
        let s: Vec<Session> = day.sessions.clone();
        assert_eq!(s.len(), 3);
        assert_eq!(s.iter().map(|x| x.share).sum::<u64>(), 30);
        assert_eq!(due(&day, &BTreeMap::new(), s[0].start_ms - 1), None);
        // Before anything starts, each session shows its own share (pending ones don't carry).
        for x in &s {
            assert_eq!(session_levels(&day, x, 0), x.share);
        }

        // Session 1 is due with its share; it plays two levels short.
        let p0 = BTreeMap::new();
        let d = due(&day, &p0, s[0].start_ms).expect("due");
        assert_eq!((d.id, d.max_levels), (s[0].id, s[0].share));
        file.days[0].sessions[0].started_ms = Some(s[0].start_ms);
        let mut records = vec![rec("alpha", DEV, s[0].start_ms, s[0].share - 2)];

        // Session 2 gets its share plus the two unplayed levels.
        let day = plan(&mut file, &bots, &records, s[1].start_ms, &zone, 99);
        let p1 = progress_on(&records, DEV, naive(2026, 12, 7, 0, 0).date(), &zone);
        let d = due(&day, &p1, s[1].start_ms).expect("due");
        assert_eq!((d.id, d.max_levels), (s[1].id, s[1].share + 2));
        file.days[0].sessions[1].started_ms = Some(s[1].start_ms);
        records.push(rec("alpha", DEV, s[1].start_ms, s[1].share + 2));

        // Session 3: share, capped at what is left.
        let day = plan(&mut file, &bots, &records, s[2].start_ms, &zone, 99);
        let p2 = progress_on(&records, DEV, naive(2026, 12, 7, 0, 0).date(), &zone);
        assert_eq!(p2["alpha"], s[0].share + s[1].share);
        let d = due(&day, &p2, s[2].start_ms).expect("due");
        assert_eq!(d.max_levels, s[2].share);

        // A manual run meets the quota first: the last session is dropped.
        records.push(rec("alpha", DEV, s[2].start_ms - 1000, 50));
        let day = plan(&mut file, &bots, &records, s[2].start_ms, &zone, 99);
        assert_eq!(day.sessions[2].dropped, Some(Reason::QuotaMet));
        assert_eq!(day.sessions[0].dropped, None, "started sessions are kept");
        let p3 = progress_on(&records, DEV, naive(2026, 12, 7, 0, 0).date(), &zone);
        assert_eq!(due(&day, &p3, s[2].start_ms), None);

        // Next day: fresh target and shares, yesterday's shortfall does not carry.
        let next = at(&zone, 2026, 12, 8, 8, 0);
        let day = plan(&mut file, &bots, &records, next, &zone, 12);
        assert_eq!(file.days.len(), 1, "yesterday was pruned");
        assert_eq!(day.date, "2026-12-08");
        let first = &day.sessions[0];
        let d = due(&day, &BTreeMap::new(), first.start_ms).expect("due");
        assert_eq!(d.max_levels, first.share);
        assert_eq!(day.sessions.iter().map(|x| x.share).sum::<u64>(), 30);
    }

    #[test]
    fn missed_sessions_carry_to_later_windows_and_are_dropped_at_close() {
        let zone = FakeZone::utc();
        let bots = vec![dbot(
            "alpha",
            &["08:00-10:00", "16:00-21:00"],
            sched([20, 20], [4, 4], 20),
        )];
        let mut file = PlanFile::default();
        let day = plan(
            &mut file,
            &bots,
            &[],
            at(&zone, 2026, 12, 7, 0, 0),
            &zone,
            4,
        );
        let morning: Vec<Session> = day
            .sessions
            .iter()
            .filter(|s| s.window_end_ms == at(&zone, 2026, 12, 7, 10, 0))
            .cloned()
            .collect();
        let evening: Vec<Session> = day
            .sessions
            .iter()
            .filter(|s| s.window_end_ms == at(&zone, 2026, 12, 7, 21, 0))
            .cloned()
            .collect();
        assert_eq!(morning.len() + evening.len(), 4);
        // The phone was off all morning: those sessions are missed and their levels carry.
        let noon = at(&zone, 2026, 12, 7, 12, 0);
        let day = plan(&mut file, &bots, &[], noon, &zone, 4);
        for m in &morning {
            let s = day.sessions.iter().find(|s| s.id == m.id).expect("kept");
            assert_eq!(s.dropped, Some(Reason::Missed));
        }
        if let Some(e) = evening.first() {
            let carried: u64 = morning.iter().map(|m| m.share).sum();
            let d = due(&day, &BTreeMap::new(), e.start_ms).expect("due");
            assert_eq!(d.max_levels, e.share + carried);
        }
        // After the last window everything left is dropped.
        let day = plan(
            &mut file,
            &bots,
            &[],
            at(&zone, 2026, 12, 7, 22, 0),
            &zone,
            4,
        );
        assert!(day
            .sessions
            .iter()
            .all(|s| s.dropped == Some(Reason::Missed)));
        assert_eq!(
            due(&day, &BTreeMap::new(), at(&zone, 2026, 12, 7, 22, 0)),
            None
        );
    }

    #[test]
    fn manual_runs_count_toward_todays_quota() {
        let zone = FakeZone::utc();
        let today = naive(2026, 12, 7, 0, 0).date();
        let records = vec![
            rec("alpha", DEV, at(&zone, 2026, 12, 7, 9, 0), 7),
            rec("alpha", DEV, at(&zone, 2026, 12, 7, 23, 59), 3),
            rec("alpha", "other-phone", at(&zone, 2026, 12, 7, 9, 0), 100),
            rec("beta", DEV, at(&zone, 2026, 12, 7, 9, 0), 4),
            rec("alpha", DEV, at(&zone, 2026, 12, 6, 23, 59), 100),
            rec("alpha", DEV, at(&zone, 2026, 12, 8, 0, 0), 100),
        ];
        let p = progress_on(&records, DEV, today, &zone);
        assert_eq!(p.get("alpha"), Some(&10));
        assert_eq!(p.get("beta"), Some(&4));
        assert_eq!(p.len(), 2);

        // Ten levels already done by hand: the plan splits the 20 left.
        let bots = vec![dbot("alpha", &["16:00-21:00"], sched([30, 30], [3, 3], 20))];
        let manual = &records[..1];
        let mut manual = manual.to_vec();
        manual.push(rec("alpha", DEV, at(&zone, 2026, 12, 7, 9, 30), 3));
        let now = at(&zone, 2026, 12, 7, 10, 0);
        let day = plan(&mut PlanFile::default(), &bots, &manual, now, &zone, 2);
        assert_eq!(day.bot("alpha").and_then(|b| b.target), Some(30));
        assert_eq!(day.sessions.iter().map(|s| s.share).sum::<u64>(), 20);
        let done = progress_on(&manual, DEV, today, &zone);
        assert_shares(&day, &bots, &done);

        // The quota met by hand before planning: no sessions today.
        let full = vec![rec("alpha", DEV, at(&zone, 2026, 12, 7, 9, 0), 30)];
        let day = plan(&mut PlanFile::default(), &bots, &full, now, &zone, 2);
        assert!(day.sessions.is_empty());
        assert_eq!(
            day.bot("alpha").and_then(|b| b.skip),
            Some(Reason::QuotaMet)
        );

        // Met by hand after planning: pending sessions are dropped.
        let mut file = PlanFile::default();
        plan(&mut file, &bots, &[], now, &zone, 2);
        let later = at(&zone, 2026, 12, 7, 11, 0);
        let full = vec![rec("alpha", DEV, later, 31)];
        let day = plan(&mut file, &bots, &full, later, &zone, 2);
        assert!(day
            .sessions
            .iter()
            .all(|s| s.dropped == Some(Reason::QuotaMet)));
    }

    #[test]
    fn run_days_weekly_rest_days_and_skip_dates() {
        let zone = FakeZone::utc();
        let monday = at(&zone, 2026, 12, 7, 8, 0);

        // Not a run day.
        let mut d = sched([5, 5], [1, 1], 20);
        d.days = vec![Weekday::Tue, Weekday::Thu];
        let bots = vec![dbot("alpha", &["16:00-21:00"], d)];
        let day = plan(&mut PlanFile::default(), &bots, &[], monday, &zone, 1);
        assert!(day.sessions.is_empty());
        assert_eq!(
            day.bot("alpha").and_then(|b| b.skip),
            Some(Reason::NotScheduled)
        );
        let tuesday = at(&zone, 2026, 12, 8, 8, 0);
        let day = plan(&mut PlanFile::default(), &bots, &[], tuesday, &zone, 1);
        assert_eq!(day.sessions.len(), 1);

        // Two rest days a week, rolled once and kept for the whole ISO week.
        let mut d = sched([5, 5], [1, 1], 20);
        d.rest_days_per_week = RangeSpec::exactly(2);
        let bots = vec![dbot("alpha", &["16:00-21:00"], d)];
        let mut file = PlanFile::default();
        plan(&mut file, &bots, &[], monday, &zone, 1);
        let week = file.rest.clone();
        assert_eq!(week.len(), 1);
        assert_eq!(week[0].days.len(), 2);
        assert_eq!((week[0].iso_year, week[0].iso_week), (2026, 50));
        let mut rest_seen = 0;
        for (offset, seed) in (0..7).zip(100u64..) {
            let now = monday + offset * 24 * HOUR;
            let day = plan(&mut file, &bots, &[], now, &zone, seed);
            assert_eq!(file.rest, week, "rest days never re-roll inside the week");
            let wd = Weekday::from_chrono(zone.local(now).expect("local").date().weekday());
            if week[0].days.contains(&wd) {
                rest_seen += 1;
                assert!(day.sessions.is_empty());
                assert_eq!(day.bot("alpha").and_then(|b| b.skip), Some(Reason::RestDay));
            } else {
                assert_eq!(day.sessions.len(), 1, "{wd:?}");
            }
        }
        assert_eq!(rest_seen, 2);
        // Next ISO week: new roll, last week's entry pruned.
        plan(&mut file, &bots, &[], monday + 7 * 24 * HOUR, &zone, 5);
        assert_eq!(file.rest.len(), 1);
        assert_eq!(file.rest[0].iso_week, 51);

        // More rest days than run days: clamped, the bot rests every run day.
        let mut d = sched([5, 5], [1, 1], 20);
        d.days = vec![Weekday::Mon, Weekday::Tue];
        d.rest_days_per_week = RangeSpec::exactly(5);
        let bots = vec![dbot("alpha", &["16:00-21:00"], d)];
        let mut file = PlanFile::default();
        let day = plan(&mut file, &bots, &[], monday, &zone, 1);
        assert_eq!(file.rest[0].days, vec![Weekday::Mon, Weekday::Tue]);
        assert_eq!(day.bot("alpha").and_then(|b| b.skip), Some(Reason::RestDay));

        // One-off skip date.
        let mut d = sched([5, 5], [2, 2], 20);
        d.skip_dates = vec!["2026-12-07".into()];
        let skip = vec![dbot("alpha", &["16:00-21:00"], d)];
        let day = plan(&mut PlanFile::default(), &skip, &[], monday, &zone, 1);
        assert!(day.sessions.is_empty());
        assert_eq!(
            day.bot("alpha").and_then(|b| b.skip),
            Some(Reason::SkippedDate)
        );
        let day = plan(&mut PlanFile::default(), &skip, &[], tuesday, &zone, 1);
        assert_eq!(day.sessions.len(), 2);

        // "Skip today" mid-day drops what is pending; a started session is kept.
        let plain = vec![dbot("alpha", &["16:00-21:00"], sched([5, 5], [2, 2], 20))];
        let mut file = PlanFile::default();
        let day = plan(&mut file, &plain, &[], monday, &zone, 1);
        let first = day.sessions[0].clone();
        file.days[0].sessions[0].started_ms = Some(first.start_ms);
        let day = plan(&mut file, &skip, &[], first.start_ms + 60_000, &zone, 1);
        assert_eq!(day.sessions[0].dropped, None);
        assert_eq!(day.sessions[1].dropped, Some(Reason::SkippedDate));
    }

    #[test]
    fn switching_off_mid_day_drops_only_that_bots_pending_sessions() {
        let zone = FakeZone::utc();
        let mut bots = three_bots();
        let mut file = PlanFile::default();
        let before = plan(
            &mut file,
            &bots,
            &[],
            at(&zone, 2026, 12, 7, 8, 0),
            &zone,
            21,
        );
        let first_alpha = before
            .sessions
            .iter()
            .position(|s| s.bot == "alpha")
            .expect("alpha");
        let running = before.sessions[first_alpha].clone();
        file.days[0].sessions[first_alpha].started_ms = Some(running.start_ms);
        bots[0].daily.enabled = false;
        let now = running.start_ms + 60_000;
        let day = plan(&mut file, &bots, &[], now, &zone, 22);
        for (old, new) in before.sessions.iter().zip(&day.sessions) {
            assert_eq!(old.id, new.id);
            assert_eq!((old.start_ms, old.share), (new.start_ms, new.share));
            if old.bot != "alpha" || old.id == running.id {
                assert_eq!(new.dropped, None, "{new:?} untouched");
            } else {
                assert_eq!(new.dropped, Some(Reason::Disabled));
            }
        }
        assert_eq!(day.sessions[first_alpha].started_ms, Some(running.start_ms));
        assert_eq!(
            day.bot("alpha").and_then(|b| b.skip),
            Some(Reason::Disabled)
        );

        // Back on the same day: same target, new sessions for the levels left, others kept.
        let target = day.bot("alpha").and_then(|b| b.target);
        bots[0].daily.enabled = true;
        let records = vec![rec("alpha", DEV, running.start_ms, running.share)];
        let later = now + 20 * 60_000;
        for s in file.days[0].sessions.iter_mut() {
            if s.dropped.is_none() && s.start_ms <= later {
                s.started_ms = Some(s.start_ms);
            }
        }
        let again = plan(&mut file, &bots, &records, later, &zone, 23);
        assert_eq!(again.bot("alpha").and_then(|b| b.target), target);
        let fresh: Vec<&Session> = again
            .sessions
            .iter()
            .filter(|s| s.bot == "alpha" && s.pending())
            .collect();
        if again.bot("alpha").and_then(|b| b.skip).is_none() {
            assert!(!fresh.is_empty());
            let left = target.expect("target") - running.share;
            assert_eq!(fresh.iter().map(|s| s.share).sum::<u64>(), left);
        }
        assert_timeline(&again, &bots, &zone, later);
    }

    #[test]
    fn switching_on_mid_day_fits_around_the_other_bots() {
        let zone = FakeZone::utc();
        let mut placed = 0;
        let mut interleaved = 0;
        for seed in 0..150 {
            let mut bots = three_bots();
            bots[2].daily.enabled = false;
            let mut file = PlanFile::default();
            let before = plan(
                &mut file,
                &bots,
                &[],
                at(&zone, 2026, 12, 7, 8, 0),
                &zone,
                seed,
            );
            assert!(before.sessions.iter().all(|s| s.bot != "gamma"));
            assert_eq!(
                before.bot("gamma").and_then(|b| b.skip),
                Some(Reason::Disabled)
            );
            // 17:00: sessions so far have started; gamma is switched on.
            let now = at(&zone, 2026, 12, 7, 17, 0);
            for s in file.days[0].sessions.iter_mut() {
                if s.start_ms <= now {
                    s.started_ms = Some(s.start_ms);
                }
            }
            let fixed: Vec<Session> = file.days[0].sessions.clone();
            bots[2].daily.enabled = true;
            let day = plan(&mut file, &bots, &[], now, &zone, seed + 1000);
            let kept: Vec<Session> = day
                .sessions
                .iter()
                .filter(|s| s.bot != "gamma")
                .cloned()
                .collect();
            assert_eq!(kept, fixed, "seed {seed}: other bots are not re-rolled");
            assert_timeline(&day, &bots, &zone, now);
            let seq: Vec<&Session> = live(&day);
            for (i, p) in seq.windows(2).enumerate() {
                if p[0].bot == "gamma" && p[1].bot == "gamma" {
                    assert!(
                        seq[i + 1..]
                            .iter()
                            .all(|s| s.bot == "gamma" || !s.pending()),
                        "seed {seed}: gamma twice in a row with others pending"
                    );
                }
            }
            let gamma = day.bot("gamma").expect("gamma");
            let mine: Vec<&&Session> = seq.iter().filter(|s| s.bot == "gamma").collect();
            match gamma.skip {
                None => {
                    assert!(!mine.is_empty());
                    let t = gamma.target.expect("rolled");
                    assert_eq!(mine.iter().map(|s| s.share).sum::<u64>(), t);
                }
                Some(r) => {
                    assert_eq!(r, Reason::NoTimeLeft);
                    // Genuinely no room: every minute left is too close to a session.
                    let end = at(&zone, 2026, 12, 7, 21, 0);
                    let free = (now..end).step_by(60_000).find(|&t| {
                        seq.iter().all(|s| {
                            (t - s.start_ms).abs() >= day.gap_ms(&s.bot).max(20 * MINUTE_MS)
                        })
                    });
                    assert_eq!(free, None, "seed {seed}: gamma had room");
                }
            }
            if !mine.is_empty() {
                placed += 1;
            }
            let last_other = seq
                .iter()
                .filter(|s| s.bot != "gamma")
                .map(|s| s.start_ms)
                .max();
            if mine
                .iter()
                .any(|s| last_other.is_some_and(|t| s.start_ms < t))
            {
                interleaved += 1;
            }
        }
        assert!(placed > 100, "gamma fits in most runs ({placed}/150)");
        assert!(
            interleaved > 50,
            "gamma goes between others ({interleaved}/150)"
        );
    }

    #[test]
    fn switching_on_too_late_starts_tomorrow() {
        let zone = FakeZone::utc();
        let mut bots = vec![
            dbot("alpha", &["16:00-21:00"], sched([10, 10], [3, 3], 20)),
            dbot("early", &["16:00-18:00"], sched([5, 5], [2, 2], 20)),
        ];
        bots[1].daily.enabled = false;
        let mut file = PlanFile::default();
        plan(
            &mut file,
            &bots,
            &[],
            at(&zone, 2026, 12, 7, 8, 0),
            &zone,
            3,
        );
        bots[1].daily.enabled = true;
        let day = plan(
            &mut file,
            &bots,
            &[],
            at(&zone, 2026, 12, 7, 18, 30),
            &zone,
            4,
        );
        assert!(day.sessions.iter().all(|s| s.bot == "alpha"));
        assert_eq!(
            day.bot("early").and_then(|b| b.skip),
            Some(Reason::NoTimeLeft)
        );
        // It stays off for today even when refreshed again...
        let day = plan(
            &mut file,
            &bots,
            &[],
            at(&zone, 2026, 12, 7, 19, 0),
            &zone,
            5,
        );
        assert!(day.sessions.iter().all(|s| s.bot == "alpha"));
        // ...and is planned normally tomorrow.
        let day = plan(
            &mut file,
            &bots,
            &[],
            at(&zone, 2026, 12, 8, 8, 0),
            &zone,
            6,
        );
        assert_eq!(day.sessions.iter().filter(|s| s.bot == "early").count(), 2);
    }

    #[test]
    fn a_restart_reloads_the_plan_and_rest_days_without_re_rolling() {
        let zone = FakeZone::utc();
        let t = TempDir::new("daily");
        let path = plan_path(t.path());
        assert_eq!(load(&path).expect("missing is empty"), PlanFile::default());

        let mut bots = three_bots();
        bots[0].daily.rest_days_per_week = RangeSpec { min: 1, max: 2 };
        let now = at(&zone, 2026, 12, 7, 8, 0);
        let mut file = PlanFile::default();
        // A stale day and a stale week from last time are pruned.
        file.days.push(DayPlan {
            device: DEV.into(),
            date: "2026-12-06".into(),
            bots: Vec::new(),
            sessions: Vec::new(),
            next_id: 1,
        });
        file.rest.push(RestWeek {
            device: DEV.into(),
            bot: "alpha".into(),
            iso_year: 2026,
            iso_week: 49,
            days: vec![Weekday::Mon],
        });
        refresh(&mut file, DEV, &bots, &[], now, &zone, &mut Rng::new(1)).expect("refresh");
        assert_eq!(file.days.len(), 1);
        assert!(file.rest.iter().all(|r| r.iso_week == 50));
        save(&path, &file).expect("save");
        assert!(!t.path().join("daily_plan.json.tmp").exists());

        // "Restart": a new process with a different seed, a bit later the same day.
        let mut reloaded = load(&path).expect("load");
        assert_eq!(reloaded.version, PLAN_VERSION);
        reloaded.version = file.version;
        assert_eq!(reloaded, file);
        let later = now + HOUR;
        refresh(
            &mut reloaded,
            DEV,
            &bots,
            &[],
            later,
            &zone,
            &mut Rng::new(777),
        )
        .expect("refresh");
        assert_eq!(reloaded.days, file.days, "no re-roll");
        assert_eq!(reloaded.rest, file.rest, "no re-roll");
        // A second phone gets its own plan next to the first one.
        refresh(
            &mut reloaded,
            "phone-2",
            &bots,
            &[],
            later,
            &zone,
            &mut Rng::new(5),
        )
        .expect("refresh");
        assert_eq!(reloaded.days.len(), 2);
        assert_eq!(
            reloaded.today(DEV, later, &zone),
            file.today(DEV, now, &zone)
        );

        std::fs::write(&path, b"{not json").expect("write");
        assert!(
            load(&path).is_err(),
            "a corrupt plan is reported, not replaced"
        );
    }

    #[test]
    fn dst_spring_forward_day() {
        let zone = FakeZone::eastern_2026();
        // 01:00 EST is 06:00Z; 04:00 EDT is 08:00Z: two real hours.
        let bots = vec![dbot("alpha", &["01:00-04:00"], sched([12, 12], [4, 4], 20))];
        let now = at(&zone, 2026, 3, 8, 0, 0);
        assert_eq!(now, utc_ms(2026, 3, 8, 5, 0));
        assert_eq!(
            resolve(&zone, naive(2026, 3, 8, 2, 30)),
            Some(utc_ms(2026, 3, 8, 7, 0))
        );
        for seed in 0..100 {
            let day = plan(&mut PlanFile::default(), &bots, &[], now, &zone, seed);
            assert_eq!(day.sessions.len(), 4);
            for s in &day.sessions {
                assert!((utc_ms(2026, 3, 8, 6, 0)..utc_ms(2026, 3, 8, 8, 0)).contains(&s.start_ms));
                assert_eq!(s.window_end_ms, utc_ms(2026, 3, 8, 8, 0));
                let local = zone.local(s.start_ms).expect("local").time();
                assert!(
                    local < NaiveTime::from_hms_opt(2, 0, 0).expect("t")
                        || local >= NaiveTime::from_hms_opt(3, 0, 0).expect("t")
                );
            }
            assert_timeline(&day, &bots, &zone, now);
        }
        // A window starting inside the gap opens at 03:00 EDT (07:00Z).
        let bots = vec![dbot("alpha", &["02:30-05:00"], sched([6, 6], [3, 3], 20))];
        let day = plan(&mut PlanFile::default(), &bots, &[], now, &zone, 1);
        assert!(day
            .sessions
            .iter()
            .all(|s| s.start_ms >= utc_ms(2026, 3, 8, 7, 0)));
        assert!(day
            .sessions
            .iter()
            .all(|s| s.start_ms < utc_ms(2026, 3, 8, 9, 0)));
        // A window wholly inside the gap does not exist that day.
        let bots = vec![dbot("alpha", &["02:10-02:50"], sched([6, 6], [3, 3], 20))];
        let day = plan(&mut PlanFile::default(), &bots, &[], now, &zone, 1);
        assert!(day.sessions.is_empty());
        assert_eq!(
            day.bot("alpha").and_then(|b| b.skip),
            Some(Reason::NoTimeLeft)
        );
    }

    #[test]
    fn dst_fall_back_day() {
        let zone = FakeZone::eastern_2026();
        // 00:30 EDT is 04:30Z; 03:00 EST is 08:00Z: three and a half real hours.
        let bots = vec![
            dbot("alpha", &["00:30-03:00"], sched([10, 10], [5, 5], 20)),
            dbot("beta", &["00:30-03:00"], sched([10, 10], [5, 5], 20)),
        ];
        let now = at(&zone, 2026, 11, 1, 0, 0);
        assert_eq!(
            resolve(&zone, naive(2026, 11, 1, 1, 30)),
            Some(utc_ms(2026, 11, 1, 5, 30))
        );
        for seed in 0..100 {
            let day = plan(&mut PlanFile::default(), &bots, &[], now, &zone, seed);
            assert_eq!(
                day.sessions.len(),
                10,
                "seed {seed}: 210 real minutes fit 10"
            );
            for s in &day.sessions {
                assert!(
                    (utc_ms(2026, 11, 1, 4, 30)..utc_ms(2026, 11, 1, 8, 0)).contains(&s.start_ms)
                );
            }
            assert_timeline(&day, &bots, &zone, now);
            assert_mixed(&day);
        }
        // The repeated hour counts once on the wall clock but twice in real time.
        let bots = vec![dbot("alpha", &["01:00-02:00"], sched([6, 6], [6, 6], 20))];
        let day = plan(&mut PlanFile::default(), &bots, &[], now, &zone, 2);
        assert_eq!(
            day.sessions.len(),
            6,
            "two real hours hold six 20-minute gaps"
        );
        assert!(day
            .sessions
            .iter()
            .all(|s| s.window_end_ms == utc_ms(2026, 11, 1, 7, 0)));
        assert_timeline(&day, &bots, &zone, now);
    }

    #[test]
    fn daily_bots_come_from_config() {
        let cfg = crate::config::Config::parse(
            r#"{"bots":[{"name":"a","repo":"o/a","schedule":{"windows":["16:00-21:00"],
                "daily":{"levels":[5,9],"sessions":2}}},{"name":"b","repo":"o/b"}]}"#,
        )
        .expect("cfg");
        let a = DailyBot::from_config(&cfg.bots[0]).expect("daily");
        assert_eq!(a.windows.len(), 1);
        assert_eq!(a.daily.levels, RangeSpec { min: 5, max: 9 });
        assert_eq!(a.gap_ms(), 20 * MINUTE_MS);
        assert!(DailyBot::from_config(&cfg.bots[1]).is_none());
    }

    fn one_day(sessions: Vec<Session>) -> PlanFile {
        PlanFile {
            version: PLAN_VERSION,
            days: vec![DayPlan {
                device: DEV.into(),
                date: "2026-12-07".into(),
                bots: vec![BotDay {
                    bot: "a".into(),
                    target: Some(6),
                    min_gap_minutes: 20,
                    skip: None,
                }],
                next_id: sessions.len() as u32 + 1,
                sessions,
            }],
            rest: Vec::new(),
        }
    }

    fn sess(id: u32, start: i64, end: i64, share: u64) -> Session {
        Session {
            id,
            bot: "a".into(),
            start_ms: start,
            start_local: String::new(),
            window_end_ms: end,
            share,
            started_ms: None,
            dropped: None,
            note: None,
        }
    }

    #[test]
    fn in_use_delays_are_10_to_15_minutes_and_deterministic() {
        let mut rng = Rng::new(42);
        let delays: Vec<i64> = (0..500).map(|_| in_use_delay(&mut rng)).collect();
        assert!(delays
            .iter()
            .all(|&d| (10 * MINUTE_MS..=15 * MINUTE_MS).contains(&d)));
        assert!(delays.iter().any(|&d| d < 11 * MINUTE_MS));
        assert!(delays.iter().any(|&d| d > 14 * MINUTE_MS));
        let mut again = Rng::new(42);
        assert_eq!(in_use_delay(&mut again), delays[0]);
    }

    #[test]
    fn pre_check_notes_deferrals_and_device_locked() {
        let z = FakeZone::utc();
        let now = utc_ms(2026, 12, 7, 17, 0);
        let end = utc_ms(2026, 12, 7, 21, 0);
        let mut plan = one_day(vec![
            sess(1, now - MINUTE_MS, end, 3),
            sess(2, now + HOUR, end, 3),
        ]);

        // Low battery: a note, still pending, saved and loaded again.
        assert!(plan.note_skip(DEV, 1, now, &z, Reason::LowBattery, "battery 12%"));
        assert!(plan.note_skip(DEV, 1, now + 1, &z, Reason::LowBattery, "battery 11%"));
        let s1 = &plan.days[0].sessions[0];
        assert!(s1.pending());
        let note = s1.note.clone().expect("note");
        assert_eq!(
            (note.reason, note.at_ms, note.count, note.detail.as_str()),
            (Reason::LowBattery, now + 1, 2, "battery 11%")
        );
        let t = TempDir::new("daily-notes");
        let path = plan_path(t.path());
        save(&path, &plan).expect("save");
        assert_eq!(load(&path).expect("load"), plan);
        let json = std::fs::read_to_string(&path).expect("read");
        assert!(json.contains("\"low_battery\""), "{json}");
        assert!(
            !json.contains("\"note\": null"),
            "sessions without a note keep the 7b format"
        );

        // In use: moved later (and re-sorted past session 2), note replaced.
        let moved = plan.defer_in_use(DEV, 1, now, 2 * HOUR, &z, "com.whatsapp in front");
        assert_eq!(moved, Deferral::Moved(now + 2 * HOUR));
        let day = &plan.days[0];
        assert_eq!(
            day.sessions.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![2, 1]
        );
        let s1 = &day.sessions[1];
        assert!(s1.pending());
        assert_eq!(s1.start_local, "2026-12-07 19:00:00");
        assert_eq!(
            s1.note.as_ref().map(|n| (n.reason, n.count)),
            Some((Reason::InUse, 3))
        );
        // Before its new start it is not due; at it, it is.
        let progress = BTreeMap::new();
        assert!(due_all(day, &progress, now + HOUR - 1).is_empty());
        assert_eq!(
            due_all(day, &progress, now + 2 * HOUR)
                .iter()
                .map(|d| d.id)
                .collect::<Vec<_>>(),
            vec![2, 1]
        );

        // Not enough window left: dropped as in_use; its share carries to a later session.
        let late = end - 5 * MINUTE_MS;
        assert_eq!(
            plan.defer_in_use(DEV, 2, late, 10 * MINUTE_MS, &z, "x"),
            Deferral::Dropped
        );
        assert_eq!(plan.days[0].sessions[0].dropped, Some(Reason::InUse));
        assert_eq!(
            plan.defer_in_use(DEV, 2, late, 10 * MINUTE_MS, &z, "x"),
            Deferral::NotFound,
            "only pending sessions"
        );
        let day = &plan.days[0];
        let s1 = day.sessions.iter().find(|s| s.id == 1).expect("s1");
        assert_eq!(
            session_levels(day, s1, 0),
            6,
            "3 + 3 carried from the in_use drop"
        );

        // Device locked: only a started session, found by its start date.
        assert!(!plan.mark_device_locked(DEV, 1, now, now, &z));
        assert!(plan.mark_started(DEV, 1, now + 2 * HOUR, &z));
        assert!(plan.mark_device_locked(DEV, 1, now + 2 * HOUR, now + 2 * HOUR + 5, &z));
        let s1 = plan.days[0]
            .sessions
            .iter()
            .find(|s| s.id == 1)
            .expect("s1");
        assert_eq!(s1.dropped, Some(Reason::DeviceLocked));
        assert!(s1.started_ms.is_some());
        assert_eq!(
            s1.note.as_ref().map(|n| n.reason.as_str()),
            Some("device_locked")
        );
        assert!(!plan.note_skip(DEV, 1, now, &z, Reason::LowBattery, "x"));
        assert!(!plan.note_skip("other", 1, now, &z, Reason::LowBattery, "x"));
    }

    #[test]
    fn device_locked_sessions_survive_refresh_and_carry_levels() {
        let z = FakeZone::utc();
        let now = utc_ms(2026, 12, 7, 17, 0);
        let end = utc_ms(2026, 12, 7, 21, 0);
        let mut plan = one_day(vec![
            sess(1, now - MINUTE_MS, end, 2),
            sess(2, now + HOUR, end, 4),
        ]);
        assert!(plan.mark_started(DEV, 1, now, &z));
        assert!(plan.mark_device_locked(DEV, 1, now, now, &z));
        let b = dbot("a", &["16:00-21:00"], sched([6, 6], [2, 2], 20));
        let mut rng = Rng::new(1);
        refresh(&mut plan, DEV, &[b], &[], now + 1, &z, &mut rng).expect("refresh");
        let day = &plan.days[0];
        assert_eq!(day.sessions.len(), 2, "not re-planned: {day:?}");
        assert_eq!(day.sessions[0].dropped, Some(Reason::DeviceLocked));
        assert_eq!(session_levels(day, &day.sessions[1], 0), 6);
    }
}

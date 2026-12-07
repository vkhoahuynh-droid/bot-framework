//! When runs start: `run-once` (one pass now) and `daemon` (release polling plus schedules).
//! At most one bot runs per device, and at most `max_parallel_devices` devices at a time.

use crate::collect::RunRecord;
use crate::config::{Schedule, Window};
use crate::log;
use crate::manager::{Manager, Prepared};
use chrono::{Duration as ChronoDuration, NaiveDateTime};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Without `every_minutes` or windows, a bot restarts this long after its last run ended.
pub const CONTINUOUS_COOLDOWN_SECS: i64 = 60;
/// After a skipped (gated) start, wait this long before checking that device and bot again.
pub const SKIP_RETRY: Duration = Duration::from_secs(300);
const DISCOVER_EVERY: Duration = Duration::from_secs(30);

/// Start of the window containing `now`, if any (windows may cross midnight).
pub fn window_start(windows: &[Window], now: NaiveDateTime) -> Option<NaiveDateTime> {
    let t = now.time();
    let today = now.date();
    windows.iter().find_map(|w| {
        if w.start < w.end {
            (t >= w.start && t < w.end).then(|| today.and_time(w.start))
        } else if t >= w.start {
            Some(today.and_time(w.start))
        } else if t < w.end {
            today.pred_opt().map(|d| d.and_time(w.start))
        } else {
            None
        }
    })
}

/// Whether a (device, bot) pair should start now. The caller guarantees it is not running.
///
/// - Windows: only inside one. With `every_minutes`, at most once per interval from the last
///   start. Windows without an interval: once per window.
/// - Neither: continuous, restarting `CONTINUOUS_COOLDOWN_SECS` after the last run ended.
pub fn is_due(
    schedule: &Schedule,
    windows: &[Window],
    now: NaiveDateTime,
    last_start: Option<NaiveDateTime>,
    last_end: Option<NaiveDateTime>,
) -> bool {
    let in_window = if windows.is_empty() {
        None
    } else {
        match window_start(windows, now) {
            Some(start) => Some(start),
            None => return false,
        }
    };
    if let Some(minutes) = schedule.every_minutes {
        let gap = ChronoDuration::minutes(minutes as i64);
        return last_start.is_none_or(|s| now - s >= gap);
    }
    if let Some(start) = in_window {
        return last_start.is_none_or(|s| s < start);
    }
    match (last_start, last_end) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(_), Some(end)) => now - end >= ChronoDuration::seconds(CONTINUOUS_COOLDOWN_SECS),
    }
}

/// Runs groups of work in parallel, one worker per group at a time, at most `max_parallel`
/// groups at once. Items inside a group run in order (a group is one device).
pub fn run_parallel<T, R, F>(groups: Vec<(String, Vec<T>)>, max_parallel: usize, f: F) -> Vec<R>
where
    T: Send,
    R: Send,
    F: Fn(&str, T) -> R + Sync,
{
    let workers = max_parallel.max(1).min(groups.len());
    let queue = Mutex::new(groups.into_iter().collect::<VecDeque<_>>());
    let results = Mutex::new(Vec::new());
    thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let next = queue.lock().ok().and_then(|mut q| q.pop_front());
                let Some((key, items)) = next else { break };
                for item in items {
                    let r = f(&key, item);
                    if let Ok(mut res) = results.lock() {
                        res.push(r);
                    }
                }
            });
        }
    });
    results.into_inner().unwrap_or_default()
}

#[derive(Debug)]
pub enum PassResult {
    Ran(Box<RunRecord>),
    Skipped {
        device: String,
        bot: String,
        reason: String,
    },
    Failed {
        device: String,
        bot: String,
        error: String,
    },
}

/// One pass now: every eligible device runs its eligible bots in turn, devices in parallel.
pub fn run_once(
    mgr: &Manager,
    bot: Option<&str>,
    device: Option<&str>,
    cancel: &Arc<AtomicBool>,
) -> Result<Vec<PassResult>, String> {
    let found = mgr.discover()?;
    let mut targets = mgr.targets(&found);
    if let Some(d) = device {
        if !targets.iter().any(|t| t == d) {
            let state = found
                .iter()
                .find(|e| e.serial == d)
                .map(|e| e.state.clone())
                .unwrap_or_else(|| "not connected".into());
            return Err(format!("device {d} is not available ({state})"));
        }
        targets.retain(|t| t == d);
    }
    if targets.is_empty() {
        return Err("no online devices to run on".into());
    }
    let groups = targets.into_iter().map(|t| (t, vec![()])).collect();
    let nested = run_parallel(groups, mgr.cfg.max_parallel_devices, |serial, ()| {
        let bots = mgr.bots_for(serial, bot);
        let mut out = Vec::new();
        for p in mgr.prepare(serial, &bots) {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            out.push(match p {
                Prepared::Skip { bot, reason } => {
                    log!("run", "skip {bot} on {serial}: {reason}");
                    PassResult::Skipped {
                        device: serial.into(),
                        bot,
                        reason,
                    }
                }
                Prepared::Run(run) => match mgr.execute(&run, cancel) {
                    Ok(rec) => PassResult::Ran(Box::new(rec)),
                    Err(error) => PassResult::Failed {
                        device: serial.into(),
                        bot: run.bot.clone(),
                        error,
                    },
                },
            });
        }
        out
    });
    Ok(nested.into_iter().flatten().collect())
}

#[derive(Default)]
struct PairState {
    last_start: Option<NaiveDateTime>,
    last_end: Option<NaiveDateTime>,
    retry_after: Option<Instant>,
}

/// Polls releases every `poll_interval_secs` and starts due runs until `stop` is set. On stop,
/// running bots are cancelled (their process trees are killed) and recorded as `cancelled`.
pub fn daemon(mgr: &Manager, stop: &Arc<AtomicBool>, tick: Duration) {
    let cancel = Arc::new(AtomicBool::new(false));
    let poll = Duration::from_secs(mgr.cfg.poll_interval_secs);
    let mut next_poll = Instant::now();
    let mut next_discover = Instant::now();
    let mut targets: Vec<String> = Vec::new();
    let mut busy: HashSet<String> = HashSet::new();
    let mut pairs: HashMap<(String, String), PairState> = HashMap::new();
    let (done_tx, done_rx) = mpsc::channel::<(String, String)>();
    log!(
        "daemon",
        "started (poll every {}s, up to {} devices)",
        poll.as_secs(),
        mgr.cfg.max_parallel_devices
    );

    let reporting = AtomicBool::new(false);
    thread::scope(|s| {
        while !stop.load(Ordering::SeqCst) {
            let now_local = chrono::Local::now().naive_local();
            let mut report_due = false;
            while let Ok((serial, bot)) = done_rx.try_recv() {
                busy.remove(&serial);
                pairs.entry((serial, bot)).or_default().last_end = Some(now_local);
                report_due = true;
            }
            if Instant::now() >= next_poll {
                mgr.sync(None);
                next_poll = Instant::now() + poll;
                report_due = true; // also retries reports that failed earlier
            }
            // Fix-loop reports go to GitHub off the scheduling thread, one pass at a time.
            if report_due && mgr.cfg.fix_loop.enabled && !reporting.swap(true, Ordering::SeqCst) {
                let reporting = &reporting;
                s.spawn(move || {
                    if let Err(e) = crate::triage::report_pending(mgr, false) {
                        log!("triage", "report pass failed: {e}");
                    }
                    reporting.store(false, Ordering::SeqCst);
                });
            }
            if Instant::now() >= next_discover {
                match mgr.discover() {
                    Ok(found) => targets = mgr.targets(&found),
                    Err(e) => log!("daemon", "device discovery failed: {e}"),
                }
                next_discover = Instant::now() + DISCOVER_EVERY;
            }
            for serial in &targets {
                if busy.contains(serial) || busy.len() >= mgr.cfg.max_parallel_devices {
                    continue;
                }
                for bot in mgr.bots_for(serial, None) {
                    let key = (serial.clone(), bot.name.clone());
                    let st = pairs.entry(key.clone()).or_default();
                    if st.retry_after.is_some_and(|t| Instant::now() < t) {
                        continue;
                    }
                    let windows = bot.schedule.parsed().unwrap_or_default();
                    if !is_due(
                        &bot.schedule,
                        &windows,
                        now_local,
                        st.last_start,
                        st.last_end,
                    ) {
                        continue;
                    }
                    let run = match mgr.prepare(serial, &[bot]).pop() {
                        Some(Prepared::Run(run)) => run,
                        Some(Prepared::Skip { reason, .. }) => {
                            log!("daemon", "skip {} on {serial}: {reason}", bot.name);
                            st.retry_after = Some(Instant::now() + SKIP_RETRY);
                            continue;
                        }
                        None => continue,
                    };
                    st.last_start = Some(now_local);
                    st.last_end = None;
                    busy.insert(serial.clone());
                    let tx = done_tx.clone();
                    let cancel = &cancel;
                    s.spawn(move || {
                        if let Err(e) = mgr.execute(&run, cancel) {
                            log!("daemon", "{} on {}: {e}", run.bot, run.serial);
                        }
                        let _ = tx.send((run.serial.clone(), run.bot.clone()));
                    });
                    break; // one bot per device at a time
                }
            }
            let until = Instant::now() + tick;
            while Instant::now() < until && !stop.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(50));
            }
        }
        log!(
            "daemon",
            "stopping: cancelling {} running bot(s)",
            busy.len()
        );
        cancel.store(true, Ordering::SeqCst);
    });
    log!("daemon", "stopped");
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(h: u32, m: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, 6)
            .and_then(|d| d.and_hms_opt(h, m, 0))
            .expect("time")
    }

    fn sched(every: Option<u64>, windows: &[&str]) -> (Schedule, Vec<Window>) {
        let s = Schedule {
            every_minutes: every,
            windows: windows.iter().map(|w| w.to_string()).collect(),
        };
        let w = s.parsed().expect("windows");
        (s, w)
    }

    #[test]
    fn continuous_schedule() {
        let (s, w) = sched(None, &[]);
        assert!(is_due(&s, &w, at(10, 0), None, None));
        assert!(
            !is_due(&s, &w, at(10, 0), Some(at(9, 0)), None),
            "still running"
        );
        assert!(!is_due(&s, &w, at(10, 0), Some(at(9, 0)), Some(at(10, 0))));
        assert!(
            is_due(&s, &w, at(10, 0), Some(at(9, 0)), Some(at(9, 59))),
            "cooldown is 60s"
        );
    }

    #[test]
    fn interval_schedule() {
        let (s, w) = sched(Some(90), &[]);
        assert!(is_due(&s, &w, at(10, 0), None, None));
        assert!(!is_due(&s, &w, at(10, 0), Some(at(9, 0)), Some(at(9, 10))));
        assert!(is_due(&s, &w, at(10, 30), Some(at(9, 0)), Some(at(9, 10))));
    }

    #[test]
    fn window_schedules() {
        let (s, w) = sched(None, &["08:00-12:00", "22:00-02:00"]);
        assert!(!is_due(&s, &w, at(7, 59), None, None));
        assert!(is_due(&s, &w, at(8, 0), None, None));
        assert!(!is_due(&s, &w, at(12, 0), None, None), "end is exclusive");
        // Once per window: a run that started this window blocks, yesterday's does not.
        assert!(!is_due(&s, &w, at(11, 0), Some(at(9, 0)), Some(at(9, 30))));
        assert!(is_due(&s, &w, at(11, 0), Some(at(7, 0)), Some(at(7, 30))));
        // Cross-midnight window: 01:00 belongs to the window that started yesterday 22:00.
        assert!(is_due(
            &s,
            &w,
            at(1, 0),
            Some(at(0, 0) - ChronoDuration::hours(3)),
            Some(at(0, 0))
        ));
        assert!(!is_due(
            &s,
            &w,
            at(1, 0),
            Some(at(0, 0) - ChronoDuration::hours(1)),
            None
        ));
        assert!(is_due(&s, &w, at(23, 0), None, None));

        let (s, w) = sched(Some(60), &["08:00-12:00"]);
        assert!(is_due(&s, &w, at(9, 0), Some(at(8, 0)), Some(at(8, 30))));
        assert!(!is_due(&s, &w, at(8, 59), Some(at(8, 0)), Some(at(8, 30))));
        assert!(!is_due(&s, &w, at(13, 0), Some(at(8, 0)), Some(at(8, 30))));
    }

    #[test]
    fn parallel_groups_overlap_but_a_group_never_does() {
        type Span = (String, Instant, Instant);
        let groups = vec![
            ("dev-a".to_string(), vec![1, 2]),
            ("dev-b".to_string(), vec![3, 4]),
            ("dev-c".to_string(), vec![5]),
        ];
        let active = Mutex::new(HashSet::<String>::new());
        let max_seen = Mutex::new(0usize);
        let spans: Vec<Span> = run_parallel(groups, 2, |key, _item: i32| {
            {
                let mut a = active.lock().expect("lock");
                assert!(a.insert(key.to_string()), "{key} scheduled twice at once");
                let mut m = max_seen.lock().expect("lock");
                *m = (*m).max(a.len());
            }
            let start = Instant::now();
            thread::sleep(Duration::from_millis(150));
            active.lock().expect("lock").remove(key);
            (key.to_string(), start, Instant::now())
        });
        assert_eq!(spans.len(), 5);
        assert_eq!(
            *max_seen.lock().expect("lock"),
            2,
            "bounded by max_parallel"
        );
        let overlap = |a: &Span, b: &Span| a.1 < b.2 && b.1 < a.2;
        let same: Vec<&Span> = spans.iter().filter(|s| s.0 == "dev-a").collect();
        assert!(
            !overlap(same[0], same[1]),
            "one device runs one bot at a time"
        );
        assert!(
            spans
                .iter()
                .any(|a| spans.iter().any(|b| a.0 != b.0 && overlap(a, b))),
            "different devices run concurrently"
        );

        let serial = run_parallel(
            vec![("x".to_string(), vec![1]), ("y".to_string(), vec![2])],
            1,
            |k, _: i32| k.to_string(),
        );
        assert_eq!(serial.len(), 2);
        let empty: Vec<i32> = run_parallel(Vec::<(String, Vec<i32>)>::new(), 4, |_, i: i32| i);
        assert!(empty.is_empty());
    }
}

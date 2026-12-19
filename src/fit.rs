//! How many full 5-hour windows the week still holds, and whether the week is going faster or
//! slower than usual, measured from the account's own readings.
//!
//! No provider says what share of the weekly limit one full 5-hour window costs. Between two
//! readings of the same 5-hour window and the same week, both bars fall for the same use, so the
//! weekly bar's fall over the 5-hour bar's fall is that share. Summed over a run of readings with
//! no reset in between, each sum telescopes to its first reading less its last: a bar sent in
//! whole percents carries its rounding error only at a run's two ends, however many readings lie
//! between. The figure shows only once the summed falls are large enough for that error, and for
//! the spread of ordinary use, to stay small (`MIN_FALL`, `MAX_SE`).
//!
//! Only readings the app takes anyway are used, and what is kept (sums and the last reading of
//! each account, in `<local data>/agent-usage/windows-fit.json`) never leaves the machine. It is
//! kept under an opaque key made from the account's own id as the vendor gives it (`opaque`),
//! never under a name or label; a reading that does not say whose account it is, is not learnt
//! from and shows nothing, since another account may have been signed in at the same place.

use crate::model::{Group, Period, Provider, Window};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

/// What a weekly bar knows about the 5-hour windows it still holds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    /// Full 5-hour windows the weekly bar's level holds at this share, before rounding down and
    /// before the time left in the week caps it (`left_at`). `None` while a moved week is still
    /// too new to tell its own share well.
    pub left: Option<f32>,
    /// Share of the week one full 5-hour window takes.
    pub share: f32,
    /// Said for the rest of the week in which this account's share moved clearly away from its
    /// own history, with the share it had before.
    pub shift: Option<(Shift, f32)>,
}

impl Fit {
    /// Full 5-hour windows left at `now`, never more than the hours before the weekly reset at
    /// `resets_at` allow.
    /// Applied at the time it is shown, not when the bar was read, so the cap keeps falling
    /// between reads (and after a failed one). Nothing once the week has renewed: the reading
    /// no longer tells it.
    pub fn left_at(&self, resets_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<f32> {
        let left = self.left?;
        let Some(end) = resets_at else {
            return Some(left);
        };
        if end <= now {
            return None;
        }
        let hours = (end - now).num_seconds() as f32 / 3600.0;
        Some(left.min(hours / 5.0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shift {
    Faster,
    Slower,
}

/// An opaque, stable id for an account from what identifies it to its vendor (an account id or
/// a key): one way, so neither the id nor a name is ever kept.
pub fn opaque(raw: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("agent-usage/windows-fit\u{1f}{raw}").as_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `k` is a key `opaque` made (files written before keys were opaque used names).
fn is_opaque(k: &str) -> bool {
    k.len() == 32 && k.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Learn from a fresh reading and mark each weekly bar with the windows it holds.
pub fn observe(
    provider: Provider,
    id: Option<&str>,
    plan: Option<&str>,
    groups: &mut [Group],
    at: DateTime<Utc>,
) {
    // Tests run real fetches; they must never touch the user's own file.
    if cfg!(test) {
        return;
    }
    if let Some(dir) = dirs::data_local_dir().map(|d| d.join("agent-usage")) {
        observe_in(&dir, provider, id, plan, groups, at);
    }
}

/// `observe`, keeping what is learnt in `dir`.
fn observe_in(
    dir: &Path,
    provider: Provider,
    id: Option<&str>,
    plan: Option<&str>,
    groups: &mut [Group],
    at: DateTime<Utc>,
) {
    let Some(id) = id else {
        // Whose account this is cannot be told: what was learnt from another one must not show.
        for g in groups.iter_mut() {
            for w in &mut g.windows {
                w.fit = None;
            }
        }
        return;
    };
    // Fetches finish on their own threads, and the window and the background copy may both be
    // here: one writer at a time.
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let Ok(_file_lock) = crate::usagelog::FileLock::take(&dir.join("windows-fit.lock")) else {
        return;
    };
    let mut state = load(dir);
    for g in groups.iter_mut() {
        let key = opaque(&format!("{}\u{1f}{id}\u{1f}{}", provider.name(), g.name));
        update(&mut state, &key, plan, std::slice::from_mut(g), at);
    }
    let _ = save(dir, &state);
}

/// The thresholds below were chosen from the simulation in `fit_sim.rs`, over 57,600 simulated
/// weeks for each of three kinds of use (a constant share, ordinary spread, harsh spread).
///
/// Before any share shows, the summed falls must reach a whole 5-hour window ...
const MIN_FALL: f64 = 1.0;
/// ... rest on at least this many runs (one run alone cannot show how much runs differ) ...
const MIN_RUNS: f64 = 5.0;
/// ... and leave a relative standard error no larger than this.
const MAX_SE: f64 = 0.04;
/// This week (with enough of its own, as above) is said to have moved only when its share differs from the usual one by at least this
/// much in log terms (a factor of 1.35) ...
const SHIFT: f64 = 0.3;
/// ... and by this many standard errors.
const SHIFT_Z: f64 = 4.0;
/// What an earlier week still weighs each time a new week starts.
const DECAY: f64 = 0.6;
/// A reset time that moves by less than this is the same reset (some vendors send "now + left").
const SLACK_SECS: i64 = 600;
/// While no earlier history is contradicted, this week's own readings must fall at least this
/// far (in 5-hour windows) before they can withhold the figure ...
const GUARD_FALL: f64 = 0.25;
/// ... and differ from the usual share by `SHIFT` and by this many standard errors.
const GUARD_Z: f64 = 2.0;
/// History with no use counted for this long is forgotten: the plan may have changed unseen.
const STALE_SECS: i64 = 28 * 24 * 3600;
const WEEK_SECS: i64 = 7 * 24 * 3600;
/// A bar at or above this is full: its reset time only slides with the clock until it is used.
const FULL: f32 = 0.995;
/// A bar below this is spent: use past it was refused, so its fall is cut short.
const EMPTY: f32 = 0.005;
/// A bar that rises by more than this has renewed, whatever its reset time says.
const RISE: f32 = 0.0015;
const FIVE_HOURS: u64 = 5 * 3600;

/// Summed falls of the two bars over runs of readings with no reset in between, with what it
/// takes to tell how far their ratio can be trusted. Earlier weeks enter with a weight `k`.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Sums {
    /// Fall of the 5-hour bar, in 5-hour windows.
    h: f64,
    /// Fall of the weekly bar, in weeks.
    w: f64,
    /// Runs, each counted with its weight `k`.
    n: f64,
    /// Runs, each counted with `k²`: each adds its two ends' rounding error.
    runs: f64,
    /// Sums of each run's falls squared and multiplied (times `k²`), for the spread of the
    /// ratio from one run to the next.
    hh: f64,
    ww: f64,
    hw: f64,
}

impl Sums {
    /// One run's falls, 5-hour and weekly.
    fn one((h, w): (f64, f64)) -> Sums {
        Sums {
            h,
            w,
            n: 1.0,
            runs: 1.0,
            hh: h * h,
            ww: w * w,
            hw: h * w,
        }
    }

    fn plus(self, o: Sums) -> Sums {
        Sums {
            h: self.h + o.h,
            w: self.w + o.w,
            n: self.n + o.n,
            runs: self.runs + o.runs,
            hh: self.hh + o.hh,
            ww: self.ww + o.ww,
            hw: self.hw + o.hw,
        }
    }

    fn less(self, o: Sums) -> Sums {
        Sums {
            h: self.h - o.h,
            w: self.w - o.w,
            n: self.n - o.n,
            runs: self.runs - o.runs,
            hh: self.hh - o.hh,
            ww: self.ww - o.ww,
            hw: self.hw - o.hw,
        }
    }

    fn scaled(self, k: f64) -> Sums {
        let k2 = k * k;
        Sums {
            h: self.h * k,
            w: self.w * k,
            n: self.n * k,
            runs: self.runs * k2,
            hh: self.hh * k2,
            ww: self.ww * k2,
            hw: self.hw * k2,
        }
    }

    /// How many runs of equal weight these sums are worth.
    fn n_eff(self) -> f64 {
        if self.runs > 0.0 {
            self.n * self.n / self.runs
        } else {
            0.0
        }
    }

    /// Relative standard error of the share `w / h`. Each run's weekly fall less the share
    /// times its 5-hour fall is what the share does not explain; their spread gives the
    /// variance of a ratio of sums. It is never taken below what rounding alone leaves: a run's
    /// sum is its first reading less its last, each off by a uniform error of one step `q`, so
    /// each run adds `q² / 6` to the variance of each sum.
    fn rel_se(self, q: f64) -> Option<f64> {
        if self.h <= 0.0 || self.w <= 0.0 {
            return None;
        }
        let r = self.w / self.h;
        let rounding = self.runs * q * q / 6.0 * (1.0 + r * r);
        let n = self.n_eff();
        let spread = if n > 1.0 {
            (self.ww - 2.0 * r * self.hw + r * r * self.hh).max(0.0) * n / (n - 1.0)
        } else {
            0.0
        };
        Some(rounding.max(spread).sqrt() / self.w)
    }

    /// Enough runs and enough use to judge from at all.
    fn enough(self) -> bool {
        self.h >= MIN_FALL && self.n_eff() >= MIN_RUNS && self.w > 0.0
    }

    /// The share of the week one full 5-hour window takes, if these sums tell it well enough.
    fn share(self, q: f64) -> Option<f64> {
        (self.enough() && self.rel_se(q)? <= MAX_SE).then(|| self.w / self.h)
    }
}

/// The two bars of one reading.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Point {
    at: i64,
    h: f32,
    h_end: Option<i64>,
    w: f32,
    w_end: Option<i64>,
}

/// What is kept for one group of one account.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Track {
    last: Option<Point>,
    /// A run is open: the last reading continues it.
    open: bool,
    /// The open run's falls so far, 5-hour and weekly.
    run: (f64, f64),
    /// A bar was read with finer steps than whole percents.
    fine: bool,
    /// This week's sums.
    week: Sums,
    /// Earlier weeks' sums, each week weighing `DECAY` times the one after it.
    past: Sums,
    plan: Option<String>,
    /// The last run with enough use to judge disagreed clearly with what was learnt before it:
    /// no figure stands until a run agrees again or the share is learnt anew.
    doubt: bool,
    /// Closed runs since the doubt began, each too short to judge alone. Once they tell the share
    /// by themselves, they take the place of everything learnt before (`relearn`).
    since: Sums,
    /// Said this week: the share moved clearly away from the earlier weeks', which it was.
    said: Option<(Shift, f32)>,
    /// The last reading is not linked to the next one: the pair was off, awaiting or missing in
    /// between, so a fall across the gap cannot be told from a reset.
    gap: bool,
    /// When a fall was last counted (seconds).
    seen: Option<i64>,
}

impl Track {
    /// One step of the bars, in their own units.
    fn q(&self) -> f64 {
        if self.fine { 0.001 } else { 0.01 }
    }

    fn learn(&mut self, p: Point, plan: Option<&str>) {
        if let Some(plan) = plan {
            if self.plan.as_deref().is_some_and(|old| old != plan) {
                // Another plan has other limits: what was learnt no longer holds.
                *self = Track::default();
            }
            self.plan = Some(plan.to_string());
        }
        let Some(prev) = self.last else {
            self.fine |= off_grid(p.h) || off_grid(p.w);
            self.last = Some(p);
            return;
        };
        // A repeat, or an older reading (the stored one at launch): nothing new.
        if p.at <= prev.at {
            return;
        }
        self.fine |= off_grid(p.h) || off_grid(p.w);
        self.last = Some(p);
        let gap = std::mem::take(&mut self.gap);
        if self.seen.is_some_and(|t| p.at - t > STALE_SECS) {
            self.forget();
        }
        if renewed(
            (prev.w, prev.w_end),
            (p.w, p.w_end),
            prev.at,
            p.at,
            WEEK_SECS,
        ) {
            self.new_week(weeks_between(&prev, &p));
            self.open = false;
            return;
        }
        if gap {
            // Only what was seen on both sides of an unobserved stretch can be linked.
            self.open = false;
            return;
        }
        if renewed(
            (prev.h, prev.h_end),
            (p.h, p.h_end),
            prev.at,
            p.at,
            FIVE_HOURS as i64,
        ) || p.h < EMPTY
            || p.w < EMPTY
        {
            self.open = false;
            return;
        }
        let (dh, dw) = (f64::from(prev.h - p.h), f64::from(prev.w - p.w));
        if dh == 0.0 && dw == 0.0 {
            return;
        }
        if !self.open {
            self.relearn();
            self.open = true;
            self.run = (0.0, 0.0);
            self.week.n += 1.0;
            self.week.runs += 1.0;
        }
        let (oh, ow) = self.run;
        let (rh, rw) = (oh + dh, ow + dw);
        self.week.h += dh;
        self.week.w += dw;
        self.week.hh += rh * rh - oh * oh;
        self.week.ww += rw * rw - ow * ow;
        self.week.hw += rh * rw - oh * ow;
        self.run = (rh, rw);
        self.seen = Some(p.at);
        self.check_run();
        self.check_shift();
    }

    /// `weeks` weeks have started since the last reading (more than one when the app was
    /// closed through them): each ages what was learnt, used or not.
    fn new_week(&mut self, weeks: i32) {
        let week = self.week.scaled(DECAY.powi(weeks - 1));
        self.past = if self.said.is_some() {
            // The share moved last week: the earlier weeks no longer tell this account's usual.
            week
        } else {
            self.past.scaled(DECAY.powi(weeks)).plus(week)
        };
        self.week = Sums::default();
        self.said = None;
    }

    /// Drop everything learnt, keeping only the last reading and how it is read.
    fn forget(&mut self) {
        self.week = Sums::default();
        self.past = Sums::default();
        self.said = None;
        self.doubt = false;
        self.since = Sums::default();
        self.open = false;
        self.seen = None;
    }

    /// This week's own readings already disagree clearly with the usual share: until they
    /// are enough to say so (`check_shift`), no figure from the old share stands.
    fn contradicted(&self) -> bool {
        let q = self.q();
        let (week, past) = (self.week, self.past);
        let Some(usual) = past.share(q) else {
            return false;
        };
        if week.h < GUARD_FALL {
            return false;
        }
        let (Some(a), Some(b)) = (week.rel_se(q), past.rel_se(q)) else {
            return false;
        };
        let d = (week.w / week.h / usual).ln().abs();
        d >= SHIFT && d >= GUARD_Z * a.hypot(b)
    }

    /// Weigh the open run against everything trusted before it, so a change in mid-week shows
    /// before the week's own sums move. One run is judged by how far single runs have differed.
    fn check_run(&mut self) {
        let q = self.q();
        let (h, w) = self.run;
        if h < GUARD_FALL || w <= 0.0 {
            return;
        }
        let run = Sums::one(self.run);
        let earlier = self.week.less(run);
        let usual = if self.said.is_some() {
            earlier
        } else {
            self.past.plus(earlier)
        };
        self.since = Sums::default();
        let (Some(share), Some(a), Some(b)) = (usual.share(q), run.rel_se(q), usual.rel_se(q))
        else {
            // Nothing trusted to disagree with: the figure is held back on its own.
            self.doubt = false;
            return;
        };
        let d = (w / h / share).ln().abs();
        self.doubt = d >= SHIFT && d >= GUARD_Z * a.hypot(b * usual.n_eff().sqrt());
    }

    /// In doubt, count the short run just closed. The doubt ends once the runs since it began
    /// meet by themselves what any figure must (`Sums::share`); the figure then rests on them
    /// alone, so no share from before the doubt can come back through short runs.
    fn relearn(&mut self) {
        if !self.doubt || self.run.0 >= GUARD_FALL {
            return;
        }
        self.since = self.since.plus(Sums::one(self.run));
        if self.since.share(self.q()).is_some() {
            self.week = std::mem::take(&mut self.since);
            self.past = Sums::default();
            self.doubt = false;
            // What was said compared the week with a share no longer kept.
            self.said = None;
        }
    }

    fn check_shift(&mut self) {
        if self.said.is_some() {
            return;
        }
        let q = self.q();
        // Both need enough behind them to judge from; the test below weighs how far each can
        // be trusted.
        if !self.week.enough() || !self.past.enough() {
            return;
        }
        let (now, usual) = (self.week.w / self.week.h, self.past.w / self.past.h);
        let (Some(se_now), Some(se_usual)) = (self.week.rel_se(q), self.past.rel_se(q)) else {
            return;
        };
        let d = (now / usual).ln();
        if d.abs() >= SHIFT && d.abs() >= SHIFT_Z * se_now.hypot(se_usual) {
            let shift = if d > 0.0 {
                Shift::Faster
            } else {
                Shift::Slower
            };
            self.said = Some((shift, usual as f32));
        }
    }

    /// The share of the week one full 5-hour window takes, if known well enough.
    fn share(&self) -> Option<f64> {
        let q = self.q();
        if self.doubt {
            None
        } else if self.said.is_some() {
            // Since the move, only this week tells the new share.
            self.week.share(q)
        } else if self.contradicted() {
            None
        } else {
            self.past.plus(self.week).share(q)
        }
    }

    fn fit(&self, week: &Window) -> Option<Fit> {
        if week.off || week.awaiting {
            return None;
        }
        let share = self.share().filter(|_| week.remaining >= EMPTY);
        let left = share.map(|share| (f64::from(week.remaining) / share) as f32);
        // Once the week has moved, its own share is said even before it can be trusted.
        let now = (self.week.h > 0.0).then(|| (self.week.w / self.week.h) as f32);
        match (left, self.said) {
            (None, None) => None,
            (_, said) => Some(Fit {
                left,
                share: share.map_or_else(|| now.unwrap_or(0.0), |s| s as f32),
                shift: said,
            }),
        }
    }
}

/// Whether a bar renewed between readings `a` (at `t0`) and `b` (at `t1`): it rose, its reset
/// time moved, or the reset it was waiting for has passed (the app was closed through it). With
/// no reset time, a gap longer than the window may hide one.
fn renewed(a: (f32, Option<i64>), b: (f32, Option<i64>), t0: i64, t1: i64, length: i64) -> bool {
    if b.0 > a.0 + RISE {
        return true;
    }
    // A full bar whose timer has not started: its reset time only slides with the clock, a
    // whole window ahead. A window started since then has not ended yet unless the gap is
    // longer than a window. A bar shown full only by rounding, whose timer runs, is read as
    // any other below.
    if a.0 >= FULL {
        if a.1.is_some_and(|x| x <= t1) {
            return true;
        }
        if a.1.is_none_or(|x| x - t0 >= length - SLACK_SECS) {
            return t1 - t0 > length;
        }
    }
    match (a.1, b.1) {
        (Some(x), _) if x <= t1 => true,
        (Some(x), Some(y)) => (x - y).abs() >= SLACK_SECS,
        _ => t1 - t0 > length,
    }
}

/// Weeks started between two readings across which the weekly bar renewed: by how far its
/// reset moved, or failing that by the time between them; at least one.
fn weeks_between(a: &Point, b: &Point) -> i32 {
    let by_reset = match (a.w_end, b.w_end) {
        (Some(x), Some(y)) if y - x > WEEK_SECS + SLACK_SECS => {
            Some(((y - x) as f64 / WEEK_SECS as f64).round())
        }
        _ => None,
    };
    let by_time = ((b.at - a.at) / WEEK_SECS) as f64;
    by_reset.unwrap_or(by_time).clamp(1.0, 520.0) as i32
}

/// A level that is not a whole percent.
fn off_grid(x: f32) -> bool {
    let c = f64::from(x) * 100.0;
    (c - c.round()).abs() > 0.02
}

/// The 5-hour bar and the weekly bar of a group, if it has both.
fn pair(g: &Group) -> Option<(usize, usize)> {
    let five = g
        .windows
        .iter()
        .position(|w| w.length.is_some_and(|d| d.as_secs() == FIVE_HOURS))?;
    let week = g.windows.iter().position(|w| w.period() == Period::Week)?;
    Some((five, week))
}

/// Learn from one reading of `groups` and mark their weekly bars.
fn update(
    state: &mut BTreeMap<String, Track>,
    key: &str,
    plan: Option<&str>,
    groups: &mut [Group],
    at: DateTime<Utc>,
) {
    for g in groups.iter_mut() {
        for w in &mut g.windows {
            w.fit = None;
        }
        let unobserved = pair(g).filter(|&(fi, wi)| {
            let (five, week) = (&g.windows[fi], &g.windows[wi]);
            !(five.off || week.off || five.awaiting || week.awaiting)
        });
        let Some((fi, wi)) = unobserved else {
            // Off, awaiting or missing: what happens meanwhile is not seen, so the next reading
            // starts afresh from itself.
            // (An older reading, such as the stored one at launch, breaks nothing.)
            if let Some(t) = state.get_mut(key)
                && t.last.is_none_or(|l| at.timestamp() >= l.at)
            {
                t.open = false;
                t.gap = true;
            }
            continue;
        };
        let (five, week) = (&g.windows[fi], &g.windows[wi]);
        let p = Point {
            at: at.timestamp(),
            h: five.remaining,
            h_end: five.resets_at.map(|t| t.timestamp()),
            w: week.remaining,
            w_end: week.resets_at.map(|t| t.timestamp()),
        };
        let track = state.entry(key.to_string()).or_default();
        track.learn(p, plan);
        let fit = track.fit(&g.windows[wi]);
        g.windows[wi].fit = fit;
    }
}

const FILE: &str = "windows-fit.json";

fn load(dir: &Path) -> BTreeMap<String, Track> {
    let mut state: BTreeMap<String, Track> = crate::providers::read_small(&dir.join(FILE))
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    // Entries kept under names by an earlier version are dropped, and gone from the next save.
    state.retain(|k, _| is_opaque(k));
    state
}

fn save(dir: &Path, state: &BTreeMap<String, Track>) -> std::io::Result<()> {
    let tmp = dir.join(format!("windows-fit.{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(state).unwrap_or_default())?;
    std::fs::rename(&tmp, dir.join(FILE))
}

#[cfg(test)]
#[path = "fit_sim.rs"]
mod sim;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as D;

    /// A fake account on a fake clock: true levels, rounded to whole percents when read.
    struct Acc {
        t: DateTime<Utc>,
        h: f64,
        w: f64,
        h_end: Option<DateTime<Utc>>,
        w_end: DateTime<Utc>,
        /// True share of the week one full 5-hour window takes.
        share: f64,
        whole: bool,
    }

    fn start() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-03-02T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    impl Acc {
        fn new(share: f64) -> Self {
            let t = start();
            Self {
                t,
                h: 1.0,
                w: 1.0,
                h_end: None,
                w_end: t + D::days(7),
                share,
                whole: true,
            }
        }

        /// Time passes; windows that ended renew.
        fn wait(&mut self, mins: i64) {
            self.t += D::minutes(mins);
            if self.h_end.is_some_and(|e| e <= self.t) {
                self.h = 1.0;
                self.h_end = None;
            }
            while self.w_end <= self.t {
                self.w = 1.0;
                self.w_end += D::days(7);
            }
        }

        /// Use `dh` of the 5-hour bar (and its share of the week) over `mins` minutes.
        fn work(&mut self, dh: f64, mins: i64) {
            if self.h_end.is_none() {
                self.h_end = Some(self.t + D::hours(5));
            }
            let dh = dh.min(self.h).min(self.w / self.share);
            self.h -= dh;
            self.w -= dh * self.share;
            self.wait(mins);
        }

        fn level(&self, x: f64) -> f32 {
            if self.whole {
                ((x * 100.0).round() / 100.0) as f32
            } else {
                x as f32
            }
        }

        fn groups(&self) -> Vec<Group> {
            let five = Window::new("5 horas", self.level(self.h))
                .resets(Some(self.h_end.unwrap_or(self.t + D::hours(5))))
                .length_mins(300);
            let week = Window::new("Semanal", self.level(self.w))
                .resets(Some(self.w_end))
                .length_mins(10_080);
            vec![Group {
                name: String::new(),
                windows: vec![five, week],
                note: None,
                tip: None,
            }]
        }

        /// Read the account as the app would: returns the weekly bar's mark.
        fn read(&self, s: &mut BTreeMap<String, Track>, key: &str) -> Option<Fit> {
            let mut g = self.groups();
            update(s, key, None, &mut g, self.t);
            g[0].windows[1].fit
        }
    }

    /// One working session: 12-minute reads while `dh` of the 5-hour bar goes in `steps` steps.
    fn session(a: &mut Acc, s: &mut BTreeMap<String, Track>, dh: f64, steps: usize) -> Option<Fit> {
        let mut last = a.read(s, "k");
        for _ in 0..steps {
            a.work(dh / steps as f64, 12);
            last = a.read(s, "k");
        }
        last
    }

    #[test]
    fn nothing_shows_until_enough_has_been_used() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.15);
        // A tenth of a window: the weekly bar has moved a point or two, which says nothing.
        assert_eq!(session(&mut a, &mut s, 0.1, 5), None);
        assert_eq!(session(&mut a, &mut s, 0.2, 5), None);
    }

    #[test]
    fn steady_use_shows_the_windows_the_week_still_holds() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.15);
        let mut fit = None;
        for _ in 0..6 {
            fit = session(&mut a, &mut s, 0.8, 20);
            a.wait(5 * 60);
        }
        let fit = fit.expect("three windows of use are enough");
        assert!((fit.share - 0.15).abs() < 0.015, "{fit:?}");
        let truth = a.w / 0.15;
        assert!(
            (f64::from(fit.left.unwrap()) - truth).abs() < 0.1 * truth + 0.3,
            "{fit:?} vs {truth}"
        );
        assert_eq!(fit.shift, None);
    }

    #[test]
    fn a_five_hour_reset_between_two_reads_is_not_counted_as_use() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.1);
        for _ in 0..6 {
            session(&mut a, &mut s, 0.9, 15);
            // The read after the reset sees a full 5-hour bar and a lower week: counted, the
            // bar would seem to have risen.
            a.work(0.05, 5 * 60);
            a.read(&mut s, "k");
        }
        let fit = session(&mut a, &mut s, 0.5, 10).expect("enough use");
        assert!((fit.share - 0.1).abs() < 0.01, "{fit:?}");
    }

    #[test]
    fn a_gap_that_hides_a_five_hour_reset_is_not_counted_even_at_the_same_level() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.1);
        for _ in 0..5 {
            session(&mut a, &mut s, 0.6, 12);
            a.wait(5 * 60);
        }
        session(&mut a, &mut s, 0.6, 12);
        let before = a.h;
        // Closed: the window renews and is used back down to where it was, on another device.
        a.wait(5 * 60);
        a.work(1.0 - before, 60);
        let mut g = a.groups();
        update(&mut s, "k", None, &mut g, a.t);
        for _ in 0..4 {
            a.wait(5 * 60);
            session(&mut a, &mut s, 0.8, 16);
        }
        let fit = a.read(&mut s, "k").expect("enough use");
        assert!((fit.share - 0.1).abs() < 0.012, "{fit:?}");
    }

    #[test]
    fn a_long_gap_after_a_full_five_hour_bar_is_not_counted() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.1);
        for _ in 0..6 {
            session(&mut a, &mut s, 0.8, 16);
            a.wait(5 * 60);
        }
        // Read with a full, unused 5-hour bar; then closed all day while another device spends
        // two whole windows and part of a third.
        a.read(&mut s, "k");
        for _ in 0..2 {
            a.work(1.0, 5 * 60);
        }
        a.work(0.4, 30);
        let fit = a.read(&mut s, "k").expect("learnt before the gap");
        assert!((fit.share - 0.1).abs() < 0.01, "{fit:?}");
    }

    #[test]
    fn use_on_another_device_while_closed_still_counts_within_one_window() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.12);
        for _ in 0..5 {
            a.read(&mut s, "k");
            // Two hours closed while another device spends most of the window.
            a.work(0.85, 120);
            a.read(&mut s, "k");
            a.wait(5 * 60);
        }
        a.work(0.5, 60);
        let fit = a.read(&mut s, "k").expect("big falls are enough");
        assert!((fit.share - 0.12).abs() < 0.012, "{fit:?}");
    }

    #[test]
    fn an_early_weekly_reset_starts_a_new_week_and_keeps_what_was_learnt() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.12);
        for _ in 0..6 {
            session(&mut a, &mut s, 0.8, 16);
            a.wait(5 * 60);
        }
        // Granted early: the week is full again long before its reset time.
        a.w = 1.0;
        a.w_end = a.t + D::days(7);
        let fit = a.read(&mut s, "k").expect("history carries over");
        assert!((fit.share - 0.12).abs() < 0.012, "{fit:?}");
        assert!(fit.left.unwrap() > 8.0, "{fit:?}");
        assert_eq!(fit.shift, None);
    }

    #[test]
    fn the_figure_never_promises_more_windows_than_the_week_has_hours() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.08);
        for _ in 0..8 {
            session(&mut a, &mut s, 0.9, 15);
            a.wait(5 * 60);
        }
        // Later that week only a little of it is used, but 21 hours remain.
        let wait = (a.w_end - a.t).num_minutes() - 21 * 60;
        a.wait(wait);
        let fit = a.read(&mut s, "k").expect("learnt");
        let hours = (a.w_end - a.t).num_minutes() as f32 / 60.0;
        assert!(
            fit.left_at(Some(a.w_end), a.t).unwrap() <= hours / 5.0 + 1e-3,
            "{fit:?} with {hours} h left"
        );
    }

    #[test]
    fn two_accounts_of_one_provider_learn_apart() {
        let mut s = BTreeMap::new();
        let (mut a, mut b) = (Acc::new(0.08), Acc::new(0.12));
        for _ in 0..8 {
            for _ in 0..16 {
                a.work(0.05, 12);
                b.work(0.05, 12);
                let mut g = a.groups();
                update(&mut s, "a", None, &mut g, a.t);
                let mut g = b.groups();
                update(&mut s, "b", None, &mut g, b.t);
            }
            a.wait(5 * 60);
            b.wait(5 * 60);
        }
        let (fa, fb) = (a.read(&mut s, "a").unwrap(), b.read(&mut s, "b").unwrap());
        assert!((fa.share - 0.08).abs() < 0.008, "{fa:?}");
        assert!((fb.share - 0.12).abs() < 0.012, "{fb:?}");
    }

    #[test]
    fn a_limit_switched_off_or_missing_shows_nothing() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.1);
        for _ in 0..6 {
            session(&mut a, &mut s, 0.9, 15);
            a.wait(5 * 60);
        }
        assert!(a.read(&mut s, "k").is_some());
        let mut g = a.groups();
        g[0].windows[1] = g[0].windows[1].clone().off();
        update(&mut s, "k", None, &mut g, a.t);
        assert_eq!(g[0].windows[1].fit, None);
        let mut g = a.groups();
        g[0].windows.remove(0);
        update(&mut s, "k", None, &mut g, a.t);
        assert!(g[0].windows.iter().all(|w| w.fit.is_none()));
    }

    #[test]
    fn a_new_plan_forgets_the_old_one() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.1);
        let mut fit = None;
        for _ in 0..6 {
            for _ in 0..15 {
                a.work(0.06, 12);
                let mut g = a.groups();
                update(&mut s, "k", Some("Pro"), &mut g, a.t);
                fit = g[0].windows[1].fit;
            }
            a.wait(5 * 60);
        }
        assert!(fit.is_some());
        a.work(0.02, 12);
        let mut g = a.groups();
        update(&mut s, "k", Some("Max"), &mut g, a.t);
        assert_eq!(g[0].windows[1].fit, None);
    }

    #[test]
    fn a_clearly_faster_week_is_said_once_and_the_figure_follows_it() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.1);
        // Two ordinary weeks.
        for _ in 0..2 {
            for _ in 0..5 {
                session(&mut a, &mut s, 0.8, 16);
                a.wait(10 * 60);
            }
            let left = (a.w_end - a.t).num_minutes();
            a.wait(left + 30);
        }
        assert_eq!(a.read(&mut s, "k").unwrap().shift, None);
        // The provider halves the week: each window now costs twice as much of it.
        a.share = 0.2;
        let mut said = None;
        for _ in 0..8 {
            if let Some(f) = session(&mut a, &mut s, 0.8, 16) {
                said = said.or(f.shift);
            }
            a.wait(5 * 60);
        }
        let (shift, usual) = said.expect("a doubled share is said");
        assert_eq!(shift, Shift::Faster);
        assert!((usual - 0.1).abs() < 0.01);
        let f = a.read(&mut s, "k").unwrap();
        assert!((f.share - 0.2).abs() < 0.03, "{f:?}");
        // The next week the new share is the usual one: nothing more is said.
        let left = (a.w_end - a.t).num_minutes();
        a.wait(left + 30);
        for _ in 0..4 {
            let f = session(&mut a, &mut s, 0.8, 16).unwrap();
            assert_eq!(f.shift, None);
            a.wait(5 * 60);
        }
    }

    #[test]
    fn an_ordinary_week_says_nothing() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.15);
        for week in 0..4 {
            for i in 0..5 {
                // Some weeks use a little more of the week per window, within reason.
                a.share = 0.15 * if (week + i) % 2 == 0 { 1.08 } else { 0.93 };
                let f = session(&mut a, &mut s, 0.7, 14);
                assert!(f.is_none_or(|f| f.shift.is_none()), "{f:?}");
                a.wait(10 * 60);
            }
            let left = (a.w_end - a.t).num_minutes();
            a.wait(left + 30);
        }
    }

    #[test]
    fn readings_out_of_order_and_repeats_change_nothing() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.1);
        for _ in 0..6 {
            session(&mut a, &mut s, 0.9, 15);
            a.wait(5 * 60);
        }
        let before = a.read(&mut s, "k").unwrap();
        // The same reading twice (a twin folder), then an old one from the stored cache.
        let after = a.read(&mut s, "k").unwrap();
        assert_eq!(before, after);
        let mut old = Acc::new(0.1);
        old.t = a.t - D::hours(30);
        old.read(&mut s, "k");
        assert_eq!(a.read(&mut s, "k").unwrap(), before);
    }

    #[test]
    fn what_is_learnt_is_kept_per_account_across_launches() {
        let d = std::env::temp_dir().join(format!("au-fit-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (mut a, mut b) = (Acc::new(0.1), Acc::new(0.1));
        let read = |acc: &Acc, who: &str| {
            let mut g = acc.groups();
            observe_in(&d, Provider::Codex, Some(who), None, &mut g, acc.t);
            g[0].windows[1].fit
        };
        let mut last = None;
        for _ in 0..8 {
            for _ in 0..16 {
                a.work(0.05, 12);
                last = read(&a, "acct-1");
            }
            a.wait(5 * 60);
        }
        assert!(last.is_some());
        // Another account of the same provider starts from nothing.
        b.work(0.05, 12);
        assert_eq!(read(&b, "acct-2"), None);
        // A new launch reads the file back.
        a.work(0.05, 12);
        let fit = read(&a, "acct-1").expect("kept");
        assert!((fit.share - 0.1).abs() < 0.01, "{fit:?}");
        assert_eq!(load(&d).len(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `session` for an account read under key `key`.
    fn session_as(a: &mut Acc, s: &mut BTreeMap<String, Track>, key: &str, dh: f64) -> Option<Fit> {
        let mut last = a.read(s, key);
        for _ in 0..10 {
            a.work(dh / 10.0, 12);
            last = a.read(s, key);
        }
        last
    }

    /// Waits until the weekly reset has passed.
    fn next_week(a: &mut Acc) {
        let left = (a.w_end - a.t).num_minutes();
        a.wait(left + 30);
    }

    #[test]
    fn readings_that_do_not_say_whose_account_they_are_are_never_learnt_from() {
        let d = std::env::temp_dir().join(format!("au-fit-who-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let read = |acc: &Acc, id: Option<&str>| {
            let mut g = acc.groups();
            observe_in(&d, Provider::Codex, id, None, &mut g, acc.t);
            g[0].windows[1].fit
        };
        // Six sessions of 10 weekly points each, with no id: enough to learn, if it were learnt.
        let mut a = Acc::new(0.10);
        for _ in 0..6 {
            for _ in 0..10 {
                a.work(0.1, 12);
                assert_eq!(read(&a, None), None);
            }
            a.wait(5 * 60);
        }
        // The same use under an id is learnt.
        let mut b = Acc::new(0.10);
        let mut last = None;
        for _ in 0..6 {
            for _ in 0..10 {
                b.work(0.1, 12);
                last = read(&b, Some("acct-1"));
            }
            b.wait(5 * 60);
        }
        assert!(last.is_some());
        // Another account signed in at the same place: 95% of its week left, six days to go,
        // its own reset, and a full window costs a quarter of its week. Nothing until it has
        // its own history.
        let mut c = Acc::new(0.25);
        c.t = b.t;
        c.w = 0.95;
        c.w_end = c.t + D::days(6);
        for _ in 0..3 {
            c.work(0.1, 12);
            assert_eq!(read(&c, Some("acct-2")), None);
        }
        // No name, label or id is kept in the clear.
        let text = std::fs::read_to_string(d.join(FILE)).unwrap();
        assert!(!text.contains("acct-") && !text.contains("Codex"), "{text}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_plan_named_by_the_vendor_relearns_when_it_changes() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.10);
        let read = |a: &Acc, s: &mut BTreeMap<String, Track>, plan: &str| {
            let mut g = a.groups();
            update(s, "k", Some(plan), &mut g, a.t);
            g[0].windows[1].fit
        };
        for _ in 0..6 {
            for _ in 0..10 {
                a.work(0.1, 12);
                read(&a, &mut s, "plus");
            }
            a.wait(5 * 60);
        }
        assert!(read(&a, &mut s, "plus").is_some());
        a.share = 0.25;
        a.work(0.1, 12);
        assert_eq!(read(&a, &mut s, "pro"), None);
    }

    #[test]
    fn history_left_for_weeks_is_forgotten() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.10);
        for _ in 0..6 {
            session_as(&mut a, &mut s, "k", 0.9);
            a.wait(5 * 60);
        }
        assert!(a.read(&mut s, "k").is_some());
        // Nine weeks without the app; the plan changed meanwhile, and nothing says so. A full
        // week would show the old figure.
        a.wait(9 * 7 * 24 * 60);
        a.share = 0.25;
        let f = a.read(&mut s, "k");
        assert!(f.is_none_or(|f| f.left.is_none()), "{f:?}");
        let f = session_as(&mut a, &mut s, "k", 0.3);
        assert!(f.is_none_or(|f| f.left.is_none()), "{f:?}");
    }

    #[test]
    fn empty_weeks_age_what_was_learnt() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.10);
        for _ in 0..6 {
            session_as(&mut a, &mut s, "k", 0.9);
            a.wait(5 * 60);
        }
        let weight = |s: &BTreeMap<String, Track>| s["k"].past.plus(s["k"].week).n;
        let trained = s.clone();
        next_week(&mut a);
        a.read(&mut s, "k");
        let before = weight(&s);
        // Two weeks in which the app reads but nothing is used.
        for _ in 0..2 {
            next_week(&mut a);
            a.read(&mut s, "k");
        }
        let after = weight(&s);
        assert!(
            (after - before * DECAY * DECAY).abs() < 1e-9,
            "{before} -> {after}"
        );
        // Closed through the same weeks at once: aged as much.
        let mut s = trained;
        let mut jump = s["k"].clone();
        let p = jump.last.unwrap();
        jump.learn(
            Point {
                at: p.at + 3 * WEEK_SECS,
                w: 1.0,
                w_end: p.w_end.map(|e| e + 3 * WEEK_SECS),
                ..p
            },
            None,
        );
        s.insert("k".into(), jump);
        let jumped = weight(&s);
        assert!((jumped - after).abs() < 1e-9, "{after} vs {jumped}");
    }

    #[test]
    fn a_week_that_contradicts_the_usual_share_withholds_the_figure_at_once() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.10);
        for _ in 0..6 {
            for _ in 0..8 {
                session_as(&mut a, &mut s, "k", 0.8);
                a.wait(5 * 60);
            }
            next_week(&mut a);
        }
        assert!(a.read(&mut s, "k").is_some_and(|f| f.left.is_some()));
        // A plan change no vendor names: each window now costs a quarter of the week. After
        // less than half a window the old figure must not stand.
        a.share = 0.25;
        let mut seen = Vec::new();
        a.read(&mut s, "k");
        for _ in 0..16 {
            a.work(0.05, 12);
            seen.push(a.read(&mut s, "k").and_then(|f| f.left));
        }
        // The first reads cannot tell yet; from a third of a window on, none may stand.
        assert!(seen[6..].iter().all(Option::is_none), "{seen:?}");
    }

    #[test]
    fn a_change_in_mid_week_withholds_the_figure_from_the_session_that_shows_it() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.10);
        for week in 0..7 {
            for _ in 0..if week < 6 { 8 } else { 4 } {
                session_as(&mut a, &mut s, "k", 0.8);
                a.wait(5 * 60);
            }
            if week < 6 {
                next_week(&mut a);
            }
        }
        assert!(a.read(&mut s, "k").is_some_and(|f| f.left.is_some()));
        // Four sessions of the week already agree with the old share: they must not hide it.
        a.share = 0.25;
        let mut seen = Vec::new();
        for _ in 0..10 {
            a.work(0.05, 12);
            seen.push(a.read(&mut s, "k").and_then(|f| f.left));
        }
        assert!(seen[6..].iter().all(Option::is_none), "{seen:?}");
        // Nor does the figure come back between sessions, before the new share is known.
        a.wait(5 * 60);
        assert!(a.read(&mut s, "k").is_none_or(|f| f.left.is_none()));
    }

    #[test]
    fn a_session_that_agrees_again_brings_the_figure_back() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.10);
        for _ in 0..12 {
            session_as(&mut a, &mut s, "k", 0.4);
            a.wait(5 * 60);
        }
        a.share = 0.25;
        session_as(&mut a, &mut s, "k", 0.4);
        assert!(a.read(&mut s, "k").is_none_or(|f| f.left.is_none()));
        a.share = 0.10;
        a.wait(5 * 60);
        session_as(&mut a, &mut s, "k", 0.4);
        assert!(!s["k"].doubt);
    }

    #[test]
    fn short_sessions_that_agree_bring_the_figure_back() {
        for whole in [false, true] {
            let mut s = BTreeMap::new();
            let mut a = Acc::new(0.10);
            a.whole = whole;
            for _ in 0..24 {
                session_as(&mut a, &mut s, "k", 0.4);
                a.wait(5 * 60);
            }
            assert!(a.read(&mut s, "k").is_some_and(|f| f.left.is_some()));
            a.share = 0.15;
            session_as(&mut a, &mut s, "k", 0.4);
            assert!(s["k"].doubt, "whole percents {whole}");
            // From here every session is too short to be judged alone.
            a.share = 0.10;
            let back = (1..=if whole { 40 } else { 10 }).find(|_| {
                a.wait(22 * 60);
                session_as(&mut a, &mut s, "k", 0.2).is_some_and(|f| f.left.is_some())
            });
            assert!(back.is_some(), "whole percents {whole}: never back");
        }
    }

    #[test]
    fn short_sessions_at_a_new_share_never_bring_the_old_figure_back() {
        for whole in [false, true] {
            for (train, step) in [12, 16, 24, 60]
                .into_iter()
                .flat_map(|n| [0.005, 0.01, 0.02].map(|step| (n, step)))
            {
                for share in [0.07, 0.135, 0.14, 0.15, 0.17, 0.20] {
                    let mut s = BTreeMap::new();
                    let mut a = Acc::new(0.10);
                    a.whole = whole;
                    for _ in 0..train {
                        session_as(&mut a, &mut s, "k", 0.4);
                        a.wait(5 * 60);
                    }
                    a.share = share;
                    session_as(&mut a, &mut s, "k", 0.4);
                    if !s["k"].doubt {
                        // Too near the usual share, as rounded, for one session to tell.
                        continue;
                    }
                    for day in 1..=200 {
                        a.wait(22 * 60);
                        // People never use exactly the same amount each day; equal days would
                        // round the same way every time.
                        let step = step * (0.6 + 0.8 * (f64::from(day) * 0.618_034).fract());
                        for read in 0..10 {
                            a.work(step, 12);
                            if let Some(f) = a.read(&mut s, "k").filter(|f| f.left.is_some()) {
                                let off = (f64::from(f.share) / share).ln().abs();
                                assert!(
                                    off < 0.15,
                                    "whole {whole}, train {train}, {step}, {share}: day {day}.{read} says {}",
                                    f.share
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_share_learnt_anew_drops_the_warning_about_the_old_one() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.10);
        a.whole = false;
        let mut sessions = |a: &mut Acc, share: f64, n: usize, dh: f64| {
            a.share = share;
            let mut last = None;
            for _ in 0..n {
                last = session_as(a, &mut s, "k", dh);
                a.wait(5 * 60);
            }
            last
        };
        sessions(&mut a, 0.10, 10, 0.4);
        next_week(&mut a);
        let faster = sessions(&mut a, 0.20, 6, 0.4).and_then(|f| f.shift);
        assert_eq!(faster.map(|s| s.0), Some(Shift::Faster));
        // One odd session raises the doubt, then light use at a far lower cost ends it.
        sessions(&mut a, 0.30, 1, 0.4);
        let f = sessions(&mut a, 0.05, 7, 0.2).expect("learnt anew");
        assert!(f.left.is_some() && (f.share - 0.05).abs() < 0.005, "{f:?}");
        assert_eq!(f.shift, None);
    }

    #[test]
    fn an_interval_with_the_limit_switched_off_or_missing_is_not_counted() {
        for missing in [false, true] {
            let mut s = BTreeMap::new();
            let mut a = Acc::new(0.10);
            a.read(&mut s, "k");
            a.work(0.2, 12);
            a.read(&mut s, "k");
            let mut g = a.groups();
            if missing {
                g[0].windows.remove(0);
            } else {
                g[0].windows[0] = g[0].windows[0].clone().off();
            }
            update(&mut s, "k", None, &mut g, a.t);
            a.work(0.3, 12);
            a.read(&mut s, "k");
            let h = s["k"].past.plus(s["k"].week).h;
            assert!((h - 0.2).abs() < 1e-6, "missing {missing}: counted {h}");
        }
    }

    #[test]
    fn a_rounded_full_bar_whose_timer_ran_out_has_renewed() {
        let five = FIVE_HOURS as i64;
        // Shown full but already counting down (reset at 100 s): the reset passed by 220 s.
        assert!(renewed(
            (1.0, Some(100)),
            (0.6, Some(18_200)),
            90,
            220,
            five
        ));
        // An idle full bar, whose reset only slides with the clock, has not.
        assert!(!renewed(
            (1.0, Some(90 + five)),
            (0.6, Some(18_200)),
            90,
            220,
            five
        ));
        // Nor one shown full whose timer started just before the read; once its reset is
        // past, it has.
        assert!(renewed(
            (1.0, Some(90 + five - 300)),
            (0.6, Some(40_000)),
            90,
            90 + five - 200,
            five
        ));
        // Unless it was left longer than a window.
        assert!(renewed(
            (1.0, Some(90 + five)),
            (0.6, Some(40_000)),
            90,
            90 + five + 60,
            five
        ));
    }

    #[test]
    fn the_time_cap_follows_the_clock_not_the_last_read() {
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.06);
        for _ in 0..10 {
            session_as(&mut a, &mut s, "k", 0.9);
            a.wait(5 * 60);
        }
        // Read with 5 h 01 min left in the week: one full window still fits.
        let wait = (a.w_end - a.t).num_minutes() - 301;
        a.wait(wait);
        let fit = a.read(&mut s, "k").expect("learnt");
        let end = Some(a.w_end);
        assert_eq!(fit.left_at(end, a.t).map(f32::floor), Some(1.0));
        // Two minutes later, with no new read, it no longer does.
        assert_eq!(
            fit.left_at(end, a.t + D::minutes(2)).map(f32::floor),
            Some(0.0)
        );
        // Once the week has renewed, the old reading says nothing.
        assert_eq!(fit.left_at(end, a.w_end + D::minutes(1)), None);
    }

    #[test]
    fn a_state_file_from_nowhere_or_broken_starts_afresh() {
        let d = std::env::temp_dir().join(format!("au-fit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(load(&d).is_empty());
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(FILE), b"{not json").unwrap();
        assert!(load(&d).is_empty());
        let mut s = BTreeMap::new();
        let mut a = Acc::new(0.2);
        session(&mut a, &mut s, 0.5, 5);
        let track = s["k"].clone();
        save(&d, &s).unwrap();
        // A name kept as a key by an earlier version is dropped.
        assert!(load(&d).is_empty());
        s = BTreeMap::from([(opaque("k"), track)]);
        save(&d, &s).unwrap();
        assert_eq!(load(&d).len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}

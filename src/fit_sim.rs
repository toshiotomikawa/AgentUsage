//! Simulated accounts with a known true share, rounding, gaps and resets: how far the figure is
//! from the truth for the amount of data behind it, and how often the week is said to move when
//! it did not, or not said when it did.
//!
//! `cargo test --release fit::sim::full -- --ignored --nocapture` runs the full study and, with
//! `FIT_SIM_OUT` set to a folder, writes its tables there as CSV. The quick test below runs a
//! small study on every `cargo test`.

use super::*;
use chrono::Duration as D;
use std::fmt::Write as _;

/// Small, fast, reproducible random numbers (SplitMix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn chance(&mut self, p: f64) -> bool {
        self.unit() < p
    }

    fn range(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.unit()
    }

    fn normal(&mut self) -> f64 {
        let (u, v) = (self.unit().max(1e-12), self.unit());
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
    }

    /// A factor around 1 whose log has standard deviation `s`.
    fn spread(&mut self, s: f64) -> f64 {
        (s * self.normal() - s * s / 2.0).exp()
    }
}

/// How the vendor rounds the share used before it is read.
#[derive(Clone, Copy)]
enum Rounding {
    Nearest,
    Down,
    Up,
    Fine,
}

/// How noisy ordinary use is: the log spread of the share per 12-minute step, per working
/// session and per week.
#[derive(Clone, Copy)]
struct Noise {
    step: f64,
    session: f64,
    week: f64,
}

/// A constant true share: only rounding, gaps and resets stand between the bars and it.
const NONE: Noise = Noise {
    step: 0.0,
    session: 0.0,
    week: 0.0,
};
const USUAL: Noise = Noise {
    step: 0.3,
    session: 0.15,
    week: 0.05,
};
const HARSH: Noise = Noise {
    step: 0.5,
    session: 0.3,
    week: 0.1,
};

/// A change the provider makes, from a given week on.
#[derive(Clone, Copy)]
struct Change {
    week: usize,
    factor: f64,
}

/// Gating thresholds tried for the figure, and for saying the week moved.
const FALLS: [f64; 7] = [0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0];
const SES: [f64; 6] = [0.02, 0.03, 0.04, 0.05, 0.06, 0.08];
/// Fewest runs a figure may rest on.
const RUNS: [f64; 3] = [3.0, 5.0, 8.0];
const SHIFTS: [f64; 6] = [0.10, 0.15, 0.20, 0.25, 0.30, 0.40];
const ZS: [f64; 4] = [2.0, 2.5, 3.0, 4.0];
/// Fewest runs this week's share must rest on before it is compared; each candidate applies
/// its own, not the figure's `MIN_RUNS`.
const WEEK_RUNS: [f64; 4] = [3.0, 5.0, 8.0, 12.0];
/// Bins of the 5-hour bar's summed fall behind a figure, in windows.
const BINS: [f64; 11] = [
    0.1,
    0.25,
    0.5,
    0.75,
    1.0,
    1.5,
    2.0,
    3.0,
    5.0,
    8.0,
    f64::INFINITY,
];

/// A figure further than this from the truth is wrong.
const WRONG: f64 = 0.10;

#[derive(Default)]
struct Study {
    weeks: usize,
    reads: usize,
    /// Per bin: count, and the relative errors seen (ungated).
    by_fall: Vec<Vec<f64>>,
    /// Per (runs, fall, se) gate: reads shown, shown wrong, shown integer above the truth.
    gates: Vec<[usize; 3]>,
    /// The thresholds in force: reads shown, shown wrong, worst error.
    shown: usize,
    wrong: usize,
    /// Reads of accounts with no change, and of those with one.
    reads_quiet: usize,
    reads_changed: usize,
    /// The same as `shown` and `wrong` for accounts with a change, from the start.
    shown_changed: usize,
    wrong_changed: usize,
    /// Errors of the figures shown, for their spread.
    errors: Vec<f64>,
    /// The whole windows shown against the true windows left (the true level over the true
    /// share, capped by the hours left, unrounded): shown, a different whole number, more.
    ints: usize,
    ints_differ: usize,
    ints_over: usize,
    /// Per (shift, z) candidate: weeks with no change that said one.
    false_by_gate: Vec<usize>,
    /// Weeks with no change, and those of them in which the shift was said (thresholds in force).
    quiet_weeks: usize,
    false_said: usize,
    /// Per change factor: changes made, said that week or the next, mean reads until said.
    changes: BTreeMap<String, [usize; 3]>,
    /// Per change factor and (shift, z) candidate: changes said that week or the next.
    caught_by_gate: BTreeMap<String, Vec<usize>>,
    /// Weekly figure coverage: reads in week n of an account's history, and those showing.
    by_week: Vec<[usize; 2]>,
}

impl Study {
    fn new() -> Self {
        Study {
            by_fall: vec![Vec::new(); BINS.len()],
            gates: vec![[0; 3]; RUNS.len() * FALLS.len() * SES.len()],
            false_by_gate: vec![0; SHIFT_CELLS],
            ..Default::default()
        }
    }
}

/// The fake account: true levels and resets on a clock that steps 12 minutes at a time.
struct Sim {
    rng: Rng,
    t: DateTime<Utc>,
    h: f64,
    w: f64,
    h_end: Option<DateTime<Utc>>,
    w_end: DateTime<Utc>,
    share: f64,
    rounding: Rounding,
}

impl Sim {
    fn level(&self, x: f64) -> f32 {
        let used = (1.0 - x) * 100.0;
        let used = match self.rounding {
            Rounding::Nearest => used.round(),
            Rounding::Down => used.floor(),
            Rounding::Up => used.ceil(),
            Rounding::Fine => (used * 10.0).round() / 10.0,
        };
        (1.0 - used / 100.0).clamp(0.0, 1.0) as f32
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

    /// Renew what ended, and now and then grant a reset early.
    fn tick(&mut self, early_week: bool) {
        self.t += D::minutes(12);
        if self.h_end.is_some_and(|e| e <= self.t) {
            self.h = 1.0;
            self.h_end = None;
        }
        if self.h_end.is_some() && self.rng.chance(0.01 / 25.0) {
            self.h = 1.0;
            self.h_end = None;
        }
        if self.w_end <= self.t || early_week {
            self.w = 1.0;
            self.w_end = self.t + D::days(7);
        }
    }

    fn spend(&mut self, dh: f64, share: f64) {
        if dh <= 0.0 {
            return;
        }
        if self.h_end.is_none() {
            self.h_end = Some(self.t + D::hours(5));
        }
        let dh = dh.min(self.h).min(self.w / share);
        self.h -= dh;
        self.w -= dh * share;
    }
}

fn gate_i(r: usize, f: usize, s: usize) -> usize {
    (r * FALLS.len() + f) * SES.len() + s
}

fn shift_i(r: usize, d: usize, z: usize) -> usize {
    (r * SHIFTS.len() + d) * ZS.len() + z
}

const SHIFT_CELLS: usize = WEEK_RUNS.len() * SHIFTS.len() * ZS.len();

fn bin(fall: f64) -> usize {
    BINS.iter()
        .position(|&b| fall < b)
        .unwrap_or(BINS.len() - 1)
}

/// One account over `weeks` weeks.
fn account(seed: u64, weeks: usize, noise: Noise, change: Option<Change>, st: &mut Study) {
    let mut rng = Rng(seed);
    let base = (rng.range(0.06f64.ln(), 0.35f64.ln())).exp();
    let rounding = match rng.next() % 10 {
        0 => Rounding::Fine,
        1..=3 => Rounding::Down,
        4..=5 => Rounding::Up,
        _ => Rounding::Nearest,
    };
    // A heavier or lighter user: how much of a 5-hour window a working session takes.
    let appetite = rng.range(0.2, 1.3);
    let open_days = rng.range(0.5, 0.95);
    let t0 = DateTime::parse_from_rfc3339("2026-01-05T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
        + D::minutes((rng.next() % (7 * 24 * 5)) as i64 * 12);
    let mut sim = Sim {
        rng: Rng(seed ^ 0xA5A5),
        t: t0,
        h: 1.0,
        w: 1.0,
        h_end: None,
        w_end: t0 + D::days((rng.next() % 7) as i64 + 1),
        share: base,
        rounding,
    };
    let mut state: BTreeMap<String, Track> = BTreeMap::new();
    // The weeks of the account as the weekly bar counts them.
    let mut week_no = 0usize;
    let mut week_factor = rng.spread(noise.week);
    let mut session_factor = 1.0;
    let mut in_session = 0usize;
    let mut open = false;
    let mut said_this_week = false;
    // Per candidate, the ways it fired this week (1 faster, 2 slower).
    let mut fired = vec![0u8; SHIFT_CELLS];
    let mut change_at_read: Option<(usize, usize)> = None; // (week, read count when made)
    let mut reads_total = 0usize;
    let mut caught: Option<usize> = None;
    let mut last_end = sim.w_end;
    let factor = |wk: usize| change.filter(|c| wk >= c.week).map_or(1.0, |c| c.factor);
    let steps = weeks * 7 * 24 * 5;
    let early_week_step = |rng: &mut Rng| rng.chance(0.03 / (7.0 * 24.0 * 5.0));
    let close_week = |week_no: usize,
                      said: bool,
                      fired: &mut Vec<u8>,
                      caught: &mut Option<usize>,
                      st: &mut Study| {
        st.weeks += 1;
        let changed_now = change.is_some_and(|c| c.week == week_no || c.week + 1 == week_no);
        let key = change
            .map(|c| format!("{:.2}", c.factor))
            .unwrap_or_default();
        if change.is_none() || change.is_some_and(|c| week_no + 1 < c.week || week_no > c.week + 3)
        {
            // A week with no change near it (a change's own week and the next three are left
            // out: the history is still settling).
            st.quiet_weeks += 1;
            st.false_said += usize::from(said);
            for (i, f) in fired.iter().enumerate() {
                st.false_by_gate[i] += usize::from(*f != 0);
            }
        } else if changed_now && change.is_some_and(|c| c.week + 1 == week_no) {
            // The week after the change ends: was it said in the change's week or this one?
            let entry = st.changes.entry(key.clone()).or_insert([0; 3]);
            entry[0] += 1;
            if let Some(n) = *caught {
                entry[1] += 1;
                entry[2] += n;
            }
        }
        fired.iter_mut().for_each(|f| *f = 0);
    };
    // Candidates already fired in the change's week carry to the week after for "caught".
    let mut caught_gates = [0u8; SHIFT_CELLS];
    for _ in 0..steps {
        let early = early_week_step(&mut rng);
        sim.tick(early);
        // A new week on the weekly bar.
        if sim.w_end != last_end {
            last_end = sim.w_end;
            // Remember what fired in the change's week before the flags reset.
            if change.is_some_and(|c| c.week == week_no) {
                for (i, f) in fired.iter().enumerate() {
                    caught_gates[i] |= *f;
                }
            }
            if change.is_some_and(|c| c.week + 1 == week_no) {
                for (i, f) in fired.iter().enumerate() {
                    caught_gates[i] |= *f;
                }
                let factor = change.unwrap().factor;
                // Only the way the change went counts as caught.
                let way = if factor > 1.0 { 1 } else { 2 };
                let v = st
                    .caught_by_gate
                    .entry(format!("{factor:.2}"))
                    .or_insert_with(|| vec![0; SHIFT_CELLS]);
                for (i, c) in caught_gates.iter().enumerate() {
                    v[i] += usize::from(c & way != 0);
                }
            }
            close_week(week_no, said_this_week, &mut fired, &mut caught, st);
            week_no += 1;
            said_this_week = false;
            week_factor = rng.spread(noise.week);
            if change.is_some_and(|c| c.week == week_no) {
                change_at_read = Some((week_no, reads_total));
            }
            if week_no >= weeks {
                break;
            }
        }
        let hour = (sim.t.timestamp().rem_euclid(86_400)) / 3600;
        // The app is open in the day on most days, closed at night.
        if hour == 8 && sim.t.timestamp().rem_euclid(3600) < 720 {
            open = rng.chance(open_days);
        }
        if hour == 0 {
            open = false;
        }
        // Working sessions, on this device or another, open or not.
        if in_session == 0 && (8..23).contains(&hour) && rng.chance(0.03) {
            in_session = (rng.range(1.0, 4.0) * 5.0) as usize;
            session_factor = rng.spread(noise.session);
        }
        sim.share = base * factor(week_no);
        if in_session > 0 {
            in_session -= 1;
            let dh = appetite / 20.0 * rng.spread(0.6);
            let share = sim.share * week_factor * session_factor * rng.spread(noise.step);
            sim.spend(dh, share);
        }
        if !open {
            continue;
        }
        // A read every 12 minutes while open.
        reads_total += 1;
        st.reads += 1;
        let mut g = sim.groups();
        update(&mut state, "k", None, &mut g, sim.t);
        let truth = sim.share;
        let track = &state["k"];
        // True whole windows left: the true level over the true share, within the hours left.
        let hours = (sim.w_end - sim.t).num_seconds() as f64 / 3600.0;
        let true_left = (sim.w / truth).min(hours / 5.0);
        let read_w = f64::from(g[0].windows[1].remaining);
        // Ungated: the pooled estimate and its error against the data behind it (accounts with
        // no change only: after a change the pooled history is meant to be wrong).
        let pooled = track.past.plus(track.week);
        if change.is_none() && pooled.h > 0.0 && pooled.w > 0.0 {
            let err = pooled.w / pooled.h / truth - 1.0;
            st.by_fall[bin(pooled.h)].push(err);
            if let Some(se) = pooled.rel_se(track.q()) {
                let runs = pooled.n_eff();
                for (ri, r) in RUNS.iter().enumerate() {
                    for (fi, f) in FALLS.iter().enumerate() {
                        for (si, s) in SES.iter().enumerate() {
                            if runs >= *r && pooled.h >= *f && se <= *s {
                                let shown = (read_w * pooled.h / pooled.w).min(hours / 5.0);
                                let cell = &mut st.gates[gate_i(ri, fi, si)];
                                cell[0] += 1;
                                cell[1] += usize::from(err.abs() > WRONG);
                                cell[2] += usize::from(shown.floor() > true_left);
                            }
                        }
                    }
                }
            }
        }
        // Shift candidates on this week against the earlier ones, each with its own gate.
        let q = track.q();
        for (ri, rr) in WEEK_RUNS.iter().enumerate() {
            for (di, dd) in SHIFTS.iter().enumerate() {
                for (zi, z) in ZS.iter().enumerate() {
                    if let Some(way) = candidate(track.week, track.past, q, *rr, *dd, *z) {
                        fired[shift_i(ri, di, zi)] |= if way == Shift::Faster { 1 } else { 2 };
                    }
                }
            }
        }
        // What the app shows.
        let fit = g[0].windows[1].fit;
        let shows = fit.is_some_and(|f| f.left.is_some());
        if let Some(f) = fit {
            if shows {
                let err = f64::from(f.share) / truth - 1.0;
                if change.is_none() {
                    st.shown += 1;
                    st.wrong += usize::from(err.abs() > WRONG);
                    st.errors.push(err);
                    // The whole number the card says, at this read's time.
                    if let Some(left) = f.left_at(g[0].windows[1].resets_at, sim.t) {
                        let n = f64::from(left.floor());
                        st.ints += 1;
                        st.ints_differ += usize::from(n != true_left.floor());
                        st.ints_over += usize::from(n > true_left);
                    }
                } else {
                    st.shown_changed += 1;
                    st.wrong_changed += usize::from(err.abs() > WRONG);
                }
            }
            if let Some((shift, _)) = f.shift
                && !said_this_week
            {
                said_this_week = true;
                let expected = if factor(week_no) > 1.0 {
                    Shift::Faster
                } else {
                    Shift::Slower
                };
                if let Some((_, at)) = change_at_read
                    && caught.is_none()
                    && shift == expected
                {
                    caught = Some(reads_total - at);
                }
            }
        }
        if change.is_none() {
            st.reads_quiet += 1;
            if st.by_week.len() <= week_no {
                st.by_week.resize(week_no + 1, [0; 2]);
            }
            st.by_week[week_no][0] += 1;
            st.by_week[week_no][1] += usize::from(shows);
        } else {
            st.reads_changed += 1;
        }
    }
}

/// Whether one shift candidate fires on this week against the earlier ones, and which way.
fn candidate(week: Sums, past: Sums, q: f64, runs: f64, shift: f64, z: f64) -> Option<Shift> {
    // The usual share passes the figure's own gate; this week only the candidate's.
    if !past.enough() || week.h < MIN_FALL || week.w <= 0.0 || week.n_eff() < runs {
        return None;
    }
    let (a, b) = (week.rel_se(q)?, past.rel_se(q)?);
    let d = (week.w / week.h / (past.w / past.h)).ln();
    (d.abs() >= shift && d.abs() >= z * a.hypot(b)).then_some(if d > 0.0 {
        Shift::Faster
    } else {
        Shift::Slower
    })
}

/// `n` equal runs of `h` and `w` each.
#[cfg(test)]
fn runs_of(n: f64, h: f64, w: f64) -> Sums {
    Sums {
        h: n * h,
        w: n * w,
        n,
        runs: n,
        hh: n * h * h,
        ww: n * w * w,
        hw: n * h * w,
    }
}

#[test]
fn each_shift_candidate_applies_its_own_run_count_and_says_which_way() {
    let past = runs_of(10.0, 0.5, 0.05);
    let week = runs_of(3.0, 0.5, 0.1);
    assert_eq!(
        candidate(week, past, 0.01, 3.0, 0.3, 4.0),
        Some(Shift::Faster)
    );
    assert_eq!(candidate(week, past, 0.01, 5.0, 0.3, 4.0), None);
    let slower = runs_of(3.0, 0.5, 0.02);
    assert_eq!(
        candidate(slower, past, 0.01, 3.0, 0.3, 4.0),
        Some(Shift::Slower)
    );
}

fn quantile(v: &mut [f64], q: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f64 * q).round() as usize]
}

/// Run `accounts` accounts of `weeks` weeks each with no change, and the same again with a
/// change in week 4 for each factor in `factors`.
fn study(accounts: usize, weeks: usize, noise: Noise, factors: &[f64], seed: u64) -> Study {
    let mut st = Study::new();
    for i in 0..accounts {
        account(seed + i as u64, weeks, noise, None, &mut st);
    }
    for (k, f) in factors.iter().enumerate() {
        for i in 0..accounts / 2 {
            let s = seed + 1_000_000 * (k as u64 + 1) + i as u64;
            account(
                s,
                weeks,
                noise,
                Some(Change {
                    week: 4,
                    factor: *f,
                }),
                &mut st,
            );
        }
    }
    st
}

fn report(st: &mut Study, name: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# {name}");
    let _ = writeln!(
        out,
        "weeks,{},reads,{},shown,{},shown_pct,{:.1},wrong_pct_of_shown,{:.2},quiet_weeks,{},false_said,{},false_pct,{:.2}",
        st.weeks,
        st.reads_quiet,
        st.shown,
        100.0 * st.shown as f64 / st.reads_quiet.max(1) as f64,
        100.0 * st.wrong as f64 / st.shown.max(1) as f64,
        st.quiet_weeks,
        st.false_said,
        100.0 * st.false_said as f64 / st.quiet_weeks.max(1) as f64
    );
    let _ = writeln!(
        out,
        "with_change,reads,{},shown_pct,{:.1},wrong_pct_of_shown,{:.2}",
        st.reads_changed,
        100.0 * st.shown_changed as f64 / st.reads_changed.max(1) as f64,
        100.0 * st.wrong_changed as f64 / st.shown_changed.max(1) as f64
    );
    let mut e: Vec<f64> = st.errors.iter().map(|x| x.abs()).collect();
    let _ = writeln!(
        out,
        "shown_abs_error,median,{:.4},p90,{:.4},p99,{:.4},max,{:.4}",
        quantile(&mut e, 0.5),
        quantile(&mut e, 0.9),
        quantile(&mut e, 0.99),
        quantile(&mut e, 1.0)
    );
    let _ = writeln!(
        out,
        "shown_windows,reads,{},differs_pct,{:.2},overstated_pct,{:.2}",
        st.ints,
        100.0 * st.ints_differ as f64 / st.ints.max(1) as f64,
        100.0 * st.ints_over as f64 / st.ints.max(1) as f64
    );
    let _ = writeln!(
        out,
        "fall_bin_upper,reads,median_abs_err,p90_abs_err,wrong_pct"
    );
    for (i, v) in st.by_fall.iter_mut().enumerate() {
        let n = v.len();
        let wrong = v.iter().filter(|x| x.abs() > WRONG).count();
        let mut a: Vec<f64> = v.iter().map(|x| x.abs()).collect();
        let _ = writeln!(
            out,
            "{},{},{:.4},{:.4},{:.2}",
            BINS[i],
            n,
            quantile(&mut a, 0.5),
            quantile(&mut a, 0.9),
            100.0 * wrong as f64 / n.max(1) as f64
        );
    }
    let _ = writeln!(
        out,
        "gate_min_runs,gate_min_fall,gate_max_se,shown_pct,wrong_pct_of_shown,overstated_pct_of_shown"
    );
    for (ri, r) in RUNS.iter().enumerate() {
        for (fi, f) in FALLS.iter().enumerate() {
            for (si, s) in SES.iter().enumerate() {
                let [n, w, o] = st.gates[gate_i(ri, fi, si)];
                let _ = writeln!(
                    out,
                    "{r},{f},{s},{:.2},{:.2},{:.2}",
                    100.0 * n as f64 / st.reads_quiet.max(1) as f64,
                    100.0 * w as f64 / n.max(1) as f64,
                    100.0 * o as f64 / n.max(1) as f64
                );
            }
        }
    }
    let _ = write!(out, "week_runs,shift_min,shift_z,false_pct");
    let keys: Vec<String> = st.caught_by_gate.keys().cloned().collect();
    for k in &keys {
        let _ = write!(out, ",caught_pct_x{k}");
    }
    let _ = writeln!(out);
    for (ri, r) in WEEK_RUNS.iter().enumerate() {
        for (di, d) in SHIFTS.iter().enumerate() {
            for (zi, z) in ZS.iter().enumerate() {
                let i = shift_i(ri, di, zi);
                let _ = write!(
                    out,
                    "{r},{d},{z},{:.2}",
                    100.0 * st.false_by_gate[i] as f64 / st.quiet_weeks.max(1) as f64
                );
                for k in &keys {
                    let n = st.changes.get(k).map_or(0, |c| c[0]);
                    let _ = write!(
                        out,
                        ",{:.1}",
                        100.0 * st.caught_by_gate[k][i] as f64 / n.max(1) as f64
                    );
                }
                let _ = writeln!(out);
            }
        }
    }
    let _ = writeln!(
        out,
        "change_factor,changes,said_pct,missed_pct,mean_reads_to_say"
    );
    for (k, [n, c, reads]) in &st.changes {
        let _ = writeln!(
            out,
            "{k},{n},{:.1},{:.1},{:.0}",
            100.0 * *c as f64 / (*n).max(1) as f64,
            100.0 * (n - c) as f64 / (*n).max(1) as f64,
            *reads as f64 / (*c).max(1) as f64
        );
    }
    let _ = writeln!(out, "history_week,reads,shown_pct");
    for (i, [n, s]) in st.by_week.iter().enumerate() {
        let _ = writeln!(out, "{i},{n},{:.1}", 100.0 * *s as f64 / (*n).max(1) as f64);
    }
    out
}

const FACTORS: [f64; 6] = [0.5, 0.67, 0.8, 1.25, 1.5, 2.0];

#[test]
fn a_small_study_keeps_figures_right_and_warnings_rare() {
    // A constant true share: figures are right and show most of the time.
    let mut st = study(40, 8, NONE, &[2.0], 7);
    let text = report(&mut st, "constant");
    assert!(st.weeks >= 400, "{text}");
    assert!(st.shown as f64 > 0.6 * st.reads_quiet as f64, "{text}");
    assert!((st.wrong as f64) < 0.005 * st.shown as f64, "{text}");
    assert!(st.false_said * 100 <= st.quiet_weeks, "{text}");
    // Ordinary spread in use: fewer figures, still rarely wrong; a doubled share is mostly said.
    let mut st = study(60, 8, USUAL, &[2.0], 11);
    let text = report(&mut st, "usual");
    assert!(st.shown as f64 > 0.2 * st.reads_quiet as f64, "{text}");
    assert!((st.wrong as f64) < 0.05 * st.shown as f64, "{text}");
    assert!(st.false_said * 50 <= st.quiet_weeks, "{text}");
    let [n, caught, _] = st.changes["2.00"];
    assert!(caught as f64 > 0.4 * n as f64, "{text}");
}

#[test]
#[ignore = "the full study takes a while; run it in release"]
fn full() {
    let out = std::env::var_os("FIT_SIM_OUT").map(std::path::PathBuf::from);
    let mut all = String::new();
    // Seeds apart from those the thresholds were chosen on (1, 50,000,000 and 90,000,000),
    // so these results check the choice rather than repeat it. `FIT_SIM_SEED` picks others.
    let base: u64 = std::env::var("FIT_SIM_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(200_000_000);
    for (name, noise, seed) in [
        ("constant", NONE, base),
        ("usual", USUAL, base + 50_000_000),
        ("harsh", HARSH, base + 90_000_000),
    ] {
        // 1,200 accounts of 12 weeks with no change, and 600 of 12 weeks for each change.
        let mut st = study(1200, 12, noise, &FACTORS, seed);
        let text = report(&mut st, name);
        println!("{text}");
        all.push_str(&text);
        if let Some(dir) = &out {
            let mut e: Vec<String> = st.errors.iter().map(|x| format!("{x:.5}")).collect();
            e.truncate(200_000);
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(dir.join(format!("shown-errors-{name}.csv")), e.join("\n"));
            let mut bins = String::from("fall_bin_upper,abs_err\n");
            for (i, v) in st.by_fall.iter().enumerate() {
                for x in v.iter().step_by(25) {
                    let _ = writeln!(bins, "{},{:.5}", BINS[i], x.abs());
                }
            }
            let _ = std::fs::write(dir.join(format!("errors-by-fall-{name}.csv")), bins);
        }
    }
    if let Some(dir) = &out {
        let _ = std::fs::write(dir.join("study.txt"), all);
    }
}

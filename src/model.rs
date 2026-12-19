//! Provider-neutral quota model. Every provider is normalized to "fraction remaining".

use crate::providers::INACTIVE;
use chrono::{DateTime, Utc};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Provider {
    Antigravity,
    Claude,
    Codex,
    Cursor,
    OpenCode,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Provider::Antigravity => "Antigravity",
            Provider::Claude => "Claude",
            Provider::Codex => "Codex",
            Provider::Cursor => "Grok Build",
            Provider::OpenCode => "OpenCode Go",
        }
    }
}

/// One quota window (5-hour, weekly, monthly, billing cycle...).
#[derive(Clone, Debug)]
pub struct Window {
    /// Short human label, e.g. "5 horas", "Semanal".
    pub label: String,
    /// 0.0 ..= 1.0, fraction of the quota still available.
    pub remaining: f32,
    pub resets_at: Option<DateTime<Utc>>,
    /// Full length of the window; enables the pace marker.
    pub length: Option<Duration>,
    /// Reset since the last reading: a fresh window nobody has read yet, drawn as a placeholder
    /// (full, with no percentage) until a read lands. Never stored or sent to the phone.
    pub awaiting: bool,
    /// Switched off by the vendor until a longer window renews (agy's five-hour limit once the
    /// weekly one is spent): nothing can be used, and there is no timer of its own.
    pub off: bool,
    /// On a weekly bar: the full 5-hour windows it still holds, once this account's own readings
    /// tell it well enough (`fit`). Never stored or sent to the phone.
    pub fit: Option<crate::fit::Fit>,
}

/// Said in place of an off window's level.
pub const OFF_NOTE: &str = "Desligado até a renovação semanal";

impl Window {
    pub fn new(label: impl Into<String>, remaining: f32) -> Self {
        Self {
            label: label.into(),
            remaining: if remaining.is_finite() {
                remaining.clamp(0.0, 1.0)
            } else {
                0.0
            },
            resets_at: None,
            length: None,
            awaiting: false,
            off: false,
            fit: None,
        }
    }

    pub fn off(mut self) -> Self {
        self.remaining = 0.0;
        self.resets_at = None;
        self.off = true;
        self.fit = None;
        self
    }

    /// This window as it stands after its reset: full, with no reset time, awaiting a reading.
    fn after_reset(&self) -> Self {
        Self {
            remaining: 1.0,
            resets_at: None,
            awaiting: true,
            off: false,
            fit: None,
            ..self.clone()
        }
    }

    pub fn resets(mut self, at: Option<DateTime<Utc>>) -> Self {
        self.resets_at = at;
        self
    }

    pub fn length_mins(mut self, mins: u64) -> Self {
        self.length = Some(Duration::from_secs(mins.saturating_mul(60)));
        self
    }

    /// Fraction of the window still to elapse (1.0 = just reset, 0.0 = about to reset).
    /// At a perfectly even pace, `remaining` would equal this value.
    pub fn time_left_fraction(&self, now: DateTime<Utc>) -> Option<f32> {
        let at = self.resets_at?;
        let len = self.length?.as_secs_f32();
        if len <= 0.0 {
            return None;
        }
        let left = (at - now).num_milliseconds() as f32 / 1000.0;
        Some((left / len).clamp(0.0, 1.0))
    }

    /// Untouched window whose timer has not started: full quota, and the reset sits a whole
    /// window away (vendors report "now + length" until the first message). Its countdown and
    /// pace marker would only restate the window's length.
    pub fn idle(&self, now: DateTime<Utc>) -> bool {
        self.remaining >= 0.995
            && self
                .time_left_fraction(now)
                .is_none_or(|t| t >= 0.99 || t <= 0.0)
    }

    pub fn status(&self, now: DateTime<Utc>) -> Status {
        // Below 0.5% the bar reads "0%", so it is shown as depleted.
        if self.remaining < 0.005 {
            return Status::Empty;
        }
        if self.remaining < 0.10 {
            return Status::Critical;
        }
        // With a timer, only falling behind pace warns; without one, a low level does.
        let warn = match self.time_left_fraction(now) {
            Some(t) => t - self.remaining > 0.15,
            None => self.remaining <= 0.25,
        };
        if warn { Status::Warning } else { Status::Ok }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Ok,
    Warning,
    Critical,
    Empty,
}

/// A named set of windows inside an account (Antigravity has several model groups).
#[derive(Clone, Debug)]
pub struct Group {
    /// Empty for providers with a single group.
    pub name: String,
    pub windows: Vec<Window>,
    /// A line under the group's name: why it has no windows (a Claude account that cannot be
    /// read right now), or that its numbers are old.
    pub note: Option<String>,
    /// Shown on hover of the note: why the read behind these numbers failed.
    pub tip: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Reading {
    Loading,
    Ok(Vec<Group>),
    Unavailable(String),
}

#[derive(Clone, Debug)]
pub struct Account {
    /// Stable key for animation ids.
    pub key: String,
    pub provider: Provider,
    /// Card title override.
    pub title: Option<String>,
    /// Email local part; shown only when the provider has more than one account.
    pub account: Option<String>,
    pub reading: Reading,
    /// When `reading` was last read well.
    pub fetched_at: Option<DateTime<Utc>>,
    /// Why the latest read failed, while `reading` still holds the last good one.
    pub error: Option<String>,
    /// The line under the card's header when its numbers are not fresh: how old they are, and
    /// why (set by `merge_claude`, never stored).
    pub note: Option<String>,
}

/// A reading this old shows its age even before a read has failed (a launch that starts from the
/// stored one, a read slower than usual).
pub const OLD_SECS: i64 = 15 * 60;

/// The line said above numbers that are not fresh: only how old they are, as "há 5 min",
/// "há 3h 20m" or "há 2d 4h". Why the latest read failed, if it did, is for the hover.
pub fn age_note(read_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    let mins = read_at.map_or(0, |t| (now - t).num_minutes().max(1));
    let (h, d) = (mins / 60, mins / 1440);
    let age = if d >= 1 {
        format!("{d}d {}h", h % 24)
    } else if h >= 1 {
        format!("{h}h {}m", mins % 60)
    } else {
        format!("{mins} min")
    };
    format!("há {age}")
}

/// Numbers read before, as they stand now. A window that has not reset since keeps its number.
/// One that has reset has a new quota nobody has read, so its old number must not pass for the
/// new one, and it must not vanish either: it stays as a placeholder awaiting a reading. A full
/// window stays as it is (it is full either way). A group with no window left unreset has
/// nothing real to show and goes.
fn after_reset(groups: &[Group], now: DateTime<Utc>) -> Vec<Group> {
    groups
        .iter()
        .filter_map(|g| {
            // An off window comes back when the longer one it waits for resets.
            let lifted = renewed(&g.windows, now);
            let current = |w: &Window| {
                if w.off {
                    !lifted
                } else {
                    w.resets_at.is_none_or(|at| at > now) || w.idle(now)
                }
            };
            g.windows.iter().any(current).then(|| Group {
                windows: g
                    .windows
                    .iter()
                    .map(|w| {
                        if current(w) {
                            w.clone()
                        } else {
                            w.after_reset()
                        }
                    })
                    .collect(),
                ..g.clone()
            })
        })
        .collect()
}

/// Whether a window longer than a day has reset since it was read.
pub fn renewed(windows: &[Window], now: DateTime<Utc>) -> bool {
    windows
        .iter()
        .any(|w| w.period() != Period::Hours && w.resets_at.is_some_and(|at| at <= now))
}

impl Account {
    /// Hid itself: its subscription is gone (`providers::INACTIVE`).
    pub fn inactive(&self) -> bool {
        matches!(&self.reading, Reading::Unavailable(r) if r == INACTIVE)
    }

    /// Key of the card this account is drawn on (all Claude accounts share one).
    pub fn card_key(&self) -> &str {
        match self.provider {
            Provider::Claude => "claude",
            _ => &self.key,
        }
    }

    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or(self.provider.name())
    }

    pub fn windows(&self) -> impl Iterator<Item = &Window> {
        let groups: &[Group] = match &self.reading {
            Reading::Ok(g) => g,
            _ => &[],
        };
        groups.iter().flat_map(|g| g.windows.iter())
    }
}

/// How long a window lasts, for the concentric rings: outer, middle and inner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    Hours,
    Week,
    Month,
}

impl Window {
    pub fn period(&self) -> Period {
        match self.length.map(|d| d.as_secs()) {
            Some(s) if s <= 24 * 3600 => Period::Hours,
            Some(s) if s <= 8 * 24 * 3600 => Period::Week,
            _ => Period::Month,
        }
    }
}

/// `a` is strictly worse than `b`: higher `Window::status` (the rule that colours the bars),
/// then the lower level. Equal rank is not worse.
fn is_worse(a: &Window, b: &Window, now: DateTime<Utc>) -> bool {
    (a.status(now), b.remaining) > (b.status(now), a.remaining)
}

/// The worse of two windows; `b` when they rank the same.
fn worse<'a>(a: &'a Window, b: &'a Window, now: DateTime<Utc>) -> &'a Window {
    if is_worse(a, b, now) { a } else { b }
}

impl Group {
    /// This group's most urgent bar; `None` when it has no windows. A window awaiting a reading
    /// has no level yet, so it never counts.
    fn worst(&self, now: DateTime<Utc>) -> Option<&Window> {
        self.windows
            .iter()
            .filter(|w| !w.awaiting && !w.off)
            .reduce(|a, b| worse(a, b, now))
    }
}

impl Account {
    /// The group the card's rings stand for: the most urgent one, meaning the group whose worst
    /// bar is worst by `Window::status`, then by the lower level. The first group wins a full
    /// tie. `None` when no group has a window.
    pub fn ring_group(&self, now: DateTime<Utc>) -> Option<&Group> {
        let Reading::Ok(groups) = &self.reading else {
            return None;
        };
        let mut best: Option<(&Group, &Window)> = None;
        for g in groups {
            let Some(w) = g.worst(now) else { continue };
            if best.is_none_or(|(_, b)| is_worse(w, b, now)) {
                best = Some((g, w));
            }
        }
        best.map(|(g, _)| g)
    }

    /// The window each ring stands for, one per period (hours, week, month), if the card's
    /// most urgent group (`ring_group`) has one. Every ring is a bar of that one group, so the
    /// rings match one set of bars. Two windows of one period in the group: the worse one.
    pub fn by_period(&self, now: DateTime<Utc>) -> [Option<&Window>; 3] {
        let mut out: [Option<&Window>; 3] = [None; 3];
        let windows = self.ring_group(now).into_iter().flat_map(|g| &g.windows);
        for w in windows.filter(|w| !w.awaiting && !w.off) {
            let i = w.period() as usize;
            out[i] = Some(out[i].map_or(w, |b| worse(w, b, now)));
        }
        out
    }
}

/// What can be drawn: all but the accounts that hid themselves and were not turned back on.
pub fn visible(accounts: &[Account], shown: &[String]) -> Vec<Account> {
    accounts
        .iter()
        .filter(|a| !a.inactive() || shown.contains(&a.key))
        .cloned()
        .collect()
}

/// A Claude reading this old has missed two reads in a row (one every 12 minutes, plus a minute
/// for the read itself to land).
const CLAUDE_STALE_SECS: i64 = 25 * 60;

/// Said above numbers that are no longer current.
pub const STALE: &str = "desatualizado — mais de 25 min";

/// All Claude accounts as one card, one group per account (alphabetical). Folders signed in to
/// the same account show once, with the most recent reading, marked when it is old.
pub fn merge_claude(accounts: &[Account], now: DateTime<Utc>) -> Vec<Account> {
    let stale = |a: &Account| {
        a.fetched_at
            .is_some_and(|t| (now - t).num_seconds() >= CLAUDE_STALE_SECS)
    };
    let (claude, mut out): (Vec<&Account>, Vec<&Account>) = accounts
        .iter()
        .partition(|a| a.provider == Provider::Claude);
    let mut out: Vec<Account> = out.drain(..).cloned().collect();
    for a in &mut out {
        let Reading::Ok(groups) = &a.reading else {
            continue;
        };
        if let Some(why) = a.error.clone() {
            // Old numbers kept through a failed read lose the windows that have reset since;
            // with none left there is nothing to show but the reason.
            let current = after_reset(groups, now);
            if current.is_empty() {
                a.reading = Reading::Unavailable(why);
                a.error = None;
            } else {
                a.reading = Reading::Ok(current);
                a.note = Some(age_note(a.fetched_at, now));
            }
        } else if a
            .fetched_at
            .is_some_and(|t| (now - t).num_seconds() >= OLD_SECS)
        {
            a.note = Some(age_note(a.fetched_at, now));
        }
    }
    if claude.is_empty() {
        return out;
    }
    let mut ok: Vec<(String, &Account, &Vec<Group>)> = Vec::new();
    for a in &claude {
        if let Reading::Ok(groups) = &a.reading {
            let name = a.account.clone().unwrap_or_default();
            match ok.iter_mut().find(|(n, _, _)| *n == name) {
                Some(slot) if slot.1.fetched_at < a.fetched_at => *slot = (name, a, groups),
                Some(_) => {}
                None => ok.push((name, a, groups)),
            }
        }
    }
    // An account no folder can read right now (signed out, say) keeps its place on the card
    // with the reason, instead of vanishing behind the accounts that still read.
    let mut down: Vec<(String, String)> = Vec::new();
    for a in &claude {
        if let Reading::Unavailable(r) = &a.reading {
            let name = a.account.clone().unwrap_or_default();
            if !ok.iter().any(|(n, _, _)| *n == name) && !down.iter().any(|(n, _)| *n == name) {
                // Turned back on by the user, an account without a subscription says both.
                let note = match r.as_str() {
                    INACTIVE => format!("sem dados · {r}"),
                    _ => r.clone(),
                };
                down.push((name, note));
            }
        }
    }
    ok.sort_by_key(|x| x.0.to_lowercase());
    let reading = if !ok.is_empty() {
        let single = ok.len() == 1 && down.is_empty();
        let mut groups: Vec<Group> = ok
            .iter()
            .map(|(name, a, groups)| {
                let name = if single { String::new() } else { name.clone() };
                let Some(why) = &a.error else {
                    return Group {
                        name,
                        windows: groups.iter().flat_map(|g| g.windows.clone()).collect(),
                        note: stale(a).then(|| STALE.to_string()),
                        tip: None,
                    };
                };
                let windows: Vec<Window> = after_reset(groups, now)
                    .into_iter()
                    .flat_map(|g| g.windows)
                    .collect();
                // Every window has reset: nothing to show but the reason.
                let gone = windows.is_empty();
                Group {
                    name,
                    note: Some(if gone {
                        why.clone()
                    } else {
                        age_note(a.fetched_at, now)
                    }),
                    // The reason is the note itself when every window is gone, and still the hover and
                    // the phone's `message`: a failed group is one that has a tip.
                    tip: Some(why.clone()),
                    windows,
                }
            })
            .chain(down.into_iter().map(|(name, reason)| Group {
                name,
                windows: Vec::new(),
                note: Some(reason),
                tip: None,
            }))
            .collect();
        groups.sort_by_key(|g| g.name.to_lowercase());
        Reading::Ok(groups)
    } else if claude.iter().any(|a| matches!(a.reading, Reading::Loading)) {
        Reading::Loading
    } else {
        claude
            .iter()
            .find_map(|a| match &a.reading {
                Reading::Unavailable(r) => Some(Reading::Unavailable(r.clone())),
                _ => None,
            })
            .unwrap_or(Reading::Loading)
    };
    out.push(Account {
        key: "claude".into(),
        provider: Provider::Claude,
        title: None,
        account: None,
        reading,
        fetched_at: ok.iter().filter_map(|(_, a, _)| a.fetched_at).max(),
        error: None,
        note: None,
    });
    out
}

pub fn email_local_part(email: &str) -> String {
    email.split('@').next().unwrap_or(email).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as D;

    #[test]
    fn pace_and_status() {
        let now = Utc::now();
        // Half the window left but only 20% quota left: behind pace.
        let w = Window::new("Semanal", 0.20)
            .resets(Some(now + D::minutes(5040)))
            .length_mins(10_080);
        assert!((w.time_left_fraction(now).unwrap() - 0.5).abs() < 0.01);
        assert_eq!(w.status(now), Status::Warning);
        // 25% left with 26 minutes of 5 hours to go: on pace, so not a warning.
        let on_pace = Window::new("5 horas", 0.25)
            .resets(Some(now + D::minutes(26)))
            .length_mins(300);
        assert_eq!(on_pace.status(now), Status::Ok);
        assert_eq!(Window::new("x", 0.0).status(now), Status::Empty);
        assert_eq!(Window::new("x", 0.08).status(now), Status::Critical);
        assert_eq!(Window::new("x", 0.9).status(now), Status::Ok);
    }

    #[test]
    fn idle_window_has_no_timer() {
        let now = Utc::now();
        let fresh = Window::new("5 horas", 1.0)
            .resets(Some(now + D::minutes(299)))
            .length_mins(300);
        assert!(fresh.idle(now));
        let started = Window::new("5 horas", 1.0)
            .resets(Some(now + D::minutes(88)))
            .length_mins(300);
        assert!(!started.idle(now));
        let used = Window::new("5 horas", 0.9)
            .resets(Some(now + D::minutes(299)))
            .length_mins(300);
        assert!(!used.idle(now));
        // Antigravity reports the epoch for a window whose timer has not started.
        let epoch = Window::new("5 horas", 1.0)
            .resets(DateTime::from_timestamp(0, 0))
            .length_mins(300);
        assert!(epoch.idle(now));
    }

    #[test]
    fn local_part() {
        assert_eq!(email_local_part("someone@example.com"), "someone");
    }
}

#[cfg(test)]
mod limit_tests {
    use super::*;

    fn claude(key: &str, name: &str, rem: f32, at: i64) -> Account {
        Account {
            key: key.into(),
            provider: Provider::Claude,
            title: None,
            account: Some(name.into()),
            reading: Reading::Ok(vec![Group {
                note: None,
                tip: None,
                name: String::new(),
                windows: vec![Window::new("5 horas", rem).length_mins(300)],
            }]),
            fetched_at: DateTime::from_timestamp(at, 0),
            error: None,
            note: None,
        }
    }

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(secs, 0).unwrap()
    }

    #[test]
    fn old_claude_numbers_are_marked() {
        let notes = |accs: &[Account], now: i64| -> Vec<Option<String>> {
            let Reading::Ok(groups) = &merge_claude(accs, at(now))[0].reading else {
                panic!()
            };
            assert!(groups.iter().all(|g| !g.windows.is_empty()));
            groups.iter().map(|g| g.note.clone()).collect()
        };
        let one = [claude("c0", "a", 0.5, 0)];
        // One missed read (the next one lands at about 24 minutes) is not marked.
        assert_eq!(notes(&one, CLAUDE_STALE_SECS - 1), [None]);
        assert_eq!(notes(&one, CLAUDE_STALE_SECS), [Some(STALE.to_string())]);
        // Each account on its own, and a twin folder's newer reading counts for both.
        let accs = [
            claude("c0", "a", 0.5, 0),
            claude("c1", "b", 0.5, 0),
            claude("c2", "b", 0.4, 1000),
        ];
        assert_eq!(
            notes(&accs, CLAUDE_STALE_SECS),
            [Some(STALE.to_string()), None]
        );
    }

    #[test]
    fn claude_accounts_merge_into_one_card() {
        let accs = vec![
            claude("c0", "b", 0.5, 10),
            claude("c1", "a", 0.9, 10),
            claude("c2", "b", 0.4, 20),
        ];
        let out = merge_claude(&accs, at(30));
        assert_eq!(out.len(), 1);
        let Reading::Ok(groups) = &out[0].reading else {
            panic!()
        };
        let names: Vec<_> = groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        // The duplicate keeps its most recent reading.
        assert!((groups[1].windows[0].remaining - 0.4).abs() < 1e-4);
        let rings = out[0].by_period(at(30));
        assert!((rings[0].unwrap().remaining - 0.4).abs() < 1e-4);
        assert!(rings[1].is_none() && rings[2].is_none());
    }

    /// One Claude-like card, one group per entry, built without merging.
    fn card(groups: Vec<(&str, Vec<Window>)>) -> Account {
        Account {
            reading: Reading::Ok(
                groups
                    .into_iter()
                    .map(|(name, windows)| Group {
                        note: None,
                        tip: None,
                        name: name.into(),
                        windows,
                    })
                    .collect(),
            ),
            ..claude("c", "x", 1.0, 0)
        }
    }

    /// A window `rem` full whose reset is `left_mins` away, of a `len_mins` window.
    fn win(label: &str, rem: f32, left_mins: i64, len_mins: u64, now: DateTime<Utc>) -> Window {
        Window::new(label, rem)
            .resets(Some(now + chrono::Duration::minutes(left_mins)))
            .length_mins(len_mins)
    }

    #[test]
    fn rings_follow_the_most_urgent_group_only() {
        let now = at(1_000_000);
        let h = |rem, left| win("5 horas", rem, left, 300, now);
        let w = |rem, left| win("Semanal", rem, left, 10_080, now);
        // First account: 5 h 11% behind pace (amber), weekly 57%
        // on pace (green). Second: 5 h 56% (green), weekly 9% (red).
        let first = vec![h(0.11, 150), w(0.57, 3 * 1440)];
        let second = vec![h(0.56, 120), w(0.09, 3 * 1440)];
        assert_eq!(first[0].status(now), Status::Warning);
        assert_eq!(first[1].status(now), Status::Ok);
        assert_eq!(second[0].status(now), Status::Ok);
        assert_eq!(second[1].status(now), Status::Critical);
        let acc = card(vec![("amber", first), ("red", second)]);
        assert_eq!(acc.ring_group(now).unwrap().name, "red");
        let rings = acc.by_period(now);
        let (outer, middle) = (rings[0].unwrap(), rings[1].unwrap());
        assert!((outer.remaining - 0.56).abs() < 1e-4 && outer.status(now) == Status::Ok);
        assert!((middle.remaining - 0.09).abs() < 1e-4 && middle.status(now) == Status::Critical);
        assert!(rings[2].is_none());
        // Order on the card does not matter.
        let flipped = card(vec![
            ("red", acc.ring_group(now).unwrap().windows.clone()),
            ("amber", vec![h(0.11, 150), w(0.57, 3 * 1440)]),
        ]);
        assert_eq!(flipped.ring_group(now).unwrap().name, "red");
    }

    #[test]
    fn equal_status_goes_to_the_lower_level_then_to_the_first_group() {
        let now = at(1_000_000);
        let h = |rem| win("5 horas", rem, 240, 300, now);
        let w = |rem| win("Semanal", rem, 8000, 10_080, now);
        // Both groups are amber at worst: the one whose worst bar is lower wins.
        let acc = card(vec![
            ("a", vec![h(0.30), w(0.90)]),
            ("b", vec![h(0.20), w(0.95)]),
        ]);
        assert_eq!(acc.windows().next().unwrap().status(now), Status::Warning);
        assert_eq!(acc.ring_group(now).unwrap().name, "b");
        let rings = acc.by_period(now);
        assert!((rings[0].unwrap().remaining - 0.20).abs() < 1e-4);
        assert!((rings[1].unwrap().remaining - 0.95).abs() < 1e-4);
        // A full tie keeps the first group.
        let tie = card(vec![
            ("a", vec![h(0.20), w(0.90)]),
            ("b", vec![h(0.20), w(0.95)]),
        ]);
        assert_eq!(tie.ring_group(now).unwrap().name, "a");
        assert!((tie.by_period(now)[1].unwrap().remaining - 0.90).abs() < 1e-4);
    }

    #[test]
    fn a_ring_exists_only_if_the_chosen_group_has_that_period() {
        let now = at(1_000_000);
        // The urgent group has only a 5 h bar; the calm one has a weekly bar. No weekly ring.
        let acc = card(vec![
            ("urgent", vec![win("5 horas", 0.05, 120, 300, now)]),
            ("calm", vec![win("Semanal", 0.90, 8000, 10_080, now)]),
        ]);
        let rings = acc.by_period(now);
        assert!(rings[0].is_some() && rings[1].is_none() && rings[2].is_none());
        // Groups with no windows (signed out) never lead.
        let down = card(vec![
            ("down", vec![]),
            ("up", vec![win("5 horas", 0.9, 120, 300, now)]),
        ]);
        assert_eq!(down.ring_group(now).unwrap().name, "up");
    }

    #[test]
    fn signed_out_claude_account_stays_on_the_card() {
        let mut out_acc = claude("c0", "me", 0.8, 5);
        out_acc.reading = Reading::Unavailable("login expirado".into());
        // A twin folder of a readable account adds nothing.
        let mut twin = claude("c3", "wife", 0.1, 1);
        twin.reading = Reading::Unavailable("sem conexão".into());
        let accs = vec![out_acc, claude("c1", "wife", 1.0, 10), twin];
        let out = merge_claude(&accs, at(30));
        let Reading::Ok(groups) = &out[0].reading else {
            panic!()
        };
        let names: Vec<_> = groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["me", "wife"]);
        assert_eq!(groups[0].note.as_deref(), Some("login expirado"));
        assert!(groups[0].windows.is_empty() && groups[1].note.is_none());
    }

    #[test]
    fn state_limits() {
        let now = Utc::now();
        assert_eq!(Window::new("x", f32::NAN).remaining, 0.0);
        assert_eq!(Window::new("x", 0.10).status(now), Status::Warning);
        assert_eq!(Window::new("x", 0.099).status(now), Status::Critical);
        assert_eq!(Window::new("x", 0.004).status(now), Status::Empty);
    }
}

#[cfg(test)]
mod fallback_tests {
    use super::*;
    use chrono::Duration as D;

    fn win(label: &str, rem: f32, resets: DateTime<Utc>, mins: u64) -> Window {
        Window::new(label, rem)
            .resets(Some(resets))
            .length_mins(mins)
    }

    /// A card whose last good read was 3 h 20 min ago and whose latest read failed: a 5 h window
    /// that reset an hour ago, a weekly one still counting, and an untouched Argon window.
    fn failed(provider: Provider, now: DateTime<Utc>) -> Account {
        Account {
            key: "k".into(),
            provider,
            title: None,
            account: Some("a".into()),
            reading: Reading::Ok(vec![
                Group {
                    note: None,
                    tip: None,
                    name: "Gemini".into(),
                    windows: vec![
                        win("5 horas", 0.2, now - D::minutes(60), 300),
                        win("Semanal", 0.6, now + D::days(2), 10_080),
                    ],
                },
                Group {
                    note: None,
                    tip: None,
                    name: "Argon".into(),
                    windows: vec![win("5 horas", 1.0, now - D::minutes(60), 300)],
                },
            ]),
            fetched_at: Some(now - D::minutes(200)),
            error: Some("agy não respondeu".into()),
            note: None,
        }
    }

    fn labels(a: &Account) -> Vec<String> {
        let Reading::Ok(groups) = &a.reading else {
            panic!("keeps its numbers")
        };
        groups
            .iter()
            .flat_map(|g| g.windows.iter().map(|w| format!("{}/{}", g.name, w.label)))
            .collect()
    }

    #[test]
    fn a_window_that_reset_stays_as_a_placeholder_awaiting_a_reading() {
        let now = Utc::now();
        let card = &merge_claude(&[failed(Provider::Antigravity, now)], now)[0];
        // The reset 5 h window keeps its place, full and marked, with no reset time to count
        // down to; the weekly one keeps its number; the already-full one is untouched.
        assert_eq!(
            labels(card),
            ["Gemini/5 horas", "Gemini/Semanal", "Argon/5 horas"]
        );
        let ws: Vec<&Window> = card.windows().collect();
        assert!(ws[0].awaiting && ws[0].remaining == 1.0 && ws[0].resets_at.is_none());
        assert!(!ws[1].awaiting && (ws[1].remaining - 0.6).abs() < 1e-4);
        assert!(!ws[2].awaiting);
        assert_eq!(card.error.as_deref(), Some("agy não respondeu"));
        assert_eq!(card.note.as_deref(), Some("há 3h 20m"));
        assert_eq!(card.fetched_at, Some(now - D::minutes(200)));
    }

    #[test]
    fn a_window_awaiting_a_reading_never_counts_towards_the_rings() {
        let now = Utc::now();
        let card = &merge_claude(&[failed(Provider::Antigravity, now)], now)[0];
        // Gemini is the urgent group (0.6 left against a full one), and its 5 h bar is awaiting:
        // no hours ring, only the weekly one.
        let rings = card.by_period(now);
        assert!(rings[Period::Hours as usize].is_none());
        assert!((rings[Period::Week as usize].unwrap().remaining - 0.6).abs() < 1e-4);
    }

    #[test]
    fn a_good_read_is_shown_as_it_came_even_just_after_a_reset() {
        let now = Utc::now();
        let mut a = failed(Provider::Antigravity, now);
        a.error = None;
        // Its re-read is already under way; nothing is hidden meanwhile.
        let card = &merge_claude(&[a], now)[0];
        assert_eq!(card.windows().count(), 3);
    }

    #[test]
    fn nothing_left_after_a_long_failure_shows_the_reason_not_an_empty_card() {
        let now = Utc::now();
        let mut a = failed(Provider::Codex, now);
        a.fetched_at = Some(now - D::days(9));
        let Reading::Ok(groups) = &mut a.reading else {
            panic!()
        };
        groups.truncate(1);
        groups[0].windows.truncate(1);
        let card = &merge_claude(&[a], now)[0];
        assert!(matches!(&card.reading, Reading::Unavailable(r) if r == "agy não respondeu"));
        assert!(card.note.is_none());
    }

    #[test]
    fn a_failed_claude_account_says_so_above_its_numbers() {
        let now = Utc::now();
        let mut b = failed(Provider::Claude, now);
        b.key = "b".into();
        b.account = Some("b".into());
        let mut ok = failed(Provider::Claude, now);
        ok.key = "ok".into();
        ok.error = None;
        ok.fetched_at = Some(now - D::minutes(1));
        let Reading::Ok(groups) = &merge_claude(&[b, ok], now)[0].reading else {
            panic!()
        };
        let by_name = |n: &str| groups.iter().find(|g| g.name == n).unwrap();
        assert_eq!(by_name("b").note.as_deref(), Some("há 3h 20m"));
        // Its reset window stays as a placeholder, next to the weekly one and the full one; the
        // healthy account is untouched.
        assert_eq!(by_name("b").windows.len(), 3);
        assert_eq!(
            by_name("b").windows.iter().filter(|w| w.awaiting).count(),
            1
        );
        // The reason is on hover, as on the other cards.
        assert_eq!(by_name("b").tip.as_deref(), Some("agy não respondeu"));
        assert!(by_name("a").note.is_none() && by_name("a").tip.is_none());
        assert_eq!(by_name("a").windows.len(), 3);
    }

    #[test]
    fn a_claude_account_whose_windows_all_reset_shows_the_reason() {
        let now = Utc::now();
        let mut b = failed(Provider::Claude, now);
        b.reading = Reading::Ok(vec![Group {
            note: None,
            tip: None,
            name: "x".into(),
            windows: vec![win("5 horas", 0.2, now - D::minutes(60), 300)],
        }]);
        let Reading::Ok(groups) = &merge_claude(&[b], now)[0].reading else {
            panic!()
        };
        assert!(groups[0].windows.is_empty());
        assert_eq!(groups[0].note.as_deref(), Some("agy não respondeu"));
        assert_eq!(groups[0].tip.as_deref(), Some("agy não respondeu"));
    }

    #[test]
    fn a_sign_out_shows_the_age_only_and_the_reason_on_hover() {
        let now = Utc::now();
        for why in [
            "sem login — entre no agy",
            "login expirado — entre de novo no Claude Code",
            "sem login do ChatGPT",
        ] {
            let mut a = failed(Provider::Antigravity, now);
            a.error = Some(why.into());
            let card = &merge_claude(&[a], now)[0];
            assert_eq!(card.note.as_deref(), Some("há 3h 20m"), "{why}");
            // The numbers stay: they are the last the account gave.
            assert_eq!(card.windows().count(), 3);
        }
        let mut c = failed(Provider::Claude, now);
        c.error = Some("login expirado — entre de novo no Claude Code".into());
        let Reading::Ok(groups) = &merge_claude(&[c], now)[0].reading else {
            panic!()
        };
        assert_eq!(groups[0].note.as_deref(), Some("há 3h 20m"));
    }

    #[test]
    fn old_numbers_show_their_age_before_any_read_has_failed() {
        let now = Utc::now();
        let mut a = failed(Provider::Codex, now);
        a.error = None;
        a.fetched_at = Some(now - D::minutes(OLD_SECS / 60 - 1));
        assert!(merge_claude(&[a.clone()], now)[0].note.is_none());
        a.fetched_at = Some(now - D::minutes(OLD_SECS / 60));
        let card = &merge_claude(&[a.clone()], now)[0];
        assert_eq!(card.note.as_deref(), Some("há 15 min"));
        // Nothing hidden: this is a launch from the stored reading, not a failure.
        assert_eq!(card.windows().count(), 3);
        assert!(card.error.is_none());
        // Claude has its own, longer rule.
        a.provider = Provider::Claude;
        assert!(merge_claude(&[a], now)[0].note.is_none());
    }

    #[test]
    fn the_age_reads_in_the_largest_two_units() {
        let now = Utc::now();
        let age = |secs: i64| age_note(Some(now - D::seconds(secs)), now);
        assert_eq!(age(10), "há 1 min");
        assert_eq!(age(7 * 60), "há 7 min");
        assert_eq!(age(3 * 3600 + 20 * 60), "há 3h 20m");
        assert_eq!(age(2 * 86_400 + 4 * 3600 + 59), "há 2d 4h");
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;
    use chrono::Duration as D;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_930_000_000, 0).unwrap()
    }

    /// `rem` left, resetting in `left_mins` of a `len_mins` window.
    fn timed(rem: f32, left_mins: i64, len_mins: u64) -> Window {
        Window::new("x", rem)
            .resets(Some(now() + D::minutes(left_mins)))
            .length_mins(len_mins)
    }

    fn account(
        key: &str,
        provider: Provider,
        name: Option<&str>,
        reading: Reading,
        at: i64,
    ) -> Account {
        Account {
            key: key.into(),
            provider,
            title: None,
            account: name.map(Into::into),
            reading,
            fetched_at: Some(now() + D::minutes(at)),
            error: None,
            note: None,
        }
    }

    fn one(windows: Vec<Window>) -> Reading {
        Reading::Ok(vec![Group {
            name: String::new(),
            windows,
            note: None,
            tip: None,
        }])
    }

    #[test]
    fn bar_colours_change_at_their_exact_thresholds() {
        let n = now();
        assert_eq!(Window::new("x", 0.005).status(n), Status::Critical);
        assert_eq!(Window::new("x", 0.0049).status(n), Status::Empty);
        // Near the end of a window, on pace: only the level decides.
        assert_eq!(timed(0.10, 50, 1000).status(n), Status::Ok);
        assert_eq!(timed(0.099, 50, 1000).status(n), Status::Critical);
        // With a timer, falling more than 15 points behind pace warns.
        assert_eq!(timed(0.44, 600, 1000).status(n), Status::Warning);
        assert_eq!(timed(0.46, 600, 1000).status(n), Status::Ok);
        // A low level on pace does not warn while a timer runs.
        assert_eq!(timed(0.20, 300, 1000).status(n), Status::Ok);
        // Without a timer (no reset, or no length), a quarter or less warns.
        assert_eq!(Window::new("x", 0.25).status(n), Status::Warning);
        assert_eq!(Window::new("x", 0.26).status(n), Status::Ok);
        let no_length = Window::new("x", 0.20).resets(Some(n + D::minutes(10)));
        assert_eq!(no_length.status(n), Status::Warning);
    }

    #[test]
    fn a_window_is_idle_only_when_full_and_its_timer_has_not_started() {
        let n = now();
        assert!(Window::new("x", 0.995).idle(n));
        assert!(!Window::new("x", 0.994).idle(n));
        assert!(timed(1.0, 298, 300).idle(n));
        assert!(!timed(1.0, 296, 300).idle(n));
        // A reset already behind it: nothing to count down.
        assert!(timed(1.0, -5, 300).idle(n));
        assert!(!timed(0.9, -5, 300).idle(n));
    }

    #[test]
    fn a_window_up_to_a_day_is_hours_up_to_eight_days_a_week_and_longer_a_month() {
        let p = |mins: u64| Window::new("x", 0.5).length_mins(mins).period();
        assert_eq!(p(300), Period::Hours);
        assert_eq!(p(1440), Period::Hours);
        assert_eq!(p(1441), Period::Week);
        assert_eq!(p(8 * 1440), Period::Week);
        assert_eq!(p(8 * 1440 + 1), Period::Month);
        assert_eq!(Window::new("x", 0.5).period(), Period::Month);
    }

    #[test]
    fn the_age_note_switches_units_at_the_hour_and_the_day() {
        let n = now();
        let age = |mins: i64| age_note(Some(n - D::minutes(mins)), n);
        assert_eq!(age(59), "há 59 min");
        assert_eq!(age(60), "há 1h 0m");
        assert_eq!(age(1439), "há 23h 59m");
        assert_eq!(age(1440), "há 1d 0h");
        // A clock that ran ahead still says a minute, never zero or less.
        assert_eq!(age(-3), "há 1 min");
        assert_eq!(age_note(None, n), "há 0 min");
    }

    #[test]
    fn only_accounts_without_a_subscription_hide_unless_turned_back_on() {
        let gone = account(
            "a",
            Provider::Codex,
            None,
            Reading::Unavailable(INACTIVE.into()),
            0,
        );
        let down = account(
            "b",
            Provider::Codex,
            None,
            Reading::Unavailable("sem conexão".into()),
            0,
        );
        let keys = |shown: &[String]| -> Vec<String> {
            visible(&[gone.clone(), down.clone()], shown)
                .into_iter()
                .map(|a| a.key)
                .collect()
        };
        assert_eq!(keys(&[]), ["b"]);
        assert_eq!(keys(&["a".into()]), ["a", "b"]);
    }

    #[test]
    fn twin_folders_read_at_the_same_moment_keep_the_first_and_the_card_takes_the_newest_time() {
        let accs = [
            account(
                "c1",
                Provider::Claude,
                Some("account-1"),
                one(vec![Window::new("5 horas", 0.5)]),
                10,
            ),
            account(
                "c2",
                Provider::Claude,
                Some("account-1"),
                one(vec![Window::new("5 horas", 0.4)]),
                10,
            ),
            account(
                "c3",
                Provider::Claude,
                Some("account-2"),
                one(vec![Window::new("5 horas", 0.9)]),
                30,
            ),
            account(
                "c4",
                Provider::Claude,
                Some("account-3"),
                Reading::Unavailable("sem login".into()),
                99,
            ),
        ];
        let card = &merge_claude(&accs, now() + D::minutes(31))[0];
        let Reading::Ok(groups) = &card.reading else {
            panic!()
        };
        assert_eq!(groups.len(), 3);
        assert!((groups[0].windows[0].remaining - 0.5).abs() < 1e-6);
        // The card is as new as its newest readable account; one that cannot be read adds no time.
        assert_eq!(card.fetched_at, Some(now() + D::minutes(30)));
    }

    #[test]
    fn a_switched_off_bar_comes_back_only_when_a_window_longer_than_a_day_renews() {
        let n = now();
        let daily = |left| timed(0.5, left, 1440);
        let weekly = |left| timed(0.2, left, 10_080);
        let failed = |windows| Account {
            error: Some("agy não respondeu".into()),
            ..account("agy", Provider::Antigravity, None, one(windows), -10)
        };
        let shown = |windows| -> Vec<(bool, bool)> {
            merge_claude(&[failed(windows)], n)[0]
                .windows()
                .map(|w| (w.off, w.awaiting))
                .collect()
        };
        let off = || Window::new("5 horas", 1.0).length_mins(300).off();
        // A daily window renewing is not the weekly renewal: the bar stays off.
        assert_eq!(
            shown(vec![off(), daily(-1), weekly(600)]),
            [(true, false), (false, true), (false, false)]
        );
        // The week renewing lifts it: its level is unknown until the next read.
        assert_eq!(
            shown(vec![off(), daily(600), weekly(-1)]),
            [(false, true), (false, false), (false, true)]
        );
    }
}

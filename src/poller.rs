//! Background polling. Each source is fetched on its own thread so a slow vendor never delays
//! the others; results land in shared state and wake the UI.

use crate::model::{Account, Period, Provider, Reading};
use crate::prefs::Prefs;
use crate::providers::Source;
use chrono::Utc;
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Shared {
    pub accounts: Vec<Account>,
    pub in_flight: usize,
    /// Sources with a read in progress, and when it started; a source never runs twice at once.
    pub fetching: HashMap<String, Instant>,
    pub last_refresh: Option<chrono::DateTime<Utc>>,
    /// `fetched_at` of each source's last read made here, to tell it from one taken from another
    /// copy of the app or a twin folder.
    own: HashMap<String, chrono::DateTime<Utc>>,
}

pub struct Poller {
    pub shared: Arc<Mutex<Shared>>,
    trigger: Sender<()>,
}

impl Poller {
    /// `discover` lists the accounts; it is asked again on every poll and refresh, so one signed
    /// in while the app runs shows up without a restart.
    pub fn start(
        discover: impl Fn() -> Vec<Source> + Send + 'static,
        every: Duration,
        ctx: eframe::egui::Context,
    ) -> Self {
        let sources = discover();
        let accounts = sources.iter().map(first_account).collect();
        let shared = Arc::new(Mutex::new(Shared {
            accounts,
            ..Default::default()
        }));
        let (trigger, rx) = mpsc::channel();
        let s2 = shared.clone();
        std::thread::Builder::new()
            .name("poller".into())
            .spawn(move || run(sources, discover, every, rx, s2, ctx))
            .expect("spawn poller");
        Self { shared, trigger }
    }

    pub fn refresh(&self) {
        let _ = self.trigger.send(());
    }
}

/// What shows for a source before its first read.
fn first_account(s: &Source) -> Account {
    // Every source starts from its last saved good reading until the fresh one lands, and
    // keeps showing it if that read fails.
    let saved = crate::cache::load(&s.key, s.identity.as_deref());
    account_from(s, saved, |groups, at, id| {
        crate::fit::observe(s.provider, id, None, groups, at);
    })
}

/// The account `saved` shows; `learn` marks its weekly bars (`fit::observe`).
fn account_from(
    s: &Source,
    saved: Option<crate::cache::Stored>,
    learn: impl FnOnce(&mut Vec<crate::model::Group>, chrono::DateTime<Utc>, Option<&str>),
) -> Account {
    let (reading, fetched_at, account) = match saved {
        Some((mut groups, at, who, id)) => {
            // The weekly bars of the stored reading say what they hold from the first frame, if
            // it tells whose account it was.
            learn(&mut groups, at, id.as_deref());
            (Reading::Ok(groups), Some(at), who)
        }
        None => (Reading::Loading, None, None),
    };
    Account {
        key: s.key.clone(),
        provider: s.provider,
        title: None,
        account: account.or_else(|| s.account.clone()),
        reading,
        fetched_at,
        error: None,
        note: None,
    }
}

/// Take the sources that showed up since the app started. None is ever dropped here.
fn add_new(sources: &mut Vec<Source>, found: Vec<Source>, shared: &Mutex<Shared>) {
    for src in found {
        if !sources.iter().any(|s| s.key == src.key) {
            let account = first_account(&src);
            shared.lock().unwrap().accounts.push(account);
            sources.push(src);
        }
    }
}

fn run(
    mut sources: Vec<Source>,
    discover: impl Fn() -> Vec<Source>,
    every: Duration,
    rx: Receiver<()>,
    shared: Arc<Mutex<Shared>>,
    ctx: eframe::egui::Context,
) {
    let mut last_run: HashMap<String, Instant> = HashMap::new();
    let mut manual = false;
    loop {
        add_new(&mut sources, discover(), &shared);
        if manual {
            // The Refresh button also beats a backoff.
            crate::providers::lift_pauses();
        }
        // Read on every pass, so the window and the background copy obey a change at once.
        // Tests keep clear of the user's own choice.
        let chosen = (!cfg!(test)).then(|| Prefs::load().refresh_mins).flatten();
        {
            let mut s = shared.lock().unwrap();
            s.last_refresh = Some(Utc::now());
            expire_stuck(&mut s, Instant::now());
        }
        for src in &sources {
            // A reading is a shared fact: take a fresher one another copy of the app saved, or
            // one a sibling folder signed in to the same account made, before asking the vendor.
            if src.remember && !shared.lock().unwrap().fetching.contains_key(&src.key) {
                let saved = crate::cache::load(&src.key, src.identity.as_deref());
                adopt_saved(&shared, src, saved, |groups, at, id| {
                    crate::fit::observe(src.provider, id, None, groups, at);
                });
            }
            adopt_twin(&mut shared.lock().unwrap(), src);
            // A twin folder already asking for the same account answers for this one too.
            if twin_fetching(&shared.lock().unwrap(), src) {
                continue;
            }
            // A manual refresh skips the minimum interval for accounts still without data
            // (e.g. right after signing in again); the providers' own backoff still applies.
            let has_data = || {
                shared
                    .lock()
                    .unwrap()
                    .accounts
                    .iter()
                    .any(|a| a.key == src.key && matches!(a.reading, Reading::Ok(_)))
            };
            // A window whose reset time has just passed is read again at once, instead of
            // showing the old numbers until the minimum interval runs out.
            let reset_passed = || {
                let now = Utc::now();
                // A failed try leaves the reading old; it still counts, or a source that cannot
                // be read would be tried on every tick.
                let tried = last_run
                    .get(&src.key)
                    .and_then(|at| chrono::Duration::from_std(at.elapsed()).ok())
                    .map(|ago| now - ago);
                shared
                    .lock()
                    .unwrap()
                    .accounts
                    .iter()
                    .any(|a| a.key == src.key && just_reset(a, tried, now))
            };
            // How old a reading taken from another copy or a twin folder is. Our own reads are
            // timed from their start (`last_run`): timed from their end as well, each pace would
            // stretch by the time the read takes.
            let others_age = || {
                let s = shared.lock().unwrap();
                s.accounts
                    .iter()
                    .filter(|a| a.key == src.key && matches!(a.reading, Reading::Ok(_)))
                    .filter_map(|a| a.fetched_at)
                    .find(|t| s.own.get(&src.key) != Some(t))
                    .map(|t| (Utc::now() - t).num_seconds())
            };
            // The last read failed, so the numbers shown are old: ask again sooner than the usual
            // pace (the provider's own backoff still spaces the tries), and let Refresh through
            // even though the old numbers count as data.
            let failed = || {
                shared
                    .lock()
                    .unwrap()
                    .accounts
                    .iter()
                    .any(|a| a.key == src.key && a.error.is_some())
            };
            let paced = src.min_interval.is_some();
            let mut min = pace(src, every, chosen, &shared.lock().unwrap().accounts);
            if failed() {
                min = min.min(CLAUDE_FLOOR_SECS);
            }
            let tried = last_run.get(&src.key).map(Instant::elapsed);
            let read = paced.then(others_age).flatten();
            if fresh(tried, read, min)
                && (!manual || (paced && has_data() && !failed()))
                && !reset_passed()
            {
                continue;
            }
            if spawn_fetch(src.clone(), shared.clone(), ctx.clone()) {
                last_run.insert(src.key.clone(), Instant::now());
            }
        }
        if window_visible() {
            ctx.request_repaint();
        }
        // Wait until a source is due, one interval at most, or for a manual refresh.
        let dues = sources.iter().filter_map(|src| {
            let at = last_run.get(&src.key)?;
            let secs = pace(src, every, chosen, &shared.lock().unwrap().accounts);
            Some(*at + Duration::from_secs(secs))
        });
        match rx.recv_timeout(next_wake(dues, Instant::now(), every)) {
            Ok(()) => manual = true,
            Err(mpsc::RecvTimeoutError::Timeout) => manual = false,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        // Collapse a burst of clicks into one refresh.
        while rx.try_recv().is_ok() {}
    }
}

/// Seconds between reads of `src`; one with no pace of its own is read once per interval.
fn pace(src: &Source, every: Duration, chosen: Option<u32>, accounts: &[Account]) -> u64 {
    src.min_interval.map_or(every.as_secs(), |own| {
        let own = if src.provider == Provider::Claude && low(accounts, &src.key) {
            own.min(CLAUDE_LOW_SECS)
        } else {
            own
        };
        interval(src.provider, own, chosen)
    })
}

/// Whether the account's five-hour quota has less than a fifth left. Rounded to a tenth of a
/// percent, so that 80% used (0.19999999 left as an `f32`) is not under it.
fn low(accounts: &[Account], key: &str) -> bool {
    accounts
        .iter()
        .filter(|a| a.key == key)
        .flat_map(Account::windows)
        .any(|w| w.period() == Period::Hours && (w.remaining * 1000.0).round() < 200.0)
}

/// Whether a source was tried here, or read by someone else, under `min` seconds ago.
fn fresh(tried: Option<Duration>, others_age: Option<i64>, min: u64) -> bool {
    tried.is_some_and(|ago| ago < Duration::from_secs(min))
        || others_age.is_some_and(|secs| secs < min as i64)
}

/// How long to sleep: until the next source is due, never longer than `every`. A source already
/// overdue is being read or waits on another reader, so it waits for the regular pass.
fn next_wake(dues: impl Iterator<Item = Instant>, now: Instant, every: Duration) -> Duration {
    dues.filter(|due| *due > now)
        .map(|due| due - now)
        .fold(every, Duration::min)
}

/// The least time between Claude reads. Each one asks Anthropic for the usage and starts a
/// process of about 300 MB; asking every minute has been rate-limited before.
const CLAUDE_FLOOR_SECS: u64 = 2 * 60;
/// How often Claude is read while its five-hour quota is under a fifth, to follow it closely.
/// Only its own pace: an interval chosen in Settings holds.
const CLAUDE_LOW_SECS: u64 = 4 * 60;
/// The most: the longest interval Settings offers.
const CLAUDE_CEILING_SECS: u64 = 20 * 60;

/// Seconds between reads of a source whose own pace is `own`, given the chosen minutes. Only
/// Claude follows the choice, faster or slower than its own pace, between its floor and
/// ceiling: the other slow source keeps reading every minute.
fn interval(provider: Provider, own: u64, chosen: Option<u32>) -> u64 {
    match chosen {
        Some(mins) if provider == Provider::Claude => {
            (u64::from(mins) * 60).clamp(CLAUDE_FLOOR_SECS, CLAUDE_CEILING_SECS)
        }
        _ => own,
    }
}

fn window_visible() -> bool {
    #[cfg(windows)]
    {
        crate::tray::is_visible()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// How long after a reset the old reading still counts as stale: the vendor may take a few
/// seconds to report the new window, so a read that lands too early gets more tries.
const RESET_GRACE_SECS: i64 = 30;

/// Whether one of the account's windows reset after its last reading and last try, within the
/// grace period.
fn just_reset(
    a: &Account,
    tried: Option<chrono::DateTime<Utc>>,
    now: chrono::DateTime<Utc>,
) -> bool {
    let (Reading::Ok(groups), Some(fetched)) = (&a.reading, a.fetched_at) else {
        return false;
    };
    let latest = tried.map_or(fetched, |t| t.max(fetched));
    groups
        .iter()
        .flat_map(|g| &g.windows)
        .filter_map(|w| w.resets_at)
        .any(|at| at <= now && latest < at + chrono::Duration::seconds(RESET_GRACE_SECS))
}

/// Longest a read may hold its lease before another copy assumes it died.
const LEASE_TTL: Duration = Duration::from_secs(120);

/// Take the reading another copy of the app saved for `src`, when it is newer than ours.
/// `learn` marks its weekly bars (`fit::observe`).
fn adopt_saved(
    shared: &Mutex<Shared>,
    src: &Source,
    saved: Option<crate::cache::Stored>,
    learn: impl FnOnce(&mut Vec<crate::model::Group>, chrono::DateTime<Utc>, Option<&str>),
) {
    let Some((mut groups, at, who, id)) = saved else {
        return;
    };
    let newer = |s: &Shared| {
        s.accounts
            .iter()
            .find(|a| a.key == src.key)
            .is_some_and(|acc| {
                !matches!(acc.reading, Reading::Ok(_)) || acc.fetched_at.is_none_or(|t| t < at)
            })
    };
    if !newer(&shared.lock().unwrap()) {
        return;
    }
    // Learning reads and writes a file another copy may hold: never with the lock the window's
    // frame needs.
    learn(&mut groups, at, id.as_deref());
    let mut s = shared.lock().unwrap();
    // A read of our own may have landed meanwhile.
    if !newer(&s) {
        return;
    }
    let Some(acc) = s.accounts.iter_mut().find(|a| a.key == src.key) else {
        return;
    };
    acc.reading = Reading::Ok(groups);
    acc.fetched_at = Some(at);
    acc.error = None;
    if who.is_some() {
        acc.account = who;
    }
}

/// Folders signed in to the same account share one reading: take a twin's when it is newer, so
/// only one of them asks the vendor.
fn adopt_twin(s: &mut Shared, src: &Source) {
    let Some(me) = s.accounts.iter().position(|a| a.key == src.key) else {
        return;
    };
    let (name, provider, mine) = {
        let a = &s.accounts[me];
        (a.account.clone(), a.provider, a.fetched_at)
    };
    let Some(name) = name else { return };
    let twin = s
        .accounts
        .iter()
        .filter(|a| a.key != src.key && a.provider == provider)
        .filter(|a| a.account.as_deref() == Some(name.as_str()))
        .filter(|a| matches!(a.reading, Reading::Ok(_)))
        .filter(|a| a.fetched_at.is_some_and(|t| mine.is_none_or(|m| m < t)))
        .max_by_key(|a| a.fetched_at)
        .map(|a| (a.reading.clone(), a.fetched_at, a.error.clone()));
    if let Some((reading, at, error)) = twin {
        let acc = &mut s.accounts[me];
        acc.reading = reading;
        acc.fetched_at = at;
        acc.error = error;
    }
}

/// Whether another folder signed in to the same account is being read right now.
fn twin_fetching(s: &Shared, src: &Source) -> bool {
    let Some(me) = s.accounts.iter().find(|a| a.key == src.key) else {
        return false;
    };
    let Some(name) = &me.account else {
        return false;
    };
    s.accounts.iter().any(|a| {
        a.key != src.key
            && a.provider == me.provider
            && a.account.as_ref() == Some(name)
            && s.fetching.contains_key(&a.key)
    })
}

/// A read that has not come back after this long is treated as dead. Every fetch has its own
/// shorter timeout, so only a hung one gets here; without this its source would never be read
/// again, nor take the readings other copies save (the phone feed froze this way, 19/11/2026).
const STUCK_AFTER: Duration = Duration::from_secs(180);

/// Forget reads stuck past `STUCK_AFTER`, so their sources are read again.
fn expire_stuck(s: &mut Shared, now: Instant) {
    let before = s.fetching.len();
    s.fetching
        .retain(|_, started| now.duration_since(*started) < STUCK_AFTER);
    s.in_flight = s.in_flight.saturating_sub(before - s.fetching.len());
}

/// Ends the read that started at `started`, unless it was expired and a newer one took its place.
fn finish(s: &mut Shared, key: &str, started: Instant) {
    if s.fetching.get(key) == Some(&started) {
        s.fetching.remove(key);
        s.in_flight = s.in_flight.saturating_sub(1);
    }
}

/// Start one read of `src` unless one is already running here or in another copy of the app.
/// Returns whether it started.
fn spawn_fetch(src: Source, shared: Arc<Mutex<Shared>>, ctx: eframe::egui::Context) -> bool {
    let lease = if src.remember {
        match crate::cache::lease(&src.key, LEASE_TTL) {
            Some(l) => Some(l),
            None => return false,
        }
    } else {
        None
    };
    let started_at = Instant::now();
    {
        let mut s = shared.lock().unwrap();
        if s.fetching.contains_key(&src.key) {
            return false;
        }
        s.fetching.insert(src.key.clone(), started_at);
        s.in_flight += 1;
    }
    let started = std::thread::Builder::new()
        .name(format!("fetch-{}", src.key))
        .spawn({
            let shared = shared.clone();
            let src = src.clone();
            move || {
                let mut result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (src.fetch)()))
                        .unwrap_or_else(|_| Err("resposta inesperada".into()));
                if let Ok(f) = &mut result {
                    let account = f.account.as_deref().or(src.account.as_deref());
                    crate::usagelog::record(src.provider, account, f);
                    learn_fresh(&src, f, Utc::now(), crate::fit::observe);
                }
                // Every good reading is kept, for the next launch and for a read that fails.
                if let Ok(f) = &result {
                    crate::cache::save(&src.key, &f.groups, f.account.as_deref(), f.id.as_deref());
                }
                drop(lease);
                let mut s = shared.lock().unwrap();
                finish(&mut s, &src.key, started_at);
                apply(&mut s, &src, result);
                drop(s);
                if window_visible() {
                    ctx.request_repaint();
                }
            }
        });
    if started.is_err() {
        let mut s = shared.lock().unwrap();
        finish(&mut s, &src.key, started_at);
        return false;
    }
    true
}

/// Mark a fresh reading's weekly bars with `learn` (`fit::observe`): under the account the
/// reading itself names, never under a label, and with the plan it names.
fn learn_fresh(
    src: &Source,
    f: &mut crate::providers::Fetched,
    at: chrono::DateTime<Utc>,
    learn: impl FnOnce(
        Provider,
        Option<&str>,
        Option<&str>,
        &mut [crate::model::Group],
        chrono::DateTime<Utc>,
    ),
) {
    learn(
        src.provider,
        f.id.as_deref(),
        f.plan.as_deref(),
        &mut f.groups,
        at,
    );
}

fn apply(s: &mut Shared, src: &Source, result: Result<crate::providers::Fetched, String>) {
    let pos = s.accounts.iter().position(|a| a.key == src.key);
    match result {
        Ok(f) => {
            let acc = match pos {
                Some(i) => &mut s.accounts[i],
                // An optional account hidden earlier comes back once it reads again.
                None => {
                    s.accounts.push(Account {
                        key: src.key.clone(),
                        provider: src.provider,
                        title: None,
                        account: None,
                        reading: Reading::Loading,
                        fetched_at: None,
                        error: None,
                        note: None,
                    });
                    s.accounts.last_mut().unwrap()
                }
            };
            acc.reading = Reading::Ok(f.groups);
            acc.account = f.account.or_else(|| src.account.clone());
            acc.title = f.title;
            let now = Utc::now();
            acc.fetched_at = Some(now);
            acc.error = None;
            s.own.insert(src.key.clone(), now);
        }
        Err(e) => {
            let inactive = e == crate::providers::INACTIVE;
            let i = match pos {
                Some(i) => i,
                // Listed even if it was gone, so the menu can offer to show it.
                None if inactive => {
                    // Under the shared lock: nothing learnt here, it only lists the account.
                    let saved = crate::cache::load(&src.key, src.identity.as_deref());
                    s.accounts.push(account_from(src, saved, |_, _, _| {}));
                    s.accounts.len() - 1
                }
                None => return,
            };
            let transient = crate::providers::is_transient(&e);
            let acc = &mut s.accounts[i];
            let has_numbers = matches!(acc.reading, Reading::Ok(_));
            if transient && acc.inactive() {
                // An account that hid itself stays hidden through a passing failure.
            } else if inactive {
                acc.reading = Reading::Unavailable(e);
                acc.error = None;
                // When it was found out: only a newer reading of a twin folder replaces it.
                acc.fetched_at = Some(Utc::now());
            } else if src.optional && !transient {
                s.accounts.remove(i);
            } else if has_numbers {
                // Whatever the failure, the last good reading stays: its age and the failed
                // read are said on the card, and `fetched_at` keeps the time it was read.
                acc.error = Some(e);
            } else {
                // Never read: nothing to show but the reason.
                acc.reading = Reading::Unavailable(e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_30_second_source_is_read_every_30_seconds() {
        let secs = Duration::from_secs;
        let every = secs(20);
        // Read at `start`; the loop's regular pass at 20 s leaves it alone and sleeps only the
        // 10 s left, then it is due.
        let start = Instant::now();
        assert!(fresh(Some(secs(20)), None, 30));
        let wait = next_wake([start + secs(30)].into_iter(), start + secs(20), every);
        assert_eq!(wait, secs(10));
        assert!(!fresh(Some(secs(30)), None, 30));
        // A reading taken from another copy still counts.
        assert!(fresh(Some(secs(30)), Some(5), 30));
        // Never past the regular interval, and an overdue source waits for it.
        assert_eq!(
            next_wake([start + secs(720)].into_iter(), start, every),
            every
        );
        assert_eq!(
            next_wake([start].into_iter(), start + secs(1), every),
            every
        );
    }

    use super::*;
    use crate::model::{Group, Window};
    use crate::providers::Fetched;

    fn source(optional: bool) -> Source {
        Source {
            key: "k".into(),
            provider: Provider::Claude,
            fetch: Arc::new(|| Err("x".into())),
            min_interval: None,
            optional,
            remember: false,
            account: Some("~/.claude".into()),
            identity: None,
        }
    }

    fn ok() -> Result<Fetched, String> {
        Ok(Fetched {
            groups: vec![Group {
                note: None,
                tip: None,
                name: String::new(),
                windows: vec![Window::new("5 horas", 0.5)],
            }],
            account: None,
            title: None,
            id: None,
            plan: None,
        })
    }

    fn shared_with(src: &Source) -> Shared {
        let mut s = Shared::default();
        s.accounts.push(Account {
            key: src.key.clone(),
            provider: src.provider,
            title: None,
            account: None,
            reading: Reading::Loading,
            fetched_at: None,
            error: None,
            note: None,
        });
        s
    }

    #[test]
    fn readings_are_learnt_from_under_their_own_account_id_and_plan_only() {
        // A fresh reading: its id and plan, never the folder's label or the account's name.
        let src = source(false);
        let mut f = ok().unwrap();
        f.account = Some("name".into());
        f.id = Some("0123abcd".into());
        f.plan = Some("plus".into());
        let mut seen = None;
        learn_fresh(&src, &mut f, Utc::now(), |p, id, plan, _, _| {
            seen = Some((p, id.map(str::to_string), plan.map(str::to_string)));
        });
        let want = (src.provider, Some("0123abcd".into()), Some("plus".into()));
        assert_eq!(seen, Some(want));
        f.id = None;
        learn_fresh(&src, &mut f, Utc::now(), |_, id, _, _, _| {
            assert_eq!(id, None);
        });
        // A stored reading at launch: the id it was saved with.
        let at = Utc::now();
        let saved = (
            ok().unwrap().groups,
            at,
            Some("name".into()),
            Some("4567ef".into()),
        );
        let mut seen = None;
        let acc = account_from(&src, Some(saved), |_, when, id| {
            seen = Some((when, id.map(str::to_string)));
        });
        assert_eq!(seen, Some((at, Some("4567ef".into()))));
        assert_eq!(acc.account.as_deref(), Some("name"));
        let saved = (ok().unwrap().groups, at, Some("name".into()), None);
        account_from(&src, Some(saved), |_, _, id| assert_eq!(id, None));
    }

    #[test]
    fn a_reading_from_another_copy_is_learnt_from_without_holding_the_shared_lock() {
        // The window's frame takes the shared lock; learning may wait on the other copy's file
        // lock, so it must happen with the shared lock free.
        let src = source(false);
        let shared = Mutex::new(shared_with(&src));
        let groups = ok().unwrap().groups;
        let at = Utc::now();
        let mut seen = None;
        adopt_saved(
            &shared,
            &src,
            Some((groups, at, None, Some("0123abcd".into()))),
            |_, when, id| seen = Some((shared.try_lock().is_ok(), when, id.map(str::to_string))),
        );
        assert_eq!(seen, Some((true, at, Some("0123abcd".into()))));
        let s = shared.lock().unwrap();
        assert!(matches!(s.accounts[0].reading, Reading::Ok(_)));
        assert_eq!(s.accounts[0].fetched_at, Some(at));
        drop(s);
        // An older reading than ours is left alone, and not learnt from.
        let mut called = false;
        let older = (
            ok().unwrap().groups,
            at - chrono::Duration::minutes(5),
            None,
            None,
        );
        adopt_saved(&shared, &src, Some(older), |_, _, _| called = true);
        assert!(!called);
        assert_eq!(shared.lock().unwrap().accounts[0].fetched_at, Some(at));
    }

    #[test]
    fn a_stuck_read_expires_and_its_late_end_leaves_the_new_read_alone() {
        let mut s = Shared::default();
        let old = Instant::now();
        s.fetching.insert("k".into(), old);
        s.in_flight = 1;
        expire_stuck(&mut s, old + STUCK_AFTER - Duration::from_secs(1));
        assert!(s.fetching.contains_key("k"));
        expire_stuck(&mut s, old + STUCK_AFTER);
        assert!(s.fetching.is_empty());
        assert_eq!(s.in_flight, 0);

        let new = old + STUCK_AFTER;
        s.fetching.insert("k".into(), new);
        s.in_flight = 1;
        finish(&mut s, "k", old);
        assert_eq!(s.fetching.get("k"), Some(&new));
        assert_eq!(s.in_flight, 1);
        finish(&mut s, "k", new);
        assert!(s.fetching.is_empty());
        assert_eq!(s.in_flight, 0);
    }

    #[test]
    fn a_failed_read_keeps_the_last_good_reading() {
        let src = source(false);
        let mut s = shared_with(&src);
        apply(&mut s, &src, ok());
        let read_at = s.accounts[0].fetched_at;
        for why in [
            crate::providers::status_error(429),
            "login expirado — abra o agente para renovar".to_string(),
            "agy não respondeu".to_string(),
        ] {
            apply(&mut s, &src, Err(why.clone()));
            let acc = &s.accounts[0];
            assert_eq!(acc.windows().count(), 1, "{why}");
            assert_eq!(acc.error.as_deref(), Some(why.as_str()));
            // A failed read does not make the old numbers look newer.
            assert!(read_at.is_some() && acc.fetched_at == read_at);
            assert_eq!(acc.account.as_deref(), Some("~/.claude"));
        }
        // The next good read replaces them and clears the failure.
        apply(&mut s, &src, ok());
        assert!(s.accounts[0].error.is_none() && s.accounts[0].fetched_at > read_at);
    }

    #[test]
    fn only_an_account_never_read_has_no_data() {
        let src = source(false);
        let mut s = shared_with(&src);
        apply(&mut s, &src, Err("agy não respondeu".into()));
        assert!(matches!(&s.accounts[0].reading,
            Reading::Unavailable(r) if r == "agy não respondeu"));
        assert!(s.accounts[0].error.is_none());
    }

    #[test]
    fn a_launch_starts_from_the_stored_reading_and_keeps_it_when_the_read_fails() {
        let src = source(false);
        let read_at = Utc::now() - chrono::Duration::hours(3);
        let stored = ok().unwrap().groups;
        let mut s = Shared::default();
        s.accounts.push(account_from(
            &src,
            Some((stored, read_at, Some("acct-a".into()), None)),
            |_, _, _| {},
        ));
        // At once, with no failure to report yet.
        let acc = &s.accounts[0];
        assert_eq!(acc.windows().count(), 1);
        assert!(acc.error.is_none() && acc.fetched_at == Some(read_at));
        assert_eq!(acc.account.as_deref(), Some("acct-a"));
        apply(&mut s, &src, Err("agy não respondeu".into()));
        let acc = &s.accounts[0];
        assert_eq!(acc.windows().count(), 1);
        assert_eq!(acc.error.as_deref(), Some("agy não respondeu"));
        assert_eq!(acc.fetched_at, Some(read_at));
        // Nothing stored and nothing read: loading, as before.
        let fresh = account_from(&src, None, |_, _, _| {});
        assert!(matches!(fresh.reading, Reading::Loading));
    }

    #[test]
    fn a_newer_reading_from_another_copy_clears_the_failure() {
        let mut src = source(false);
        src.remember = true;
        let mut s = shared_with(&src);
        apply(&mut s, &src, ok());
        apply(&mut s, &src, Err("agy não respondeu".into()));
        assert!(s.accounts[0].error.is_some());
        let mut twin = src.clone();
        twin.key = "twin".into();
        s.accounts.push(Account {
            key: twin.key.clone(),
            account: Some("~/.claude".into()),
            fetched_at: Some(Utc::now() + chrono::Duration::seconds(5)),
            error: None,
            note: None,
            ..s.accounts[0].clone()
        });
        adopt_twin(&mut s, &src);
        assert!(s.accounts[0].error.is_none());
    }

    #[test]
    fn passed_reset_counts_as_stale_for_a_while() {
        let now = Utc::now();
        let d = chrono::Duration::seconds;
        let acc = |fetched, resets| Account {
            key: "k".into(),
            provider: Provider::Claude,
            title: None,
            account: None,
            reading: Reading::Ok(vec![Group {
                note: None,
                tip: None,
                name: String::new(),
                windows: vec![Window::new("5 horas", 0.2).resets(Some(resets))],
            }]),
            fetched_at: Some(fetched),
            error: None,
            note: None,
        };
        // Read before the reset, reset now behind us: stale.
        assert!(just_reset(&acc(now - d(300), now - d(10)), None, now));
        // Reset still ahead: fresh.
        assert!(!just_reset(&acc(now - d(300), now + d(10)), None, now));
        // Read well after the reset (the vendor kept the old window): stop retrying.
        assert!(!just_reset(&acc(now - d(5), now - d(200)), None, now));
        // A failed try well after the reset stops the retries too; an early one does not.
        let failing = acc(now - d(900), now - d(200));
        assert!(!just_reset(&failing, Some(now - d(5)), now));
        assert!(just_reset(&failing, Some(now - d(199)), now));
    }

    #[test]
    fn claude_is_read_more_often_while_under_a_fifth_of_five_hours_is_left() {
        let mut src = source(false);
        src.min_interval = Some(720);
        let mut s = shared_with(&src);
        let every = Duration::from_secs(60);
        let five_hours = |used: f32| Window::new("5 horas", 1.0 - used / 100.0).length_mins(300);
        let mut secs = |windows: Vec<Window>, chosen| {
            s.accounts[0].reading = Reading::Ok(vec![Group {
                note: None,
                tip: None,
                name: String::new(),
                windows,
            }]);
            pace(&src, every, chosen, &s.accounts)
        };
        assert_eq!(secs(vec![five_hours(79.0)], None), 720);
        assert_eq!(secs(vec![five_hours(80.0)], None), 720);
        assert_eq!(secs(vec![five_hours(81.0)], None), 240);
        // Back above a fifth once the window resets.
        assert_eq!(secs(vec![five_hours(0.0)], None), 720);
        // A low week alone changes nothing.
        let week = Window::new("Semanal", 0.05).length_mins(10_080);
        assert_eq!(secs(vec![five_hours(10.0), week], None), 720);
        // An interval chosen in Settings holds, slower or faster.
        assert_eq!(secs(vec![five_hours(90.0)], Some(15)), 900);
        assert_eq!(secs(vec![five_hours(90.0)], Some(2)), 120);
        // A hidden account (inactive or signed out) has no numbers to run low.
        s.accounts[0].reading = Reading::Unavailable(crate::providers::INACTIVE.into());
        assert_eq!(pace(&src, every, None, &s.accounts), 720);
    }

    #[test]
    fn the_chosen_interval_moves_claude_between_its_floor_and_ceiling() {
        let claude = |chosen| interval(Provider::Claude, 720, chosen);
        assert_eq!(claude(None), 720);
        assert_eq!(claude(Some(5)), 300);
        assert_eq!(claude(Some(10)), 600);
        // Slower than its own 12 minutes, when asked.
        assert_eq!(claude(Some(15)), 900);
        assert_eq!(claude(Some(20)), 1200);
        // Values written by hand are held at the floor and the ceiling.
        assert_eq!(claude(Some(1)), CLAUDE_FLOOR_SECS);
        assert_eq!(claude(Some(0)), CLAUDE_FLOOR_SECS);
        assert_eq!(claude(Some(60)), CLAUDE_CEILING_SECS);
        assert_eq!(interval(Provider::Antigravity, 60, Some(2)), 60);
        assert_eq!(interval(Provider::Antigravity, 60, Some(20)), 60);
    }

    #[test]
    fn hidden_optional_account_comes_back() {
        let src = source(true);
        let mut s = shared_with(&src);
        apply(&mut s, &src, Err("não conectado".into()));
        assert!(s.accounts.is_empty());
        apply(&mut s, &src, ok());
        assert_eq!(s.accounts.len(), 1);
    }

    #[test]
    fn inactive_subscription_hides_until_turned_on_or_read_again() {
        use crate::model::{merge_claude, visible};
        for optional in [false, true] {
            let src = source(optional);
            let mut s = shared_with(&src);
            apply(&mut s, &src, ok());
            apply(&mut s, &src, Err(crate::providers::INACTIVE.into()));
            // Hidden on its own, and a passing failure changes nothing.
            apply(&mut s, &src, Err(crate::providers::status_error(429)));
            assert!(s.accounts[0].inactive());
            assert!(visible(&s.accounts, &[]).is_empty());
            // Turned back on: no data and the reason, none of the old numbers.
            let on = visible(&s.accounts, std::slice::from_ref(&src.key));
            let card = &merge_claude(&on, Utc::now())[0];
            assert!(matches!(&card.reading,
                Reading::Unavailable(r) if r == crate::providers::INACTIVE));
            assert_eq!(card.windows().count(), 0);
            // Beside an account that reads, it keeps its place on the card and says both.
            let mut two = on.clone();
            two.push(Account {
                key: "other".into(),
                account: Some("other".into()),
                reading: Reading::Ok(ok().unwrap().groups),
                ..on[0].clone()
            });
            let Reading::Ok(groups) = &merge_claude(&two, Utc::now())[0].reading else {
                panic!("one account reads");
            };
            let gone = groups.iter().find(|g| g.windows.is_empty()).unwrap();
            assert_eq!(gone.note.as_deref(), Some("sem dados · assinatura inativa"));
            apply(&mut s, &src, ok());
            assert_eq!(visible(&s.accounts, &[]).len(), 1);
        }
        // An extra account removed earlier is listed again once it is known to be inactive.
        let src = source(true);
        let mut s = Shared::default();
        apply(&mut s, &src, Err(crate::providers::INACTIVE.into()));
        assert!(s.accounts[0].inactive());
    }

    #[test]
    fn old_numbers_stay_however_long_reads_keep_failing() {
        for provider in [Provider::Claude, Provider::Codex, Provider::Antigravity] {
            let mut src = source(false);
            src.provider = provider;
            let mut s = shared_with(&src);
            apply(&mut s, &src, ok());
            s.accounts[0].fetched_at = Some(Utc::now() - chrono::Duration::days(2));
            apply(&mut s, &src, Err("resposta inesperada".into()));
            assert!(matches!(s.accounts[0].reading, Reading::Ok(_)));
            assert!(s.accounts[0].error.is_some());
        }
    }

    #[test]
    fn an_extra_account_that_cannot_be_read_still_goes_away() {
        let src = source(true);
        let mut s = shared_with(&src);
        apply(&mut s, &src, ok());
        apply(&mut s, &src, Err("não conectado".into()));
        assert!(s.accounts.is_empty());
    }

    #[test]
    fn an_account_added_later_appears_on_refresh_and_on_the_timer() {
        let named = |key: &str| {
            let mut src = source(false);
            src.key = key.into();
            src.fetch = Arc::new(ok);
            src
        };
        for manual in [false, true] {
            let found = Arc::new(Mutex::new(vec!["one"]));
            let every = if manual {
                Duration::from_secs(3600)
            } else {
                Duration::from_millis(10)
            };
            let poller = Poller::start(
                {
                    let found = found.clone();
                    move || found.lock().unwrap().iter().map(|k| named(k)).collect()
                },
                every,
                eframe::egui::Context::default(),
            );
            let read = || {
                let s = poller.shared.lock().unwrap();
                let ok = s
                    .accounts
                    .iter()
                    .filter(|a| matches!(a.reading, Reading::Ok(_)));
                (s.accounts.len(), ok.count())
            };
            wait_for(&|| read() == (1, 1));
            found.lock().unwrap().push("two");
            if manual {
                poller.refresh();
            }
            wait_for(&|| read() == (2, 2));
            // Found again and again, added once; gone from the list, still kept.
            found.lock().unwrap().remove(0);
            if manual {
                poller.refresh();
            }
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(read(), (2, 2));
        }
    }

    fn wait_for(done: &dyn Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < end, "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Runs the real polling loop: a hidden account must still be read, by the timer and by a
    /// manual refresh, and return with the first good reading.
    #[test]
    fn a_hidden_account_is_still_read_and_returns() {
        let refused = [
            (false, crate::providers::INACTIVE),
            (true, "login expirado — entre de novo no Claude Code"),
        ];
        for (optional, why) in refused {
            for manual in [false, true] {
                let answer = Arc::new(Mutex::new(Err(why.to_string())));
                let reads = Arc::new(Mutex::new(0));
                let mut src = source(optional);
                src.fetch = Arc::new({
                    let (answer, reads) = (answer.clone(), reads.clone());
                    move || {
                        *reads.lock().unwrap() += 1;
                        answer.lock().unwrap().clone().and_then(|()| ok())
                    }
                });
                // By hand, only the refresh button can beat the interval and the timer.
                let hour = Duration::from_secs(3600);
                src.min_interval = manual.then_some(hour.as_secs());
                let every = if manual {
                    hour
                } else {
                    Duration::from_millis(10)
                };
                let poller = Poller::start(
                    move || vec![src.clone()],
                    every,
                    eframe::egui::Context::default(),
                );
                let shown = || {
                    let s = poller.shared.lock().unwrap();
                    crate::model::visible(&s.accounts, &[]).len()
                };
                let idle = || poller.shared.lock().unwrap().in_flight == 0;
                let read_again = || {
                    let before = *reads.lock().unwrap();
                    wait_for(&|| {
                        if manual {
                            poller.refresh();
                        }
                        *reads.lock().unwrap() > before + 1 && idle()
                    });
                };

                wait_for(&|| shown() == 0 && idle() && *reads.lock().unwrap() > 0);
                // A rate limit while hidden changes nothing and does not end the retries.
                *answer.lock().unwrap() = Err(crate::providers::status_error(429));
                read_again();
                assert_eq!(shown(), 0);

                *answer.lock().unwrap() = Ok(());
                if manual {
                    poller.refresh();
                }
                wait_for(&|| shown() == 1);
            }
        }
    }

    /// An account whose last read failed still holds its old numbers, but those are not a fresh
    /// reading: the Refresh button reads it again at once, however recently it was tried.
    #[test]
    fn refresh_reads_an_account_whose_last_read_failed_even_if_tried_just_now() {
        let answer = Arc::new(Mutex::new(Ok(())));
        let reads = Arc::new(Mutex::new(0));
        let mut src = source(false);
        src.fetch = Arc::new({
            let (answer, reads) = (answer.clone(), reads.clone());
            move || {
                *reads.lock().unwrap() += 1;
                answer.lock().unwrap().clone().and_then(|()| ok())
            }
        });
        // Shorter than the loop's interval: the second read has to come when the source is due.
        src.min_interval = Some(3);
        let poller = Poller::start(
            move || vec![src.clone()],
            Duration::from_secs(3600),
            eframe::egui::Context::default(),
        );
        let idle = || poller.shared.lock().unwrap().in_flight == 0;
        let failed = || poller.shared.lock().unwrap().accounts[0].error.is_some();
        wait_for(&|| *reads.lock().unwrap() == 1 && idle());
        *answer.lock().unwrap() = Err("resposta inesperada".into());
        wait_for(&|| failed() && idle());
        // Just tried and failed: a click must not be swallowed as "read recently".
        *answer.lock().unwrap() = Ok(());
        poller.refresh();
        wait_for(&|| !failed() && idle());
        assert_eq!(*reads.lock().unwrap(), 3);
    }
}

#[cfg(test)]
pub(crate) mod replay {
    //! Replays timestamped events against the polling state on a fake clock and reads back,
    //! after each one, what the window draws, what the phone snapshot holds and what the usage
    //! log writes. Every reading here is made up.
    use super::{Shared, account_from, apply, just_reset};
    use crate::model::{Account, Group, Provider, Reading, Window, merge_claude, visible};
    use crate::prefs::Prefs;
    use crate::providers::{Fetched, Source};
    use chrono::{DateTime, Duration as D, Utc};
    use serde_json::Value;
    use std::collections::HashMap;
    use std::sync::Arc;

    /// The fake clock: `mins` minutes after a fixed instant.
    pub(crate) fn at(mins: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_930_000_000, 0).unwrap() + D::minutes(mins)
    }

    pub(crate) fn source(key: &str, provider: Provider, account: Option<&str>) -> Source {
        Source {
            key: key.into(),
            provider,
            fetch: Arc::new(|| Err("x".into())),
            min_interval: None,
            optional: false,
            remember: false,
            account: account.map(Into::into),
            identity: None,
        }
    }

    pub(crate) fn five(rem: f32, resets: Option<DateTime<Utc>>) -> Window {
        Window::new("5 horas", rem).length_mins(300).resets(resets)
    }

    pub(crate) fn week(rem: f32, resets: Option<DateTime<Utc>>) -> Window {
        Window::new("Semanal", rem)
            .length_mins(10_080)
            .resets(resets)
    }

    pub(crate) fn group(name: &str, windows: Vec<Window>) -> Group {
        Group {
            name: name.into(),
            windows,
            note: None,
            tip: None,
        }
    }

    pub(crate) enum Ev {
        /// A good read of the source with this key.
        Read(&'static str, Vec<Group>),
        /// A failed read of the source with this key, and why.
        Fail(&'static str, String),
        /// The user hides a card from the menu.
        Hide(&'static str),
        /// The user shows a hidden card again.
        Unhide(&'static str),
        /// The user turns back on an account that hid itself (source key, card key).
        TurnOn(&'static str, &'static str),
        /// Only time passes.
        Tick,
    }

    /// One card as the window draws it.
    #[derive(Debug)]
    pub(crate) struct Card {
        pub key: String,
        /// "ok", "loading" or "unavailable: <why>".
        pub state: String,
        pub note: Option<String>,
        pub error: Option<String>,
        pub groups: Vec<CardGroup>,
        /// The rings: hours, week, month.
        pub rings: [Option<String>; 3],
    }

    #[derive(Debug)]
    pub(crate) struct CardGroup {
        pub name: String,
        pub note: Option<String>,
        pub tip: Option<String>,
        /// "<label>=<level>/<status>", "<label>=awaiting" or "<label>=off".
        pub bars: Vec<String>,
    }

    /// One card as the phone snapshot holds it.
    #[derive(Debug)]
    pub(crate) struct PhoneCard {
        pub key: String,
        pub state: String,
        pub message: Option<String>,
        pub failed: bool,
        pub age_secs: Option<i64>,
        pub note: Option<String>,
        pub groups: Vec<PhoneGroup>,
    }

    #[derive(Debug)]
    pub(crate) struct PhoneGroup {
        pub name: String,
        pub failed: bool,
        pub note: Option<String>,
        pub message: Option<String>,
        /// "<label>=<level>", then " off" or " resets+<minutes>m".
        pub bars: Vec<String>,
    }

    /// What every consumer shows right after one event.
    #[derive(Debug)]
    pub(crate) struct Frame {
        pub at: DateTime<Utc>,
        pub window: Vec<Card>,
        pub phone: Vec<PhoneCard>,
        /// The usage log lines written by this event, as "<group>/<window>=<level>[ off]".
        pub log: Vec<String>,
        /// Sources the poller reads again at once because a reset just passed.
        pub reread: Vec<String>,
    }

    impl Frame {
        pub fn keys(&self) -> Vec<&str> {
            self.window.iter().map(|c| c.key.as_str()).collect()
        }

        pub fn phone_keys(&self) -> Vec<&str> {
            self.phone.iter().map(|c| c.key.as_str()).collect()
        }

        pub fn card(&self, key: &str) -> &Card {
            self.window
                .iter()
                .find(|c| c.key == key)
                .unwrap_or_else(|| panic!("no card {key} at {}: {:?}", self.at, self.keys()))
        }

        pub fn phone(&self, key: &str) -> &PhoneCard {
            self.phone
                .iter()
                .find(|c| c.key == key)
                .unwrap_or_else(|| panic!("no phone card {key} at {}", self.at))
        }

        /// The bars of a card's only (or first) group.
        pub fn bars(&self, key: &str) -> Vec<&str> {
            let card = self.card(key);
            card.groups
                .first()
                .map(|g| g.bars.iter().map(String::as_str).collect())
                .unwrap_or_default()
        }

        pub fn phone_bars(&self, key: &str) -> Vec<&str> {
            self.phone(key)
                .groups
                .first()
                .map(|g| g.bars.iter().map(String::as_str).collect())
                .unwrap_or_default()
        }
    }

    /// No usage log: for replays that only look at the window and the phone.
    pub(crate) fn no_log(_: &Source, _: &Fetched, _: DateTime<Utc>) -> Vec<Value> {
        Vec::new()
    }

    /// Run `steps` in order against fresh state for `sources`. `log` stands for the usage log:
    /// it gets every good reading with its time and returns the lines it wrote.
    pub(crate) fn run(
        sources: &[Source],
        steps: Vec<(DateTime<Utc>, Ev)>,
        mut log: impl FnMut(&Source, &Fetched, DateTime<Utc>) -> Vec<Value>,
    ) -> Vec<Frame> {
        let mut s = Shared::default();
        s.accounts = sources
            .iter()
            .map(|src| account_from(src, None, |_, _, _| {}))
            .collect();
        let mut prefs = Prefs::default();
        let mut tried: HashMap<String, DateTime<Utc>> = HashMap::new();
        let find = |key: &str| {
            sources
                .iter()
                .find(|s| s.key == key)
                .unwrap_or_else(|| panic!("no source {key}"))
        };
        let mut frames = Vec::new();
        let mut last = None;
        for (now, ev) in steps {
            assert!(last.is_none_or(|l| l <= now), "steps out of order");
            last = Some(now);
            let mut written = Vec::new();
            match ev {
                Ev::Read(key, groups) => {
                    let src = find(key);
                    let f = Fetched {
                        groups,
                        account: None,
                        title: None,
                        id: None,
                        plan: None,
                    };
                    written = log(src, &f, now);
                    apply(&mut s, src, Ok(f));
                    // The read lands on the fake clock, not the real one.
                    let acc = s.accounts.iter_mut().find(|a| a.key == key).unwrap();
                    acc.fetched_at = Some(now);
                    s.own.insert(key.into(), now);
                    tried.insert(key.into(), now);
                }
                Ev::Fail(key, why) => {
                    apply(&mut s, find(key), Err(why));
                    tried.insert(key.into(), now);
                }
                Ev::Hide(card) => {
                    assert!(!prefs.hidden.iter().any(|k| k == card));
                    prefs.toggle_card(card);
                }
                Ev::Unhide(card) => {
                    assert!(prefs.hidden.iter().any(|k| k == card));
                    prefs.toggle_card(card);
                }
                Ev::TurnOn(account, card) => prefs.toggle_inactive(account, card),
                Ev::Tick => {}
            }
            frames.push(Frame {
                at: now,
                window: window(&s.accounts, &prefs, now),
                phone: phone(&s.accounts, &prefs, now),
                log: written.iter().map(line).collect(),
                reread: s
                    .accounts
                    .iter()
                    .filter(|a| just_reset(a, tried.get(&a.key).copied(), now))
                    .map(|a| a.key.clone())
                    .collect(),
            });
        }
        frames
    }

    /// The cards the window draws, as `ui::Dashboard::show` picks them, by key.
    fn window(accounts: &[Account], prefs: &Prefs, now: DateTime<Utc>) -> Vec<Card> {
        let showing = visible(accounts, &prefs.shown);
        let mut cards: Vec<Card> = merge_claude(&showing, now)
            .iter()
            .filter(|a| !prefs.hidden.contains(&a.key))
            .map(|a| Card {
                key: a.key.clone(),
                state: match &a.reading {
                    Reading::Loading => "loading".into(),
                    Reading::Unavailable(r) => format!("unavailable: {r}"),
                    Reading::Ok(_) => "ok".into(),
                },
                note: a.note.clone(),
                error: a.error.clone(),
                groups: match &a.reading {
                    Reading::Ok(groups) => groups
                        .iter()
                        .map(|g| CardGroup {
                            name: g.name.clone(),
                            note: g.note.clone(),
                            tip: g.tip.clone(),
                            bars: g.windows.iter().map(|w| bar(w, now)).collect(),
                        })
                        .collect(),
                    _ => Vec::new(),
                },
                rings: a.by_period(now).map(|w| w.map(|w| bar(w, now))),
            })
            .collect();
        cards.sort_by(|a, b| a.key.cmp(&b.key));
        cards
    }

    fn bar(w: &Window, now: DateTime<Utc>) -> String {
        let level = if w.awaiting {
            "awaiting".to_string()
        } else if w.off {
            "off".to_string()
        } else {
            let status = format!("{:?}", w.status(now)).to_lowercase();
            format!("{:.2}/{status}", w.remaining)
        };
        format!("{}={level}", w.label)
    }

    /// The phone snapshot as the share server sends it at `now`. The snapshot reads the real
    /// clock, so the readings are moved by the gap between it and the fake one, and every time
    /// read back is taken relative to the snapshot's own `now`.
    fn phone(accounts: &[Account], prefs: &Prefs, now: DateTime<Utc>) -> Vec<PhoneCard> {
        let showing = visible(accounts, &prefs.shown);
        let by = Utc::now() - now;
        let moved: Vec<Account> = showing
            .into_iter()
            .map(|mut a| {
                a.fetched_at = a.fetched_at.map(|t| t + by);
                if let Reading::Ok(groups) = &mut a.reading {
                    for w in groups.iter_mut().flat_map(|g| g.windows.iter_mut()) {
                        w.resets_at = w.resets_at.map(|t| t + by);
                    }
                }
                a
            })
            .collect();
        let snap = crate::share::snapshot(&moved, &prefs.hidden);
        let time = |v: &Value| {
            DateTime::parse_from_rfc3339(v.as_str().unwrap())
                .unwrap()
                .with_timezone(&Utc)
        };
        let snap_now = time(&snap["now"]);
        let text = |v: &Value| v.as_str().map(String::from);
        let mut cards: Vec<PhoneCard> = snap["cards"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| PhoneCard {
                key: c["key"].as_str().unwrap().into(),
                state: c["state"].as_str().unwrap().into(),
                message: text(&c["message"]),
                failed: c["failed"].as_bool().unwrap(),
                age_secs: c["age_secs"].as_i64(),
                note: text(&c["note"]),
                groups: c["groups"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|g| PhoneGroup {
                        name: g["name"].as_str().unwrap().into(),
                        failed: g["failed"].as_bool().unwrap(),
                        note: text(&g["note"]),
                        message: text(&g["message"]),
                        bars: g["windows"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|w| {
                                let mut b = format!(
                                    "{}={:.2}",
                                    w["label"].as_str().unwrap(),
                                    w["remaining"].as_f64().unwrap()
                                );
                                if w["off"] == true {
                                    b.push_str(" off");
                                }
                                if !w["resets_at"].is_null() {
                                    let ms = (time(&w["resets_at"]) - snap_now).num_milliseconds();
                                    b.push_str(&format!(
                                        " resets+{}m",
                                        (ms as f64 / 60_000.0).round() as i64
                                    ));
                                }
                                b
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect();
        cards.sort_by(|a, b| a.key.cmp(&b.key));
        cards
    }

    fn line(v: &Value) -> String {
        let mut s = format!(
            "{}/{}={:.2}",
            v["group"].as_str().unwrap_or(""),
            v["window"].as_str().unwrap_or(""),
            v["remaining"].as_f64().unwrap_or(-1.0)
        );
        if v["off"] == true {
            s.push_str(" off");
        }
        s
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;
    use crate::model::{Group, Window};
    use crate::poller::replay::source;

    fn read(key: &str, provider: Provider, name: Option<&str>, mins: i64, rem: f32) -> Account {
        Account {
            key: key.into(),
            provider,
            title: None,
            account: name.map(Into::into),
            reading: Reading::Ok(vec![Group {
                name: String::new(),
                windows: vec![Window::new("5 horas", rem)],
                note: None,
                tip: None,
            }]),
            fetched_at: Some(crate::poller::replay::at(mins)),
            error: None,
            note: None,
        }
    }

    fn level(s: &Shared, key: &str) -> f32 {
        s.accounts
            .iter()
            .find(|a| a.key == key)
            .unwrap()
            .windows()
            .next()
            .unwrap()
            .remaining
    }

    #[test]
    fn a_folder_takes_only_a_newer_reading_of_the_same_account_and_provider() {
        let me = source("me", Provider::Claude, None);
        let mut s = Shared::default();
        s.accounts = vec![
            read("me", Provider::Claude, Some("account-1"), 10, 0.5),
            read("older", Provider::Claude, Some("account-1"), 5, 0.1),
            read("other-name", Provider::Claude, Some("account-2"), 20, 0.2),
            read("other-vendor", Provider::Codex, Some("account-1"), 30, 0.3),
        ];
        adopt_twin(&mut s, &me);
        assert!((level(&s, "me") - 0.5).abs() < 1e-6);
        let mut newer = read("newer", Provider::Claude, Some("account-1"), 15, 0.4);
        newer.error = Some("sem conexão".into());
        s.accounts.push(newer);
        s.accounts.push(read(
            "newest",
            Provider::Claude,
            Some("account-1"),
            16,
            0.35,
        ));
        adopt_twin(&mut s, &me);
        assert!((level(&s, "me") - 0.35).abs() < 1e-6);
        assert_eq!(
            s.accounts[0].fetched_at,
            Some(crate::poller::replay::at(16))
        );
        // With no account name there is nothing to match.
        s.accounts[0].account = None;
        s.accounts
            .push(read("latest", Provider::Claude, Some("account-1"), 50, 0.9));
        adopt_twin(&mut s, &me);
        assert!((level(&s, "me") - 0.35).abs() < 1e-6);
    }

    #[test]
    fn only_a_twin_of_the_same_account_and_provider_being_read_holds_a_folder_back() {
        let me = source("me", Provider::Claude, None);
        let mut s = Shared::default();
        s.accounts = vec![
            read("me", Provider::Claude, Some("account-1"), 0, 0.5),
            read("account-2", Provider::Claude, Some("account-2"), 0, 0.5),
            read("codex", Provider::Codex, Some("account-1"), 0, 0.5),
            read("twin", Provider::Claude, Some("account-1"), 0, 0.5),
        ];
        s.fetching.insert("me".into(), Instant::now());
        s.fetching.insert("account-2".into(), Instant::now());
        s.fetching.insert("codex".into(), Instant::now());
        assert!(!twin_fetching(&s, &me));
        s.fetching.insert("twin".into(), Instant::now());
        assert!(twin_fetching(&s, &me));
    }

    #[test]
    fn an_extra_account_survives_a_passing_failure_but_not_a_lasting_one() {
        let mut src = source("x", Provider::Claude, None);
        src.optional = true;
        let mut s = Shared::default();
        s.accounts.push(account_from(&src, None, |_, _, _| {}));
        apply(
            &mut s,
            &src,
            Ok(crate::providers::Fetched {
                groups: vec![Group {
                    name: String::new(),
                    windows: vec![Window::new("5 horas", 0.5)],
                    note: None,
                    tip: None,
                }],
                account: None,
                title: None,
                id: None,
                plan: None,
            }),
        );
        apply(&mut s, &src, Err(crate::providers::status_error(429)));
        assert_eq!(s.accounts.len(), 1);
        assert!(matches!(s.accounts[0].reading, Reading::Ok(_)));
        assert!(s.accounts[0].error.is_some());
        apply(&mut s, &src, Err("não conectado".into()));
        assert!(s.accounts.is_empty());
    }
}

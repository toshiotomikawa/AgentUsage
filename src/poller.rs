//! Background polling. Each source is fetched on its own thread so a slow vendor never delays
//! the others; results land in shared state and wake the UI.

use crate::model::{Account, Provider, Reading};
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
    // A slow source starts from its last saved reading until the fresh one lands.
    let saved = s.remember.then(|| crate::cache::load(&s.key)).flatten();
    let (reading, fetched_at, account) = match saved {
        Some((groups, at, who)) => (Reading::Ok(groups), Some(at), who),
        None => (Reading::Loading, None, None),
    };
    Account {
        key: s.key.clone(),
        provider: s.provider,
        title: None,
        account: account.or_else(|| s.account.clone()),
        reading,
        fetched_at,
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
            {
                let mut s = shared.lock().unwrap();
                if src.remember && !s.fetching.contains_key(&src.key) {
                    adopt_saved(&mut s, src);
                }
                adopt_twin(&mut s, src);
            }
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
            // Fresh: tried recently here, or read recently by anyone (this copy, another copy
            // or a twin folder).
            let fresh = |min: u64| {
                let tried = last_run
                    .get(&src.key)
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(min));
                let read = shared.lock().unwrap().accounts.iter().any(|a| {
                    a.key == src.key
                        && matches!(a.reading, Reading::Ok(_))
                        && a.fetched_at
                            .is_some_and(|t| (Utc::now() - t).num_seconds() < min as i64)
                });
                tried || read
            };
            if let Some(min) = src
                .min_interval
                .map(|own| interval(src.provider, own, chosen))
                && fresh(min)
                && (!manual || has_data())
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
        // Wait for the interval or a manual refresh.
        match rx.recv_timeout(every) {
            Ok(()) => manual = true,
            Err(mpsc::RecvTimeoutError::Timeout) => manual = false,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        // Collapse a burst of clicks into one refresh.
        while rx.try_recv().is_ok() {}
    }
}

/// The least time between Claude reads. Each one asks Anthropic for the usage and starts a
/// process of about 300 MB; asking every minute has been rate-limited before.
const CLAUDE_FLOOR_SECS: u64 = 2 * 60;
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
fn adopt_saved(s: &mut Shared, src: &Source) {
    let Some((groups, at, who)) = crate::cache::load(&src.key) else {
        return;
    };
    let Some(acc) = s.accounts.iter_mut().find(|a| a.key == src.key) else {
        return;
    };
    let ours_ok = matches!(acc.reading, Reading::Ok(_));
    if !ours_ok || acc.fetched_at.is_none_or(|t| t < at) {
        acc.reading = Reading::Ok(groups);
        acc.fetched_at = Some(at);
        if who.is_some() {
            acc.account = who;
        }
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
        .map(|a| (a.reading.clone(), a.fetched_at));
    if let Some((reading, at)) = twin {
        let acc = &mut s.accounts[me];
        acc.reading = reading;
        acc.fetched_at = at;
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
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (src.fetch)()))
                        .unwrap_or_else(|_| Err("resposta inesperada".into()));
                if let Ok(f) = &result {
                    let account = f.account.as_deref().or(src.account.as_deref());
                    crate::usagelog::record(src.provider, account, f);
                }
                if src.remember {
                    match &result {
                        Ok(f) => crate::cache::save(&src.key, &f.groups, f.account.as_deref()),
                        // A signed-out Claude account must not get its old numbers back from
                        // the saved reading on the next tick.
                        Err(e)
                            if src.provider == Provider::Claude
                                && !crate::providers::is_transient(e) =>
                        {
                            crate::cache::clear(&src.key)
                        }
                        Err(_) => {}
                    }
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

/// How long old Claude numbers outlive reads that keep failing. Past the length of the 5-hour
/// window they say nothing about it, so "no data" and the reason replace them.
const CLAUDE_KEEP_SECS: i64 = 5 * 60 * 60;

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
                    });
                    s.accounts.last_mut().unwrap()
                }
            };
            acc.reading = Reading::Ok(f.groups);
            acc.account = f.account.or_else(|| src.account.clone());
            acc.title = f.title;
            acc.fetched_at = Some(Utc::now());
        }
        Err(e) => {
            let inactive = e == crate::providers::INACTIVE;
            let i = match pos {
                Some(i) => i,
                // Listed even if it was gone, so the menu can offer to show it.
                None if inactive => {
                    s.accounts.push(first_account(src));
                    s.accounts.len() - 1
                }
                None => return,
            };
            let transient = crate::providers::is_transient(&e);
            let acc = &mut s.accounts[i];
            let has_numbers = matches!(acc.reading, Reading::Ok(_));
            let outdated = src.provider == Provider::Claude
                && acc
                    .fetched_at
                    .is_some_and(|t| (Utc::now() - t).num_seconds() >= CLAUDE_KEEP_SECS);
            if transient && ((has_numbers && !outdated) || acc.inactive()) {
                // Keep the last good reading through a rate limit or a network blip, and an
                // account that hid itself stays hidden.
            } else if inactive {
                acc.reading = Reading::Unavailable(e);
                // When it was found out: only a newer reading of a twin folder replaces it.
                acc.fetched_at = Some(Utc::now());
            } else if src.optional && !transient {
                s.accounts.remove(i);
            } else {
                // Or the saved reading would bring the old numbers back on the next tick.
                if has_numbers && transient && src.remember {
                    crate::cache::clear(&src.key);
                }
                // A lasting failure (expired login, signed out) replaces old numbers, which
                // would otherwise pass for current ones.
                acc.reading = Reading::Unavailable(e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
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
        }
    }

    fn ok() -> Result<Fetched, String> {
        Ok(Fetched {
            groups: vec![Group {
                note: None,
                name: String::new(),
                windows: vec![Window::new("5 horas", 0.5)],
            }],
            account: None,
            title: None,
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
        });
        s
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
    fn lasting_failure_replaces_old_numbers() {
        let src = source(false);
        let mut s = shared_with(&src);
        apply(&mut s, &src, ok());
        let read_at = s.accounts[0].fetched_at;
        apply(&mut s, &src, Err(crate::providers::status_error(429)));
        assert!(matches!(s.accounts[0].reading, Reading::Ok(_)));
        // A failed read does not make the old numbers look newer.
        assert!(read_at.is_some() && s.accounts[0].fetched_at == read_at);
        apply(
            &mut s,
            &src,
            Err("login expirado — abra o agente para renovar".into()),
        );
        assert!(matches!(s.accounts[0].reading, Reading::Unavailable(_)));
        assert_eq!(s.accounts[0].account.as_deref(), Some("~/.claude"));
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
                name: String::new(),
                windows: vec![Window::new("5 horas", 0.2).resets(Some(resets))],
            }]),
            fetched_at: Some(fetched),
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
    fn old_claude_numbers_end_after_failing_for_too_long() {
        let src = source(false);
        let mut s = shared_with(&src);
        let aged = |s: &mut Shared, secs| {
            apply(s, &src, ok());
            s.accounts[0].fetched_at = Some(Utc::now() - chrono::Duration::seconds(secs));
            apply(s, &src, Err("resposta inesperada".into()));
        };
        aged(&mut s, CLAUDE_KEEP_SECS - 60);
        assert!(matches!(s.accounts[0].reading, Reading::Ok(_)));
        aged(&mut s, CLAUDE_KEEP_SECS);
        assert!(matches!(&s.accounts[0].reading,
            Reading::Unavailable(r) if r == "resposta inesperada"));
        // Other vendors keep theirs, as before.
        let mut other = source(false);
        other.provider = Provider::Codex;
        let mut s = shared_with(&other);
        apply(&mut s, &other, ok());
        s.accounts[0].fetched_at = Some(Utc::now() - chrono::Duration::days(2));
        apply(&mut s, &other, Err("resposta inesperada".into()));
        assert!(matches!(s.accounts[0].reading, Reading::Ok(_)));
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
}

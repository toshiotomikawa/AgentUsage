//! Choices made in the app (theme, language), saved to `<config dir>/agent-usage/prefs.json`.

use crate::i18n::Lang;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn next(self) -> Self {
        match self {
            ThemeMode::System => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
            ThemeMode::Dark => ThemeMode::System,
        }
    }

    pub fn name(self, lang: Lang) -> &'static str {
        match self {
            ThemeMode::System => lang.t("Sistema", "System"),
            ThemeMode::Light => lang.t("Claro", "Light"),
            ThemeMode::Dark => lang.t("Escuro", "Dark"),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub theme: ThemeMode,
    pub lang: Lang,
    /// Cards the user hid from the dashboard (card keys).
    pub hidden: Vec<String>,
    /// Accounts with no subscription that the user turned back on (account keys).
    pub shown: Vec<String>,
    /// Keep a local log of readings (see `usagelog`); off unless the user turns it on.
    pub log_usage: bool,
    /// Minutes between reads of the slow source (see `poller::interval`); `None` is its own pace.
    pub refresh_mins: Option<u32>,
    /// Streamer mode: accounts are drawn as "Conta 1", "Conta 2" (see `streamer`).
    pub streamer: bool,
}

/// The refresh intervals Settings offers, in minutes, after the automatic one.
const REFRESH_MINS: [u32; 5] = [2, 5, 10, 15, 20];

impl Prefs {
    pub fn toggle_card(&mut self, key: &str) {
        if let Some(i) = self.hidden.iter().position(|k| k == key) {
            self.hidden.remove(i);
        } else {
            self.hidden.push(key.to_string());
        }
    }

    /// Step through the refresh intervals: automatic, each fixed one, automatic again.
    pub fn cycle_refresh(&mut self) {
        self.refresh_mins = match self.refresh_mins {
            None => Some(REFRESH_MINS[0]),
            Some(now) => REFRESH_MINS.into_iter().find(|&m| m > now),
        };
    }

    /// Whether an account that hid itself is turned back on and its card is not hidden.
    pub fn shows_inactive(&self, account: &str, card: &str) -> bool {
        self.shown.iter().any(|k| k == account) && !self.hidden.iter().any(|k| k == card)
    }

    /// Turn an account that hid itself on or off; turning it on also brings its card back.
    pub fn toggle_inactive(&mut self, account: &str, card: &str) {
        let on = self.shows_inactive(account, card);
        self.shown.retain(|k| k != account);
        if !on {
            self.shown.push(account.to_string());
            self.hidden.retain(|k| k != card);
        }
    }
}

impl Prefs {
    fn path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("agent-usage").join("prefs.json"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|p| crate::providers::read_small(&p))
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_refresh_interval_cycles_and_survives_a_save() {
        let mut prefs = Prefs::default();
        let mut seen = vec![prefs.refresh_mins];
        for _ in 0..6 {
            prefs.cycle_refresh();
            seen.push(prefs.refresh_mins);
            let saved = serde_json::to_string(&prefs).unwrap();
            let loaded: Prefs = serde_json::from_str(&saved).unwrap();
            assert_eq!(loaded.refresh_mins, prefs.refresh_mins);
        }
        let steps = [2, 5, 10, 15, 20].map(Some);
        assert_eq!(seen, [&[None][..], &steps, &[None]].concat());
        // A file from before the setting keeps the automatic pace.
        let old: Prefs = serde_json::from_str(r#"{"log_usage":true}"#).unwrap();
        assert_eq!(old.refresh_mins, None);
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;

    #[test]
    fn turning_an_account_back_on_also_shows_its_card_and_off_leaves_the_card_alone() {
        let mut p = Prefs {
            hidden: vec!["claude".into()],
            ..Prefs::default()
        };
        assert!(!p.shows_inactive("c1", "claude"));
        p.toggle_inactive("c1", "claude");
        assert_eq!(p.shown, ["c1"]);
        assert!(p.hidden.is_empty());
        assert!(p.shows_inactive("c1", "claude"));
        p.toggle_inactive("c1", "claude");
        assert!(p.shown.is_empty() && p.hidden.is_empty());
        // On but its card hidden counts as off: turning it on again lists it once.
        p.shown.push("c1".into());
        p.hidden.push("claude".into());
        assert!(!p.shows_inactive("c1", "claude"));
        p.toggle_inactive("c1", "claude");
        assert_eq!(p.shown, ["c1"]);
        assert!(p.hidden.is_empty());
        // Hiding a card and hiding it again shows it.
        p.toggle_card("codex");
        assert_eq!(p.hidden, ["codex"]);
        p.toggle_card("codex");
        assert!(p.hidden.is_empty());
    }

    #[test]
    fn a_refresh_interval_written_by_hand_steps_to_the_next_one_offered() {
        let next = |from: Option<u32>| {
            let mut p = Prefs {
                refresh_mins: from,
                ..Prefs::default()
            };
            p.cycle_refresh();
            p.refresh_mins
        };
        assert_eq!(next(Some(1)), Some(2));
        assert_eq!(next(Some(7)), Some(10));
        assert_eq!(next(Some(15)), Some(20));
        assert_eq!(next(Some(20)), None);
        assert_eq!(next(Some(25)), None);
    }
}

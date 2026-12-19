//! Streamer mode: the window names accounts "Conta 1", "Conta 2" (per provider), keeps the text
//! the app writes itself and replaces any other text whole, never guessing what in it names
//! someone. Only the copy the window draws changes: polling, matching, the stored readings, the
//! usage log and the phone snapshot keep the real values.

use crate::i18n::Lang;
use crate::model::{Account, Provider, Reading};
use std::collections::HashMap;

/// Who an account is, for its number: its name, or its key when it has none.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Id {
    Name(String),
    Key(String),
}

fn id(a: &Account) -> (Provider, Id) {
    let who = match &a.account {
        Some(name) => Id::Name(name.clone()),
        None => Id::Key(a.key.clone()),
    };
    (a.provider, who)
}

/// The numbers given to accounts, kept for as long as the app runs.
#[derive(Default)]
pub struct Streamer {
    numbers: HashMap<(Provider, Id), usize>,
    /// Each source's last identity: a folder that learns its account keeps its number.
    last: HashMap<String, Id>,
    next: HashMap<Provider, usize>,
}

impl Streamer {
    /// Make `accounts` safe to draw while `on`. Numbers are given either way, so turning the mode
    /// on changes none.
    pub fn mask(&mut self, accounts: &mut [Account], on: bool, lang: Lang) {
        self.learn(accounts);
        if !on {
            return;
        }
        let withheld = lang.t("Detalhe omitido", "Detail withheld");
        let safe = |text: &mut Option<String>| {
            if text.as_deref().is_some_and(|t| !known(t)) {
                *text = Some(withheld.to_string());
            }
        };
        for a in accounts {
            if a.account.is_some() {
                let n = self.numbers[&id(a)];
                a.account = Some(format!("{} {n}", lang.t("Conta", "Account")));
            }
            // A card title from outside gives way to the provider's name.
            a.title = None;
            safe(&mut a.error);
            safe(&mut a.note);
            match &mut a.reading {
                Reading::Unavailable(why) if !known(why) => *why = withheld.to_string(),
                Reading::Loading | Reading::Unavailable(_) => {}
                Reading::Ok(groups) => {
                    let mut other = 0;
                    for g in groups {
                        if !GROUPS.contains(&g.name.as_str()) {
                            other += 1;
                            g.name = format!("{} {other}", lang.t("Grupo", "Group"));
                        }
                        safe(&mut g.note);
                        safe(&mut g.tip);
                        for (i, w) in g.windows.iter_mut().enumerate() {
                            if !known(&w.label) {
                                w.label = format!("{} {}", lang.t("Limite", "Limit"), i + 1);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Give each account not seen before the next number of its provider.
    fn learn(&mut self, accounts: &[Account]) {
        for a in accounts {
            let (p, who) = id(a);
            if !self.numbers.contains_key(&(p, who.clone())) {
                // A source whose account was not known yet (no name, or its folder's) passes its
                // number on, unless that name is still on another account.
                let unread = |old: &&Id| !matches!(old, Id::Name(n) if !n.starts_with("~/"));
                let passed = self.last.get(&a.key).filter(unread).and_then(|old| {
                    let n = *self.numbers.get(&(p, old.clone()))?;
                    let still = accounts.iter().any(|b| id(b) == (p, old.clone()));
                    (!still).then_some((n, old.clone()))
                });
                let n = match passed {
                    Some((n, old)) => {
                        // The placeholder's claim is retired, so if it comes back it takes a new number.
                        self.numbers.remove(&(p, old));
                        n
                    }
                    None => self.fresh(p),
                };
                self.numbers.insert((p, who.clone()), n);
            }
            self.last.insert(a.key.clone(), who);
        }
        // Two accounts on screen never share a number: an old name that comes back after
        // passing its number on takes a new one.
        let mut taken: HashMap<(Provider, usize), Id> = HashMap::new();
        for a in accounts {
            let (p, who) = id(a);
            let mut n = self.numbers[&(p, who.clone())];
            if taken.get(&(p, n)).is_some_and(|other| *other != who) {
                n = self.fresh(p);
                self.numbers.insert((p, who.clone()), n);
            }
            taken.insert((p, n), who);
        }
    }

    fn fresh(&mut self, p: Provider) -> usize {
        let n = self.next.entry(p).or_insert(0);
        *n += 1;
        *n
    }
}

/// The group names the app knows: none for a provider with one group, and Antigravity's.
const GROUPS: [&str; 4] = ["", "Gemini", "Claude & GPT", "Gemini 4 Argon"];

/// Whether the app wrote `text` itself: every part between " · " is one of its own captions,
/// reasons or notes (the ones it translates), a reading's age as `model::age_note` writes it, or
/// a service's answer code.
fn known(text: &str) -> bool {
    let num = |s: &str, max: u32| {
        (1..=3).contains(&s.len())
            && s.bytes().all(|b| b.is_ascii_digit())
            && s.parse::<u32>().is_ok_and(|n| n <= max)
    };
    let unit = |s: &str, u: &str, max| s.strip_suffix(u).is_some_and(|n| num(n, max));
    text.split(" · ").all(|part| {
        let age = |s: &str| match s.split(' ').collect::<Vec<_>>()[..] {
            [d, h] if d.ends_with('d') => unit(d, "d", 999) && unit(h, "h", 23),
            [h, m] if m.ends_with('m') => unit(h, "h", 23) && unit(m, "m", 59),
            [m, "min"] => num(m, 59),
            _ => false,
        };
        let code = |s: &str| s.len() == 3 && num(s, 599);
        ["Auto", "API"].contains(&part)
            || crate::i18n::DATA
                .iter()
                .any(|(pt, _)| pt.eq_ignore_ascii_case(part))
            || part.strip_prefix("há ").is_some_and(age)
            || part.strip_prefix("serviço respondeu ").is_some_and(code)
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::{Group, Window, merge_claude, visible};
    use crate::prefs::Prefs;
    use crate::providers::INACTIVE;
    use crate::ui::streamer_tests::{PARTS, rounds};
    use chrono::{DateTime, Utc};

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_930_000_000, 0).unwrap()
    }

    fn acc(key: &str, provider: Provider, name: Option<&str>) -> Account {
        Account {
            key: key.into(),
            provider,
            title: None,
            account: name.map(Into::into),
            reading: Reading::Ok(vec![Group {
                name: String::new(),
                windows: vec![Window::new("5 horas", 0.5).length_mins(300)],
                note: None,
                tip: None,
            }]),
            fetched_at: Some(now()),
            error: None,
            note: None,
        }
    }

    fn down(key: &str, provider: Provider, name: Option<&str>, why: &str) -> Account {
        Account {
            reading: Reading::Unavailable(why.into()),
            ..acc(key, provider, name)
        }
    }

    /// The copy the window would draw.
    fn masked(s: &mut Streamer, raw: &[Account], on: bool, lang: Lang) -> Vec<Account> {
        let mut out = raw.to_vec();
        s.mask(&mut out, on, lang);
        out
    }

    fn names(accounts: &[Account]) -> Vec<Option<String>> {
        accounts.iter().map(|a| a.account.clone()).collect()
    }

    fn name_of(accounts: &[Account], key: &str) -> String {
        let a = accounts.iter().find(|a| a.key == key).unwrap();
        a.account.clone().unwrap()
    }

    fn group_names(card: &Account) -> Vec<String> {
        let Reading::Ok(groups) = &card.reading else {
            panic!("the card has numbers")
        };
        groups.iter().map(|g| g.name.clone()).collect()
    }

    /// Every piece of text an account carries to the window.
    fn texts(a: &Account) -> Vec<String> {
        let mut out: Vec<String> = [&a.title, &a.account, &a.error, &a.note]
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        match &a.reading {
            Reading::Loading => {}
            Reading::Unavailable(r) => out.push(r.clone()),
            Reading::Ok(groups) => {
                for g in groups {
                    out.push(g.name.clone());
                    out.extend(g.note.iter().chain(&g.tip).cloned());
                    out.extend(g.windows.iter().map(|w| w.label.clone()));
                }
            }
        }
        out
    }

    /// Texts that hold part of an invented identifier.
    fn leaks(accounts: &[Account]) -> Vec<String> {
        accounts
            .iter()
            .flat_map(texts)
            .filter(|t| {
                let t = t.to_lowercase();
                t.contains('@') || PARTS.iter().any(|p| t.contains(p))
            })
            .collect()
    }

    #[test]
    fn two_accounts_of_one_provider_are_numbered_in_both_languages() {
        let raw = [
            acc("c1", Provider::Claude, Some("unit-a")),
            acc("c2", Provider::Claude, Some("unit-b")),
        ];
        let mut s = Streamer::default();
        let pt = masked(&mut s, &raw, true, Lang::Pt);
        assert_eq!(
            names(&pt),
            [Some("Conta 1".to_string()), Some("Conta 2".to_string())]
        );
        let en = masked(&mut s, &raw, true, Lang::En);
        assert_eq!(
            names(&en),
            [Some("Account 1".to_string()), Some("Account 2".to_string())]
        );
        // The merged card names its groups after them.
        assert_eq!(
            group_names(&merge_claude(&pt, now())[0]),
            ["Conta 1", "Conta 2"]
        );
        assert_eq!(
            group_names(&merge_claude(&en, now())[0]),
            ["Account 1", "Account 2"]
        );
        assert!(leaks(&pt).is_empty() && leaks(&en).is_empty());
    }

    #[test]
    fn a_single_account_is_numbered_too() {
        let raw = [acc("c1", Provider::Claude, Some("unit-a"))];
        let shown = masked(&mut Streamer::default(), &raw, true, Lang::Pt);
        assert_eq!(names(&shown), [Some("Conta 1".to_string())]);
        // A lone account's group has no name on the card, as before.
        assert_eq!(group_names(&merge_claude(&shown, now())[0]), [""]);
    }

    #[test]
    fn each_provider_counts_its_own_accounts() {
        let raw = [
            acc("c1", Provider::Claude, Some("unit-a")),
            acc("codex", Provider::Codex, Some("unit-b")),
            acc("c2", Provider::Claude, Some("unit-c")),
            acc("agy", Provider::Antigravity, Some("unit-d")),
            acc("codex-2", Provider::Codex, Some("unit-e")),
        ];
        let shown = masked(&mut Streamer::default(), &raw, true, Lang::En);
        let label = |key| name_of(&shown, key);
        assert_eq!(label("c1"), "Account 1");
        assert_eq!(label("c2"), "Account 2");
        assert_eq!(label("codex"), "Account 1");
        assert_eq!(label("codex-2"), "Account 2");
        assert_eq!(label("agy"), "Account 1");
        assert!(leaks(&shown).is_empty());
    }

    #[test]
    fn a_folder_label_is_masked_and_keeps_its_number_once_the_account_is_known() {
        let mut s = Streamer::default();
        let folder = down(
            "c1",
            Provider::Claude,
            Some("~/.claude-unit-a"),
            r"arquivo ilegível: C:\Users\unit-a\.claude-unit-a\.claude.json",
        );
        let other = acc("c2", Provider::Claude, Some("~/.claude"));
        let shown = masked(&mut s, &[folder, other.clone()], true, Lang::Pt);
        assert_eq!(
            names(&shown),
            [Some("Conta 1".into()), Some("Conta 2".into())]
        );
        assert!(matches!(&shown[0].reading, Reading::Unavailable(r) if r == "Detalhe omitido"));
        assert!(leaks(&shown).is_empty());
        // The first read tells the folder's account: same number.
        let read = acc("c1", Provider::Claude, Some("unit-a"));
        let shown = masked(&mut s, &[read.clone(), other], true, Lang::Pt);
        assert_eq!(
            names(&shown),
            [Some("Conta 1".into()), Some("Conta 2".into())]
        );
        // The second folder turns out to be signed in to the same account: one group, as
        // without streamer mode.
        let twin = acc("c2", Provider::Claude, Some("unit-a"));
        let shown = masked(&mut s, &[read, twin], true, Lang::Pt);
        assert_eq!(
            names(&shown),
            [Some("Conta 1".into()), Some("Conta 1".into())]
        );
        assert_eq!(group_names(&merge_claude(&shown, now())[0]), [""]);
    }

    #[test]
    fn numbers_stay_through_refreshes_failures_hiding_and_reordering() {
        let mut s = Streamer::default();
        let (a, b, c) = (
            acc("c1", Provider::Claude, Some("unit-a")),
            acc("c2", Provider::Claude, Some("unit-b")),
            acc("c3", Provider::Claude, Some("unit-c")),
        );
        let label = |s: &mut Streamer, list: &[Account], key: &str| {
            name_of(&masked(s, list, true, Lang::Pt), key)
        };
        let all = [a.clone(), b.clone(), c.clone()];
        assert_eq!(label(&mut s, &all, "c3"), "Conta 3");
        // Another order.
        let flipped = [c.clone(), b.clone(), a.clone()];
        assert_eq!(label(&mut s, &flipped, "c1"), "Conta 1");
        assert_eq!(label(&mut s, &flipped, "c3"), "Conta 3");
        // One goes away (hidden, or hid itself), then fails, then reads again.
        let without = [a.clone(), c.clone()];
        assert_eq!(label(&mut s, &without, "c3"), "Conta 3");
        let failing = down("c2", Provider::Claude, Some("unit-b"), "sem conexão");
        let list = [failing, a.clone(), c.clone()];
        assert_eq!(label(&mut s, &list, "c2"), "Conta 2");
        assert_eq!(label(&mut s, &all, "c2"), "Conta 2");
        // A new one takes the next number, and the others keep theirs.
        let d = acc("c4", Provider::Claude, Some("unit-d"));
        let more = [d, a, b, c];
        assert_eq!(label(&mut s, &more, "c4"), "Conta 4");
        assert_eq!(label(&mut s, &more, "c1"), "Conta 1");
        // Numbers are given while the mode is off too, so turning it on later changes nothing.
        let mut late = Streamer::default();
        masked(&mut late, &all, false, Lang::Pt);
        assert_eq!(label(&mut late, &flipped, "c3"), "Conta 3");
    }

    #[test]
    fn two_accounts_never_share_a_number() {
        let mut s = Streamer::default();
        let folder = acc("c1", Provider::Claude, Some("~/.claude"));
        masked(&mut s, std::slice::from_ref(&folder), true, Lang::Pt);
        // The folder learns its account and passes its number on.
        let read = acc("c1", Provider::Claude, Some("unit-a"));
        masked(&mut s, std::slice::from_ref(&read), true, Lang::Pt);
        // Another folder shows up under the old label: it is a different account.
        let other = Account {
            key: "c2".into(),
            ..folder
        };
        let shown = masked(&mut s, &[read, other], true, Lang::Pt);
        assert_ne!(shown[0].account, shown[1].account);
        assert_eq!(merge_claude(&shown, now()).len(), 1);
        assert_eq!(group_names(&merge_claude(&shown, now())[0]).len(), 2);
    }

    #[test]
    fn another_account_in_the_same_folder_takes_a_new_number_and_keeps_it() {
        let mut s = Streamer::default();
        let mut read = |one, two| {
            let raw = [
                acc("c1", Provider::Claude, Some(one)),
                acc("c2", Provider::Claude, Some(two)),
            ];
            names(&masked(&mut s, &raw, true, Lang::En))
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
        };
        assert_eq!(read("unit-x", "unit-a"), ["Account 1", "Account 2"]);
        assert_eq!(read("unit-x", "unit-b"), ["Account 1", "Account 3"]);
        assert_eq!(read("unit-a", "unit-b"), ["Account 2", "Account 3"]);
    }

    #[test]
    fn a_placeholder_that_returns_after_passing_its_number_takes_a_new_one() {
        let mut s = Streamer::default();
        let mut read = |one: Option<&str>, two: Option<&str>| {
            let raw = [
                acc("c1", Provider::Claude, one),
                acc("c2", Provider::Claude, two),
            ];
            names(&masked(&mut s, &raw, true, Lang::En))
        };
        let f = Some("~/.claude");
        let a = Some("unit-a");
        assert_eq!(
            read(f, Some("unit-x")),
            [Some("Account 1".into()), Some("Account 2".into())]
        );
        assert_eq!(
            read(a, Some("unit-x")),
            [Some("Account 1".into()), Some("Account 2".into())]
        );
        assert_eq!(
            read(a, a),
            [Some("Account 1".into()), Some("Account 1".into())]
        );
        // The folder label comes back: it no longer owns 1, and A keeps it.
        assert_eq!(
            read(f, a),
            [Some("Account 3".into()), Some("Account 1".into())]
        );
        // Same when the placeholder was a nameless account at the same key.
        let mut s = Streamer::default();
        let mut read = |one: Option<&str>, two: Option<&str>| {
            let raw = [
                acc("c1", Provider::Claude, one),
                acc("c2", Provider::Claude, two),
            ];
            names(&masked(&mut s, &raw, true, Lang::En))
        };
        assert_eq!(read(None, Some("unit-x")), [None, Some("Account 2".into())]);
        assert_eq!(
            read(a, Some("unit-x")),
            [Some("Account 1".into()), Some("Account 2".into())]
        );
        assert_eq!(read(None, a), [None, Some("Account 1".into())]);
    }

    #[test]
    fn turned_off_every_value_is_real() {
        let mut a = acc("c1", Provider::Claude, Some("unit-a"));
        a.error = Some("token for unit-a@example.invalid expired".into());
        a.title = Some("Max".into());
        let raw = [a, acc("c2", Provider::Claude, Some("unit-b"))];
        let mut s = Streamer::default();
        assert!(leaks(&masked(&mut s, &raw, true, Lang::Pt)).is_empty());
        let off = masked(&mut s, &raw, false, Lang::Pt);
        let all = |list: &[Account]| list.iter().flat_map(texts).collect::<Vec<_>>();
        assert_eq!(all(&off), all(&raw));
    }

    #[test]
    fn what_the_dashboard_decides_from_is_unchanged() {
        let raw = [
            acc("c1", Provider::Claude, Some("unit-a")),
            acc("c2", Provider::Claude, Some("unit-b")),
            acc("c3", Provider::Claude, Some("unit-a")),
            down("c4", Provider::Claude, Some("unit-d"), INACTIVE),
            down("codex", Provider::Codex, None, INACTIVE),
        ];
        let shown = masked(&mut Streamer::default(), &raw, true, Lang::Pt);
        // Keys (hidden cards, turned-on accounts, animation ids) are untouched.
        let keys = |l: &[Account]| l.iter().map(|a| a.key.clone()).collect::<Vec<_>>();
        assert_eq!(keys(&shown), keys(&raw));
        // Accounts with no subscription still hide, and turning one on still works.
        let on = ["c4".to_string()];
        assert_eq!(keys(&visible(&shown, &[])), keys(&visible(&raw, &[])));
        assert_eq!(keys(&visible(&shown, &on)), keys(&visible(&raw, &on)));
        // Twin folders still collapse, other accounts still stay apart.
        let groups = |l: &[Account]| group_names(&merge_claude(&visible(l, &on), now())[0]).len();
        assert_eq!(groups(&shown), groups(&raw));
        assert_eq!(groups(&shown), 3);
    }

    #[test]
    fn text_from_outside_is_replaced_whole() {
        let mut a = acc("agy", Provider::Antigravity, Some("unit-a"));
        a.title = Some("Plus".into());
        a.error = Some("sem conexão para unit-a".into());
        a.note = Some("unit-a".into());
        let label = |l: &str| Window::new(l, 0.5);
        a.reading = Reading::Ok(vec![
            Group {
                name: "Gemini".into(),
                windows: vec![label("Semanal"), label("unit-a semanal")],
                note: Some("sem dados".into()),
                tip: Some("tip of unit-a".into()),
            },
            Group {
                name: "unit-a".into(),
                windows: vec![label("5 horas")],
                note: None,
                tip: None,
            },
            Group {
                name: "unit-b".into(),
                windows: vec![],
                note: None,
                tip: None,
            },
        ]);
        let shown = masked(&mut Streamer::default(), &[a], true, Lang::En);
        let a = &shown[0];
        assert_eq!(a.title, None, "the provider's name shows instead");
        assert_eq!(a.error.as_deref(), Some("Detail withheld"));
        assert_eq!(a.note.as_deref(), Some("Detail withheld"));
        // Two groups from outside are still told apart.
        assert_eq!(group_names(a), ["Gemini", "Group 1", "Group 2"]);
        let Reading::Ok(groups) = &a.reading else {
            panic!()
        };
        let labels: Vec<&str> = groups[0].windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["Semanal", "Limit 2"]);
        assert_eq!(groups[0].note.as_deref(), Some("sem dados"));
        assert_eq!(groups[0].tip.as_deref(), Some("Detail withheld"));
        assert_eq!(groups[1].windows[0].label, "5 horas");
        let down = down("c1", Provider::Claude, None, "sem login: unit-a");
        let shown = masked(&mut Streamer::default(), &[down], true, Lang::Pt);
        assert!(matches!(&shown[0].reading, Reading::Unavailable(r) if r == "Detalhe omitido"));
    }

    #[test]
    fn every_text_the_app_writes_reads_as_it_is_even_beside_an_account_of_that_name() {
        let mut own: Vec<String> = crate::i18n::DATA
            .iter()
            .map(|(pt, _)| pt.to_string())
            .collect();
        own.extend(
            [
                "Semanal",
                "5 horas",
                "Diária",
                "Auto · mensal",
                "API · semanal",
                "há 15 min",
                "há 3h 20m",
                "há 2d 4h",
                "serviço respondeu 503",
                crate::model::STALE,
                crate::model::OFF_NOTE,
            ]
            .map(String::from),
        );
        for text in &own {
            // An account named like the text itself, and the text in every field it can be in.
            let mut a = acc("agy", Provider::Antigravity, Some(text));
            a.error = Some(text.clone());
            a.reading = Reading::Ok(
                GROUPS
                    .iter()
                    .map(|g| Group {
                        name: g.to_string(),
                        windows: vec![Window::new(text.as_str(), 0.5)],
                        note: Some(text.clone()),
                        tip: Some(text.clone()),
                    })
                    .collect(),
            );
            let why = down("x", Provider::Codex, Some(text), text);
            let shown = masked(&mut Streamer::default(), &[a, why], true, Lang::En);
            let Reading::Ok(groups) = &shown[0].reading else {
                panic!()
            };
            assert_eq!(shown[0].account.as_deref(), Some("Account 1"));
            assert_eq!(shown[0].error.as_ref(), Some(text));
            assert_eq!(group_names(&shown[0]), GROUPS);
            for g in groups {
                assert_eq!(&g.windows[0].label, text);
                assert_eq!(g.note.as_ref(), Some(text));
                assert_eq!(g.tip.as_ref(), Some(text));
            }
            assert!(matches!(&shown[1].reading, Reading::Unavailable(r) if r == text));
        }
    }

    #[test]
    fn only_the_exact_age_and_answer_notes_the_app_writes_pass() {
        for ok in [
            "há 0 min",
            "há 59 min",
            "há 1h 0m",
            "há 23h 59m",
            "há 1d 0h",
            "há 999d 23h",
            "serviço respondeu 500",
            "sem conexão · há 3h 20m",
        ] {
            assert!(known(ok), "{ok}");
        }
        for odd in [
            "há 4815 1623 42",
            "há 4815162342 min",
            "há dhmin7",
            "há 60 min",
            "há 24h 0m",
            "há 1000d 0h",
            "há 1h 60m",
            "há 1h",
            "há +1 min",
            "serviço respondeu 4815162342",
            "serviço respondeu 50",
            "serviço respondeu +50",
            "semanal · há dhmin7",
            "sem login · unit-a",
        ] {
            assert!(!known(odd), "{odd}");
        }
    }

    #[test]
    fn no_shape_of_an_identifier_survives_in_any_field_of_any_provider() {
        let fresh = |g: &[Group], who: Option<&str>| (g.to_vec(), who.map(str::to_string));
        for raw in rounds(&fresh) {
            assert!(!leaks(&raw).is_empty());
            for lang in [Lang::Pt, Lang::En] {
                let shown = masked(&mut Streamer::default(), &raw, true, lang);
                assert_eq!(leaks(&shown), Vec::<String>::new());
                // And through the dashboard's own merge of the Claude accounts.
                assert_eq!(
                    leaks(&merge_claude(&shown, Utc::now())),
                    Vec::<String>::new()
                );
            }
        }
    }

    #[test]
    fn an_old_preferences_file_loads_with_streamer_mode_off_and_the_choice_is_kept() {
        let old: Prefs = serde_json::from_str(
            r#"{"theme":"Dark","lang":"En","hidden":["codex"],"shown":[],"log_usage":true,"refresh_mins":5}"#,
        )
        .unwrap();
        assert!(!old.streamer);
        assert_eq!(old.hidden, ["codex"]);
        assert_eq!(old.refresh_mins, Some(5));
        let on = Prefs {
            streamer: true,
            ..old
        };
        let saved = serde_json::to_string(&on).unwrap();
        let loaded: Prefs = serde_json::from_str(&saved).unwrap();
        assert!(loaded.streamer && loaded.log_usage);
    }
}

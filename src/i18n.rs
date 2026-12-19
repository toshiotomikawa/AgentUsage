//! Two UI languages. Interface strings are picked inline with [`Lang::t`]; strings that come from
//! the providers (window labels, errors) are written in Portuguese and translated by [`Lang::data`].

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lang {
    #[default]
    Pt,
    En,
}

/// Portuguese → English for provider-produced text: every caption, reason and note the app
/// writes itself.
pub(crate) const DATA: &[(&str, &str)] = &[
    ("5 horas", "5 hours"),
    ("semanal", "weekly"),
    ("mensal", "monthly"),
    ("diária", "daily"),
    ("curta", "short"),
    ("ciclo", "cycle"),
    ("limite", "limit"),
    ("agy falhou", "agy failed"),
    (
        "claude chamou o modelo — leitura parada",
        "claude called the model — reading stopped",
    ),
    ("claude não encontrado", "claude not found"),
    ("claude não respondeu", "claude did not answer"),
    (
        "desatualizado — mais de 25 min",
        "outdated — over 25 min old",
    ),
    (
        "agy não conseguiu ler a cota",
        "agy could not read the quota",
    ),
    ("agy não encontrado", "agy not found"),
    ("agy não respondeu", "agy did not answer"),
    ("agy sem saída", "agy gave no output"),
    ("resposta inesperada do agy", "unexpected answer from agy"),
    (
        "sem cota de plano (login por chave de API?)",
        "no plan quota (signed in with an API key?)",
    ),
    ("resposta inesperada", "unexpected answer"),
    ("sem conexão", "offline"),
    ("sem limites informados", "no limits reported"),
    (
        "sem login por assinatura",
        "not signed in with a subscription",
    ),
    ("sem login do chatgpt", "not signed in to ChatGPT"),
    (
        "Desligado até a renovação semanal",
        "Off until weekly reset",
    ),
    (
        "sem login — entre no agy",
        "not signed in — sign in with agy",
    ),
    ("sem login", "not signed in"),
    ("não conectado", "not connected"),
    ("sem assinatura go", "no Go subscription"),
    ("sem assinatura", "no subscription"),
    ("assinatura inativa", "inactive subscription"),
    ("sem dados", "no data"),
    ("arquivo de login ilegível", "unreadable login file"),
    (
        "login expirado — abra o agente para renovar",
        "login expired — open the agent to renew it",
    ),
    (
        "login expirado — entre de novo no Claude Code",
        "login expired — sign in to Claude Code again",
    ),
    (
        "limite de consultas — tentando de novo em breve",
        "rate-limited — retrying soon",
    ),
    ("sem dados novos", "no fresh data"),
];

impl Lang {
    pub fn t(self, pt: &'static str, en: &'static str) -> &'static str {
        match self {
            Lang::Pt => pt,
            Lang::En => en,
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Lang::Pt => Lang::En,
            Lang::En => Lang::Pt,
        }
    }

    /// Short code shown on the language button.
    pub fn code(self) -> &'static str {
        self.t("PT", "EN")
    }

    /// Translate a provider string. Unknown text is returned unchanged.
    pub fn data(self, s: &str) -> String {
        if self == Lang::Pt {
            return s.to_string();
        }
        s.split(" · ")
            .map(translate_part)
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

fn translate_part(part: &str) -> String {
    if let Some(code) = part.strip_prefix("serviço respondeu ") {
        return format!("service answered {code}");
    }
    // "há 3h 20m": how old a reading is.
    if let Some(age) = part.strip_prefix("há ") {
        return format!("{age} ago");
    }
    let lower = part.to_lowercase();
    let Some((_, en)) = DATA.iter().find(|(pt, _)| pt.to_lowercase() == lower) else {
        return part.to_string();
    };
    // Keep the original capitalization of the first letter.
    let upper = part.chars().next().is_some_and(char::is_uppercase);
    let mut c = en.chars();
    match c.next() {
        Some(f) if upper => f.to_uppercase().collect::<String>() + c.as_str(),
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_provider_text() {
        assert_eq!(Lang::En.data("Semanal"), "Weekly");
        assert_eq!(Lang::En.data("Auto · semanal"), "Auto · weekly");
        assert_eq!(Lang::En.data("sem conexão"), "offline");
        assert_eq!(
            Lang::En.data(crate::model::STALE),
            "outdated — over 25 min old"
        );
        assert_eq!(
            Lang::En.data("login expirado — entre de novo no Claude Code"),
            "login expired — sign in to Claude Code again"
        );
        assert_eq!(Lang::En.data("sem dados novos"), "no fresh data");
        assert_eq!(Lang::En.data("há 3h 20m"), "3h 20m ago");
        assert_eq!(Lang::En.data("há 15 min"), "15 min ago");
        assert_eq!(Lang::Pt.data("há 3h 20m"), "há 3h 20m");
        assert_eq!(
            Lang::En.data("sem login — entre no agy"),
            "not signed in — sign in with agy"
        );
        assert_eq!(
            Lang::En.data("serviço respondeu 500"),
            "service answered 500"
        );
        assert_eq!(Lang::En.data("sem assinatura"), "no subscription");
        assert_eq!(
            Lang::En.data(crate::providers::INACTIVE),
            "inactive subscription"
        );
        assert_eq!(Lang::En.data("Gemini 4 Argon"), "Gemini 4 Argon");
        assert_eq!(Lang::Pt.data("Semanal"), "Semanal");
    }
}

//! Codex (ChatGPT plan) limits: `GET chatgpt.com/backend-api/wham/usage` with the ChatGPT sign-in
//! Codex CLI keeps in `~/.codex/auth.json` (or `$CODEX_HOME/auth.json`).

use super::{
    Fetched, INACTIVE, Source, agent, from_epoch, label_for_minutes, num, read_json, status_error,
};
use crate::model::{Group, Provider, Window};
use chrono::Utc;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

const URL: &str = "https://chatgpt.com/backend-api/wham/usage";

pub fn source() -> Source {
    Source {
        key: "codex".into(),
        provider: Provider::Codex,
        fetch: Arc::new(fetch),
        min_interval: None,
        optional: false,
        remember: false,
        account: None,
        // The ChatGPT account id in the sign-in file, so a reading made under another account
        // is not shown after a switch.
        identity: read_json(&home().join("auth.json")).ok().and_then(|a| {
            a.pointer("/tokens/account_id")
                .and_then(Value::as_str)
                .map(crate::fit::opaque)
        }),
    }
}

fn home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".codex"))
}

fn fetch() -> Result<Fetched, String> {
    let auth = read_json(&home().join("auth.json"))?;
    let token = auth
        .pointer("/tokens/access_token")
        .and_then(Value::as_str)
        .ok_or("sem login do ChatGPT")?;
    let mut req = agent()
        .get(URL)
        .header("Authorization", &format!("Bearer {token}"));
    if let Some(id) = auth.pointer("/tokens/account_id").and_then(Value::as_str) {
        req = req.header("ChatGPT-Account-Id", id);
    }
    let mut resp = req.call().map_err(|_| "sem conexão".to_string())?;
    if !resp.status().is_success() {
        return Err(status_error(resp.status().as_u16()));
    }
    let body: Value = resp
        .body_mut()
        .read_json()
        .map_err(|_| "resposta inesperada".to_string())?;
    parse(
        &body,
        auth.pointer("/tokens/account_id").and_then(Value::as_str),
    )
}

/// The limits in a usage reply, for the ChatGPT account `account_id`.
fn parse(body: &Value, account_id: Option<&str>) -> Result<Fetched, String> {
    // A lapsed subscription falls back to the free plan: the card hides until it is paid again.
    if is_inactive(body) {
        return Err(INACTIVE.into());
    }
    let limits = body.get("rate_limit").ok_or("sem limites informados")?;
    let mut windows = Vec::new();
    for key in ["primary_window", "secondary_window"] {
        let Some(w) = limits.get(key).filter(|w| w.is_object()) else {
            continue;
        };
        let Some(used) = w.get("used_percent").and_then(num) else {
            continue;
        };
        let secs = w.get("limit_window_seconds").and_then(num).unwrap_or(0.0) as u64;
        let reset = w
            .get("reset_at")
            .and_then(num)
            .and_then(|n| from_epoch(n as i64))
            .or_else(|| {
                let after = w.get("reset_after_seconds").and_then(num)?;
                Utc::now().checked_add_signed(chrono::Duration::try_seconds(after as i64)?)
            });
        let mut win =
            Window::new(label_for_minutes(secs / 60), 1.0 - used as f32 / 100.0).resets(reset);
        if secs > 0 {
            win = win.length_mins(secs / 60);
        }
        windows.push(win);
    }
    if windows.is_empty() {
        return Err("sem limites informados".into());
    }
    Ok(Fetched {
        groups: vec![Group {
            note: None,
            tip: None,
            name: String::new(),
            windows,
        }],
        account: None,
        title: None,
        // The ChatGPT account id, made opaque: the same sign-in folder may hold another
        // account later.
        id: account_id.map(crate::fit::opaque),
        plan: body
            .get("plan_type")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// No paid ChatGPT plan behind this sign-in.
fn is_inactive(body: &Value) -> bool {
    matches!(
        body.get("plan_type").and_then(Value::as_str),
        Some("free" | "guest")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reading_names_its_account_and_plan_without_keeping_either_id() {
        let body = serde_json::json!({
            "plan_type": "plus",
            "rate_limit": {"primary_window": {"used_percent": 20, "limit_window_seconds": 18000}},
        });
        let f = parse(&body, Some("acct-123")).unwrap();
        assert_eq!(f.plan.as_deref(), Some("plus"));
        let id = f.id.expect("an id");
        assert!(!id.contains("acct-123"));
        assert_eq!(
            parse(&body, Some("acct-123")).unwrap().id.as_deref(),
            Some(id.as_str())
        );
        assert_ne!(
            parse(&body, Some("acct-456")).unwrap().id.as_deref(),
            Some(id.as_str())
        );
        assert_eq!(parse(&body, None).unwrap().id, None);
    }

    #[test]
    fn free_plan_is_inactive() {
        assert!(is_inactive(&serde_json::json!({"plan_type": "free"})));
        assert!(!is_inactive(&serde_json::json!({"plan_type": "plus"})));
        assert!(!is_inactive(&serde_json::json!({})));
    }
}

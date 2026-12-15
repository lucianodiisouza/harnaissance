//! The AI providers harn may call with an API key, and the Test call that
//! checks a key. Keys live in `Registry` (see `projects.rs`); this module
//! only knows the providers and how to reach them.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Serialize;

/// One provider: its id, display name, default base URL and the env var a
/// CLI expects its key in. Adding a provider means adding one entry.
pub struct Provider {
    pub id: &'static str,
    pub name: &'static str,
    pub base_url: Option<&'static str>,
    pub env_var: &'static str,
}

pub const PROVIDERS: &[Provider] = &[
    Provider {
        id: "openrouter",
        name: "OpenRouter",
        base_url: Some("https://openrouter.ai"),
        env_var: "OPENROUTER_API_KEY",
    },
    Provider {
        id: "anthropic",
        name: "Anthropic API",
        base_url: Some("https://api.anthropic.com"),
        env_var: "ANTHROPIC_API_KEY",
    },
    Provider {
        id: "openai",
        name: "OpenAI",
        base_url: Some("https://api.openai.com"),
        env_var: "OPENAI_API_KEY",
    },
    Provider {
        id: "google",
        name: "Google",
        base_url: Some("https://generativelanguage.googleapis.com"),
        env_var: "GEMINI_API_KEY",
    },
];

/// Whether a provider's key is set, never the key itself.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub id: String,
    pub name: String,
    pub set: bool,
    /// Milliseconds since the epoch, when the key was stored.
    pub set_at: Option<u64>,
}

pub fn get(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

/// Checks `id` is a known provider and `key` is not blank; returns the
/// trimmed key.
pub fn validate(id: &str, key: &str) -> anyhow::Result<String> {
    if get(id).is_none() {
        anyhow::bail!("unknown provider: {id}");
    }
    let key = key.trim();
    if key.is_empty() {
        anyhow::bail!("the key is empty");
    }
    Ok(key.to_string())
}

/// The text with every occurrence of `key` replaced.
pub fn redact(text: &str, key: &str) -> String {
    let key = key.trim();
    if key.is_empty() {
        return text.to_string();
    }
    text.replace(key, "[redacted]")
}

/// The env vars to give an agent: only the chosen provider's, only when
/// both a provider and its key exist.
pub fn env_for(provider: Option<&str>, key: Option<&str>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if let (Some(p), Some(key)) = (provider.and_then(get), key) {
        let key = key.trim();
        if !key.is_empty() {
            env.insert(p.env_var.to_string(), key.to_string());
        }
    }
    env
}

fn base_url(p: &Provider) -> String {
    let var = format!("HARN_PROVIDER_URL_{}", p.id.to_uppercase());
    std::env::var(var)
        .ok()
        .filter(|u| !u.trim().is_empty())
        .or_else(|| p.base_url.map(String::from))
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_string()
}

/// Makes the cheapest authenticated call for the provider. The error text
/// never contains the key.
pub fn test(id: &str, key: &str) -> Result<(), String> {
    let p = get(id).ok_or_else(|| format!("unknown provider: {id}"))?;
    let key = key.trim();
    if key.is_empty() {
        return Err("the key is empty".into());
    }
    let base = base_url(p);
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into();
    let result = match p.id {
        "openrouter" => agent
            .get(&format!("{base}/api/v1/key"))
            .header("Authorization", &format!("Bearer {key}"))
            .call(),
        "anthropic" => agent
            .get(&format!("{base}/v1/models"))
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01")
            .call(),
        "openai" => agent
            .get(&format!("{base}/v1/models"))
            .header("Authorization", &format!("Bearer {key}"))
            .call(),
        _ => agent
            .get(&format!("{base}/v1beta/models"))
            .header("x-goog-api-key", key)
            .call(),
    };
    match result {
        Ok(_) => Ok(()),
        Err(e) => Err(redact(&format!("{} check failed: {e}", p.name), key)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Answers one request with `status`.
    fn fake(status: u16) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let body = "{}";
                let _ = write!(
                    s,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url
    }

    #[test]
    fn the_table_has_the_four_providers() {
        assert_eq!(get("openrouter").unwrap().env_var, "OPENROUTER_API_KEY");
        assert_eq!(get("anthropic").unwrap().env_var, "ANTHROPIC_API_KEY");
        assert_eq!(get("openai").unwrap().env_var, "OPENAI_API_KEY");
        assert_eq!(get("google").unwrap().env_var, "GEMINI_API_KEY");
        assert!(get("nope").is_none());
    }

    #[test]
    fn unknown_ids_and_empty_keys_are_rejected() {
        assert!(validate("nope", "k").is_err());
        assert!(validate("openai", "  ").is_err());
        assert_eq!(validate("openai", " k \n").unwrap(), "k");
        assert!(test("nope", "k").is_err());
        assert!(test("openai", "").is_err());
    }

    #[test]
    fn env_for_injects_only_the_chosen_provider() {
        let env = env_for(Some("openai"), Some("sk-1"));
        assert_eq!(env.len(), 1);
        assert_eq!(env.get("OPENAI_API_KEY").map(String::as_str), Some("sk-1"));
        assert!(env_for(None, Some("sk-1")).is_empty());
        assert!(env_for(Some("openai"), None).is_empty());
        assert!(env_for(Some("openai"), Some(" ")).is_empty());
        assert!(env_for(Some("nope"), Some("sk-1")).is_empty());
    }

    #[test]
    fn redact_removes_the_key() {
        assert_eq!(
            redact("bad sk-123 and sk-123", "sk-123"),
            "bad [redacted] and [redacted]"
        );
        assert_eq!(redact("same", ""), "same");
    }

    #[test]
    fn test_call_ok_on_200() {
        std::env::set_var("HARN_PROVIDER_URL_OPENROUTER", fake(200));
        assert_eq!(test("openrouter", "sk-good"), Ok(()));
    }

    #[test]
    fn test_call_error_on_401_never_has_the_key() {
        std::env::set_var("HARN_PROVIDER_URL_ANTHROPIC", fake(401));
        let err = test("anthropic", "sk-secret-key").unwrap_err();
        assert!(err.contains("401"), "{err}");
        assert!(!err.contains("sk-secret-key"), "{err}");
    }
}

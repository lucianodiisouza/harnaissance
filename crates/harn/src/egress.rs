//! What a card's container tried to reach under `[env] network = "allowlist"`:
//! the proxy's access log read into one row per host, and written to the run
//! log as `egress` events so the card can list the denied hosts.

use std::process::{Command, Stdio};

use serde::Serialize;
use serde_json::json;

use crate::runlog::RunLog;

/// Where the proxy writes its access log in its container.
pub const ACCESS_LOG: &str = "/var/log/squid/harn-access.log";

/// The docker name of the proxy beside a card's container.
pub fn proxy_name(container: &str) -> String {
    format!("{container}-proxy")
}

/// Whether `host` is `allowed` or a subdomain of it.
fn covers(allowed: &str, host: &str) -> bool {
    host == allowed || host.ends_with(&format!(".{allowed}"))
}

/// One host a card's container tried to reach and how many times.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Egress {
    pub host: String,
    pub allowed: bool,
    pub count: u32,
}

const METHODS: [&str; 8] = [
    "CONNECT", "GET", "POST", "HEAD", "PUT", "DELETE", "OPTIONS", "PATCH",
];

/// The host of a request target: a CONNECT `host:port` or a URL, without
/// scheme, credentials, path or port.
fn host_of(target: &str) -> String {
    let t = target.split_once("://").map_or(target, |(_, r)| r);
    let t = t.split(['/', '?']).next().unwrap_or("");
    let t = t.rsplit('@').next().unwrap_or("");
    let t = match t.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => h,
        _ => t,
    };
    t.trim_matches(['[', ']']).to_ascii_lowercase()
}

/// Reads the proxy's access log into one row per host and outcome, in order
/// of first appearance. A request is denied when the proxy says
/// `TCP_DENIED`; one that went through counts as allowed when `allowed`
/// covers it (an empty list covers everything).
pub fn parse_access_log(text: &str, allowed: &[String]) -> Vec<Egress> {
    let mut out: Vec<Egress> = Vec::new();
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let Some(si) = tokens.iter().position(|t| {
            t.split_once('/').is_some_and(|(a, b)| {
                a.contains('_')
                    && a.chars().all(|c| c.is_ascii_uppercase() || c == '_')
                    && !b.is_empty()
                    && b.chars().all(|c| c.is_ascii_digit())
            })
        }) else {
            continue;
        };
        let target = match tokens.iter().position(|t| METHODS.contains(t)) {
            Some(m) => tokens.get(m + 1),
            None => tokens.get(si + 1),
        };
        let Some(target) = target else { continue };
        let host = host_of(target);
        if host.is_empty() || host == "-" {
            continue;
        }
        let ok = !tokens[si].starts_with("TCP_DENIED")
            && (allowed.is_empty() || allowed.iter().any(|a| covers(a, &host)));
        match out.iter_mut().find(|e| e.host == host && e.allowed == ok) {
            Some(e) => e.count += 1,
            None => out.push(Egress {
                host,
                allowed: ok,
                count: 1,
            }),
        }
    }
    out
}

/// Reads the proxy container's access log with `docker` (the program) and
/// writes one `egress` event per host to the run log. Does nothing when
/// docker or the proxy cannot be read.
pub fn record(log: &mut RunLog, docker: &str, proxy: &str, allowed: &[String]) {
    let Ok(out) = Command::new(docker)
        .args(["exec", proxy, "cat", ACCESS_LOG])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for e in parse_access_log(&text, allowed) {
        let _ = log.event(
            "egress",
            &json!({ "host": e.host, "allowed": e.allowed, "count": e.count }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|h| h.to_string()).collect()
    }

    #[test]
    fn the_log_gives_allowed_and_denied_hosts_with_counts() {
        let log = "\
1700000000.100 172.18.0.2 CONNECT api.anthropic.com:443 TCP_TUNNEL/200
1700000000.200 172.18.0.2 CONNECT example.com:443 TCP_DENIED/403
1700000000.300 172.18.0.2 CONNECT evil.test:443 TCP_DENIED/403
1700000000.400 172.18.0.2 CONNECT evil.test:443 TCP_DENIED/403
1700000000.500 172.18.0.2 GET http://Crates.io/index/x TCP_MISS/200
";
        let got = parse_access_log(log, &s(&["api.anthropic.com", "crates.io"]));
        let pick = |allowed: bool| -> Vec<(&str, u32)> {
            got.iter()
                .filter(|e| e.allowed == allowed)
                .map(|e| (e.host.as_str(), e.count))
                .collect()
        };
        assert_eq!(pick(true), [("api.anthropic.com", 1), ("crates.io", 1)]);
        assert_eq!(pick(false), [("example.com", 1), ("evil.test", 2)]);
    }

    #[test]
    fn the_status_may_come_before_the_target() {
        let got = parse_access_log("TCP_TUNNEL/200 api.anthropic.com:443\n", &[]);
        assert_eq!(
            got,
            [Egress {
                host: "api.anthropic.com".into(),
                allowed: true,
                count: 1
            }]
        );
    }
}

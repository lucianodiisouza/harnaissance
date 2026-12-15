//! Generic OpenID Connect login (authorization code + PKCE S256) for
//! `AuthMode::Oidc`: discovery, building the authorization URL, exchanging
//! the code, validating the ID token, and the email/domain allowlist.
//! `serve.rs` owns the state/nonce bookkeeping and the session.

use crate::projects::OidcSettings;
use anyhow::{anyhow, bail, Context, Result};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::Path;

/// The parts of the provider's discovery document harn uses.
#[derive(Debug, Clone, Deserialize)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
}

/// Who the provider says logged in.
#[derive(Debug, Clone, PartialEq)]
pub struct Identity {
    pub email: String,
}

fn get_text(url: &str) -> Result<String> {
    ureq::get(url)
        .call()
        .with_context(|| format!("fetching {url}"))?
        .body_mut()
        .read_to_string()
        .with_context(|| format!("reading {url}"))
}

/// Fetches `<issuer>/.well-known/openid-configuration` and checks that it
/// names the same issuer.
pub fn discover(issuer: &str) -> Result<Discovery> {
    let url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let d: Discovery =
        serde_json::from_str(&get_text(&url)?).context("parsing the discovery document")?;
    if d.issuer.trim_end_matches('/') != issuer.trim_end_matches('/') {
        bail!(
            "the discovery document names issuer {}, not {issuer}",
            d.issuer
        );
    }
    Ok(d)
}

/// The JWKS (raw JSON) the provider signs ID tokens with.
pub fn fetch_jwks(d: &Discovery) -> Result<String> {
    get_text(&d.jwks_uri)
}

/// The client secret, from the env var or the 0600 file named in `cfg`.
pub fn client_secret(cfg: &OidcSettings) -> Result<String> {
    if let Some(name) = cfg.client_secret_env.as_deref().filter(|n| !n.is_empty()) {
        return std::env::var(name)
            .map_err(|_| anyhow!("the OIDC client secret variable {name} is not set"));
    }
    if let Some(path) = cfg.client_secret_file.as_deref().filter(|p| !p.is_empty()) {
        return read_secret_file(Path::new(path));
    }
    bail!("no OIDC client secret: set clientSecretEnv or clientSecretFile")
}

fn read_secret_file(path: &Path) -> Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)
            .with_context(|| format!("reading {}", path.display()))?
            .permissions()
            .mode();
        if mode & 0o077 != 0 {
            bail!(
                "{} must not be readable by group or others (chmod 600)",
                path.display()
            );
        }
    }
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(text.trim().to_string())
}

/// Base64url without padding.
pub fn b64url(bytes: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0] as u32,
            *chunk.get(1).unwrap_or(&0) as u32,
            *chunk.get(2).unwrap_or(&0) as u32,
        ];
        let n = (b[0] << 16) | (b[1] << 8) | b[2];
        out.push(CHARS[((n >> 18) & 63) as usize] as char);
        out.push(CHARS[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(CHARS[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(CHARS[(n & 63) as usize] as char);
        }
    }
    out
}

/// The PKCE S256 challenge for `verifier`.
pub fn pkce_challenge(verifier: &str) -> String {
    b64url(&Sha256::digest(verifier.as_bytes()))
}

/// Percent-encodes everything but the RFC 3986 unreserved characters.
pub fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Where to send the browser to log in.
pub fn authorization_url(
    d: &Discovery,
    cfg: &OidcSettings,
    state: &str,
    nonce: &str,
    challenge: &str,
) -> String {
    let sep = if d.authorization_endpoint.contains('?') {
        '&'
    } else {
        '?'
    };
    format!(
        "{}{sep}response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&nonce={}\
         &code_challenge={}&code_challenge_method=S256",
        d.authorization_endpoint,
        percent_encode(&cfg.client_id),
        percent_encode(&cfg.redirect_url),
        percent_encode("openid email"),
        percent_encode(state),
        percent_encode(nonce),
        challenge,
    )
}

/// Exchanges the authorization `code` for the raw ID token.
pub fn exchange_code(
    d: &Discovery,
    cfg: &OidcSettings,
    secret: &str,
    code: &str,
    verifier: &str,
) -> Result<String> {
    #[derive(Deserialize)]
    struct Token {
        id_token: String,
    }
    let text = ureq::post(&d.token_endpoint)
        .send_form([
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", cfg.redirect_url.as_str()),
            ("client_id", cfg.client_id.as_str()),
            ("client_secret", secret),
            ("code_verifier", verifier),
        ])
        .context("exchanging the authorization code")?
        .body_mut()
        .read_to_string()
        .context("reading the token response")?;
    let t: Token = serde_json::from_str(&text).context("the token response has no id_token")?;
    Ok(t.id_token)
}

#[derive(Debug, Deserialize)]
struct Jwk {
    kid: Option<String>,
    n: String,
    e: String,
}

#[derive(Debug, Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Debug, Deserialize)]
struct Claims {
    email: Option<String>,
    email_verified: Option<bool>,
    nonce: Option<String>,
}

/// Verifies the ID token's signature (against `jwks_json`), issuer,
/// audience, expiry and nonce, and returns who it names.
pub fn verify_id_token(
    jwt: &str,
    jwks_json: &str,
    issuer: &str,
    client_id: &str,
    nonce: &str,
) -> Result<Identity> {
    let jwks: Jwks = serde_json::from_str(jwks_json).context("parsing the provider's JWKS")?;
    let header = decode_header(jwt).context("decoding the ID token header")?;
    let jwk = jwks
        .keys
        .iter()
        .find(|k| header.kid.is_none() || k.kid == header.kid)
        .ok_or_else(|| anyhow!("no matching key in the provider's JWKS"))?;
    let key = DecodingKey::from_rsa_components(&jwk.n, &jwk.e)
        .context("building an RSA key from the JWKS")?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_audience(&[client_id]);
    // Accept the issuer with or without a trailing slash.
    validation.set_issuer(&[
        issuer.trim_end_matches('/'),
        &format!("{}/", issuer.trim_end_matches('/')),
    ]);
    let claims = decode::<Claims>(jwt, &key, &validation)
        .context("verifying the ID token")?
        .claims;
    if claims.nonce.as_deref() != Some(nonce) {
        bail!("the ID token's nonce does not match this login");
    }
    if claims.email_verified == Some(false) {
        bail!("the provider says the email address is not verified");
    }
    let email = claims
        .email
        .filter(|e| !e.is_empty())
        .ok_or_else(|| anyhow!("the ID token has no email claim"))?;
    Ok(Identity { email })
}

/// Whether `email` is on the allowlist: listed exactly, or in a listed
/// domain. Case-insensitive. An empty allowlist allows no one.
pub fn is_allowed(email: &str, cfg: &OidcSettings) -> bool {
    let email = email.trim().to_lowercase();
    if cfg
        .allowed_emails
        .iter()
        .any(|e| e.trim().to_lowercase() == email)
    {
        return true;
    }
    match email.rsplit_once('@') {
        Some((_, domain)) => cfg
            .allowed_domains
            .iter()
            .any(|d| d.trim().trim_start_matches('@').to_lowercase() == domain),
        None => false,
    }
}

/// A fake OIDC provider on a local port, for tests here and in `serve.rs`.
#[cfg(test)]
pub(crate) mod support {
    use std::sync::{Arc, Mutex};

    pub(crate) struct Fake {
        pub(crate) base: String,
        pub(crate) private_pem: String,
        pub(crate) kid: String,
        /// Claims the token endpoint signs into the next ID token.
        pub(crate) claims: Arc<Mutex<serde_json::Value>>,
        /// The `code_verifier` of the last token request.
        pub(crate) verifier: Arc<Mutex<String>>,
    }

    pub(crate) fn fake() -> Fake {
        let (private_pem, jwks, kid) = crate::cfaccess::support::keypair();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr().to_ip().unwrap());
        let claims = Arc::new(Mutex::new(serde_json::json!({})));
        let verifier = Arc::new(Mutex::new(String::new()));
        let (b, c, v, pem, k) = (
            base.clone(),
            claims.clone(),
            verifier.clone(),
            private_pem.clone(),
            kid.clone(),
        );
        std::thread::spawn(move || {
            for mut req in server.incoming_requests() {
                let url = req.url().to_string();
                let body = match url.as_str() {
                    "/.well-known/openid-configuration" => serde_json::json!({
                        "issuer": b,
                        "authorization_endpoint": format!("{b}/authorize"),
                        "token_endpoint": format!("{b}/token"),
                        "jwks_uri": format!("{b}/jwks"),
                    })
                    .to_string(),
                    "/jwks" => jwks.clone(),
                    "/token" => {
                        let mut form = String::new();
                        std::io::Read::read_to_string(req.as_reader(), &mut form).unwrap();
                        if let Some(x) = form
                            .split('&')
                            .find_map(|p| p.strip_prefix("code_verifier="))
                        {
                            *v.lock().unwrap() = x.to_string();
                        }
                        let jwt = crate::cfaccess::support::sign(&pem, &k, &c.lock().unwrap());
                        serde_json::json!({ "id_token": jwt }).to_string()
                    }
                    _ => {
                        let _ = req
                            .respond(tiny_http::Response::from_string("no").with_status_code(404));
                        continue;
                    }
                };
                let _ = req.respond(tiny_http::Response::from_string(body));
            }
        });
        Fake {
            base,
            private_pem,
            kid,
            claims,
            verifier,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::support::fake;
    use super::*;

    fn cfg(emails: &[&str], domains: &[&str]) -> OidcSettings {
        OidcSettings {
            allowed_emails: emails.iter().map(|s| s.to_string()).collect(),
            allowed_domains: domains.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn allowlist_matches_emails_and_domains_case_insensitively() {
        let c = cfg(&["Bob@Example.com"], &["corp.io"]);
        assert!(is_allowed("bob@example.com", &c));
        assert!(is_allowed("anyone@CORP.io", &c));
        assert!(!is_allowed("eve@example.com", &c));
        assert!(!is_allowed("eve@evilcorp.io", &c));
        assert!(!is_allowed("bob@example.com", &cfg(&[], &[])));
    }

    #[test]
    fn pkce_challenge_matches_the_rfc_example() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn discovery_reads_the_provider_document() {
        let f = fake();
        let d = discover(&f.base).unwrap();
        assert_eq!(d.token_endpoint, format!("{}/token", f.base));
        assert!(discover(&format!("{}/other", f.base)).is_err());
    }

    #[test]
    fn id_token_checks_issuer_audience_and_nonce() {
        let f = fake();
        let jwks = fetch_jwks(&discover(&f.base).unwrap()).unwrap();
        let good = serde_json::json!({
            "iss": f.base, "aud": "cid", "exp": 9_999_999_999u64,
            "email": "a@b.com", "nonce": "n1",
        });
        let sign =
            |c: &serde_json::Value| crate::cfaccess::support::sign(&f.private_pem, &f.kid, c);
        let ok = verify_id_token(&sign(&good), &jwks, &f.base, "cid", "n1").unwrap();
        assert_eq!(ok.email, "a@b.com");
        let with = |k: &str, v: serde_json::Value| {
            let mut c = good.clone();
            c[k] = v;
            sign(&c)
        };
        assert!(verify_id_token(
            &with("iss", "http://evil".into()),
            &jwks,
            &f.base,
            "cid",
            "n1"
        )
        .is_err());
        assert!(
            verify_id_token(&with("aud", "other".into()), &jwks, &f.base, "cid", "n1").is_err()
        );
        assert!(verify_id_token(&with("exp", 1.into()), &jwks, &f.base, "cid", "n1").is_err());
        assert!(verify_id_token(&sign(&good), &jwks, &f.base, "cid", "n2").is_err());
    }
}

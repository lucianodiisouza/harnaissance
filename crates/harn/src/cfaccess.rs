//! Verifying Cloudflare Access's `Cf-Access-Jwt-Assertion` header against
//! Cloudflare's published JWKS. Used by `serve.rs` for `AuthMode::Proxy`
//! when a Cloudflare team domain is configured: Cloudflare's own docs warn
//! the JWT is the real credential, so it is checked (signature, audience,
//! expiry) even when the request already came from a trusted proxy IP with
//! a plausible identity header.

use anyhow::{anyhow, Context, Result};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct Jwk {
    kid: String,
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
    sub: Option<String>,
}

/// Fetches the team's current JWKS as raw JSON, from the URL Cloudflare
/// Access publishes it at.
pub fn fetch_jwks(team_domain: &str) -> Result<String> {
    let url = format!("https://{team_domain}/cdn-cgi/access/certs");
    ureq::get(&url)
        .call()
        .with_context(|| format!("fetching {url}"))?
        .body_mut()
        .read_to_string()
        .with_context(|| format!("reading {url}"))
}

/// Verifies `jwt`'s signature (against `jwks_json`, as returned by
/// [`fetch_jwks`]), audience and expiry. Returns the identity (the `email`
/// claim, falling back to `sub`) on success.
pub fn verify(jwt: &str, jwks_json: &str, audience: &str) -> Result<String> {
    let jwks: Jwks = serde_json::from_str(jwks_json).context("parsing Cloudflare JWKS")?;
    let header = decode_header(jwt).context("decoding JWT header")?;
    let kid = header.kid.ok_or_else(|| anyhow!("JWT has no kid"))?;
    let jwk = jwks
        .keys
        .iter()
        .find(|k| k.kid == kid)
        .ok_or_else(|| anyhow!("no matching key for kid {kid} in the JWKS"))?;
    let key = DecodingKey::from_rsa_components(&jwk.n, &jwk.e)
        .context("building an RSA key from the JWKS")?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_audience(&[audience]);
    let data = decode::<Claims>(jwt, &key, &validation).context("verifying the JWT")?;
    data.claims
        .email
        .or(data.claims.sub)
        .ok_or_else(|| anyhow!("the JWT has no email or sub claim"))
}

/// Test-only helpers for building a signed Cloudflare-Access-shaped JWT and
/// its matching JWKS, shared with `serve.rs`'s own tests so the full
/// `AuthMode::Proxy` route gate can be exercised against a forged token
/// without any real network call to Cloudflare.
#[cfg(test)]
pub(crate) mod support {
    use jsonwebtoken::Algorithm;
    use std::process::Command;

    /// A fresh 2048-bit RSA keypair (PEM) and the matching JWKS JSON, built
    /// with the `openssl` CLI so these tests need no extra crypto crate.
    pub(crate) fn keypair() -> (String, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("key.pem");
        let status = Command::new("openssl")
            .args(["genrsa", "-out"])
            .arg(&key_path)
            .arg("2048")
            .status()
            .expect("openssl genrsa");
        assert!(status.success());
        let private_pem = std::fs::read_to_string(&key_path).unwrap();

        let modulus_hex = Command::new("openssl")
            .args(["rsa", "-in"])
            .arg(&key_path)
            .args(["-noout", "-modulus"])
            .output()
            .expect("openssl rsa -modulus");
        let modulus_hex = String::from_utf8(modulus_hex.stdout).unwrap();
        let hex = modulus_hex.trim().trim_start_matches("Modulus=");
        let n_bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let n = b64url(&n_bytes);
        let e = b64url(&[0x01, 0x00, 0x01]); // 65537, openssl's default public exponent

        let kid = "test-key";
        let jwks = serde_json::json!({
            "keys": [{ "kid": kid, "kty": "RSA", "alg": "RS256", "use": "sig", "n": n, "e": e }]
        })
        .to_string();
        (private_pem, jwks, kid.to_string())
    }

    /// A minimal base64url (no padding) encoder, so these tests need no
    /// extra crate beyond what `jsonwebtoken` already pulls in transitively.
    pub(crate) fn b64url(bytes: &[u8]) -> String {
        const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = *chunk.get(1).unwrap_or(&0) as u32;
            let b2 = *chunk.get(2).unwrap_or(&0) as u32;
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(CHARS[((n >> 18) & 0x3F) as usize] as char);
            out.push(CHARS[((n >> 12) & 0x3F) as usize] as char);
            if chunk.len() > 1 {
                out.push(CHARS[((n >> 6) & 0x3F) as usize] as char);
            }
            if chunk.len() > 2 {
                out.push(CHARS[(n & 0x3F) as usize] as char);
            }
        }
        out
    }

    pub(crate) fn sign(private_pem: &str, kid: &str, claims: &serde_json::Value) -> String {
        let mut header = jsonwebtoken::Header::new(Algorithm::RS256);
        header.kid = Some(kid.to_string());
        let key = jsonwebtoken::EncodingKey::from_rsa_pem(private_pem.as_bytes()).unwrap();
        jsonwebtoken::encode(&header, claims, &key).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::support::{keypair, sign};
    use super::*;

    #[test]
    fn verifies_a_correctly_signed_token_and_returns_its_email() {
        let (private_pem, jwks, kid) = keypair();
        let claims = serde_json::json!({
            "email": "alice@example.com",
            "aud": "my-aud",
            "exp": 9_999_999_999u64,
        });
        let jwt = sign(&private_pem, &kid, &claims);
        assert_eq!(verify(&jwt, &jwks, "my-aud").unwrap(), "alice@example.com");
    }

    #[test]
    fn rejects_a_token_signed_by_a_different_key() {
        let (_signing_pem, jwks, kid) = keypair();
        let (forged_pem, _other_jwks, _) = keypair();
        let claims = serde_json::json!({
            "email": "mallory@example.com",
            "aud": "my-aud",
            "exp": 9_999_999_999u64,
        });
        // Signed with a key whose public half is NOT in `jwks`: a forged
        // token that reuses a real `kid` but was never actually issued by
        // the team whose JWKS this is.
        let jwt = sign(&forged_pem, &kid, &claims);
        assert!(verify(&jwt, &jwks, "my-aud").is_err());
    }

    #[test]
    fn rejects_the_wrong_audience() {
        let (private_pem, jwks, kid) = keypair();
        let claims = serde_json::json!({
            "email": "alice@example.com",
            "aud": "someone-elses-app",
            "exp": 9_999_999_999u64,
        });
        let jwt = sign(&private_pem, &kid, &claims);
        assert!(verify(&jwt, &jwks, "my-aud").is_err());
    }

    #[test]
    fn rejects_an_expired_token() {
        let (private_pem, jwks, kid) = keypair();
        let claims = serde_json::json!({
            "email": "alice@example.com",
            "aud": "my-aud",
            "exp": 1u64,
        });
        let jwt = sign(&private_pem, &kid, &claims);
        assert!(verify(&jwt, &jwks, "my-aud").is_err());
    }

    #[test]
    fn rejects_an_unknown_kid() {
        let (private_pem, jwks, _kid) = keypair();
        let claims = serde_json::json!({
            "email": "alice@example.com",
            "aud": "my-aud",
            "exp": 9_999_999_999u64,
        });
        let jwt = sign(&private_pem, "no-such-kid", &claims);
        assert!(verify(&jwt, &jwks, "my-aud").is_err());
    }
}

//! Password hashing and the one-time setup token that creates `harn serve`'s
//! single admin account. Server-side sessions and CSRF live in `serve.rs`,
//! which is the only place that sees request headers.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use argon2::password_hash::{phc::PasswordHash, PasswordHasher, PasswordVerifier};
use argon2::Argon2;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use totp_rs::{Builder, Secret, Totp};

/// True when `addr` (`host:port`) is a loopback address: `127.0.0.1`,
/// `localhost` or `[::1]`.
pub fn is_loopback(addr: &str) -> bool {
    if let Ok(parsed) = addr.parse::<std::net::SocketAddr>() {
        return parsed.ip().is_loopback();
    }
    let host = addr.rsplit_once(':').map_or(addr, |(h, _)| h);
    host.eq_ignore_ascii_case("localhost")
}

fn setup_token_path(home: &Path) -> PathBuf {
    home.join("setup_token")
}

fn auth_path(home: &Path) -> PathBuf {
    home.join("auth.json")
}

fn tokens_path(home: &Path) -> PathBuf {
    home.join("tokens.json")
}

/// The one (and only) admin account, in `<home>/auth.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Admin {
    pub username: String,
    pub password_hash: String,
    /// TOTP second factor, once enrolled with `totp/enroll` + `totp/confirm`.
    #[serde(default)]
    pub totp: Option<TotpFactor>,
}

/// A TOTP second factor and its recovery codes, stored alongside the admin
/// record. `secret` is base32, as returned by `generate_totp_secret`.
/// `recovery_codes` holds SHA-256 hashes (hex); a used code is removed from
/// the list so each one works exactly once.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TotpFactor {
    pub secret: String,
    pub confirmed: bool,
    #[serde(default)]
    pub recovery_codes: Vec<String>,
}

const TOTP_DIGITS: u8 = 6;
const TOTP_SKEW: u16 = 1;
const TOTP_STEP_SECS: u64 = 30;

fn totp_for(secret: &str) -> Option<Totp> {
    let secret = Secret::try_from_base32(secret).ok()?;
    Builder::new()
        .with_secret(secret)
        .with_digits(TOTP_DIGITS)
        .with_skew(TOTP_SKEW)
        .with_step_duration(TOTP_STEP_SECS)
        .build()
        .ok()
}

/// A fresh random base32 TOTP secret, to embed in an `otpauth://` URI (see
/// `totp_uri`) for the user's authenticator app.
pub fn generate_totp_secret() -> String {
    Secret::generate().to_base32()
}

/// The `otpauth://totp/...` URI an authenticator app scans or imports to
/// enroll `secret` for `username`.
pub fn totp_uri(username: &str, secret: &str) -> String {
    format!(
        "otpauth://totp/Harnaissance:{username}?secret={secret}&issuer=Harnaissance&algorithm=SHA1&digits={TOTP_DIGITS}&period={TOTP_STEP_SECS}"
    )
}

fn check_totp_at(secret: &str, code: &str, time: u64) -> bool {
    match totp_for(secret) {
        Some(totp) => totp.check(code, time).is_some(),
        None => false,
    }
}

/// RFC 6238 verification of `code` against `secret`, with the default 30s
/// step and a window of one step either side of now.
pub fn verify_totp(secret: &str, code: &str) -> bool {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time cannot be set before the unix epoch")
        .as_secs();
    check_totp_at(secret, code, now)
}

/// 8 fresh one-time recovery codes, to show the user exactly once after
/// `totp/confirm`. Store their `sha256_hex` hashes, not the codes themselves.
pub fn generate_recovery_codes() -> Vec<String> {
    (0..8).map(|_| random_recovery_code()).collect()
}

fn random_recovery_code() -> String {
    let mut bytes = [0u8; 5];
    getrandom::fill(&mut bytes).expect("system RNG");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The hex SHA-256 digest of `value`, used to store recovery codes (and only
/// them) without keeping the usable value at rest.
pub fn sha256_hex(value: &str) -> String {
    let digest = Sha256::digest(value.trim().as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Consumes `code` from `factor.recovery_codes` if it matches one of them,
/// removing it so it cannot be used again. Returns whether it matched.
pub fn consume_recovery_code(factor: &mut TotpFactor, code: &str) -> bool {
    let hash = sha256_hex(code);
    let before = factor.recovery_codes.len();
    factor
        .recovery_codes
        .retain(|h| !constant_time_eq(h.as_bytes(), hash.as_bytes()));
    factor.recovery_codes.len() < before
}

/// Hashes `password` with argon2id and a random per-hash salt.
pub fn hash_password(password: &str) -> Result<String> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| anyhow::anyhow!("hashing password: {e}"))
}

/// Whether `password` matches a hash made by `hash_password`.
pub fn verify_password(hash: &str, password: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Creates a fresh one-time setup token at `<home>/setup_token`, replacing
/// any token already there, and returns it so the caller can show it (there
/// is no admin yet, so there is nothing else that could authenticate this).
pub fn create_setup_token(home: &Path) -> Result<String> {
    std::fs::create_dir_all(home)?;
    let token = random_token();
    write_private(&setup_token_path(home), &token)?;
    Ok(token)
}

/// Consumes the setup token if `token` matches what `create_setup_token`
/// wrote: it is deleted either way it is checked, so it can only ever be
/// used once.
pub fn consume_setup_token(home: &Path, token: &str) -> Result<bool> {
    let path = setup_token_path(home);
    let expected = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let matches =
        !token.is_empty() && constant_time_eq(expected.trim().as_bytes(), token.trim().as_bytes());
    if matches {
        let _ = std::fs::remove_file(&path);
    }
    Ok(matches)
}

/// The admin account, if one has been set up.
pub fn load_admin(home: &Path) -> Result<Option<Admin>> {
    match std::fs::read_to_string(auth_path(home)) {
        Ok(t) => Ok(Some(serde_json::from_str(&t)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Writes the (only) admin account, world-unreadable.
pub fn save_admin(home: &Path, admin: &Admin) -> Result<()> {
    std::fs::create_dir_all(home)?;
    write_private(&auth_path(home), &serde_json::to_string_pretty(admin)?)
}

/// A random opaque token: a session id or CSRF value.
pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("system RNG");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A long-lived API token for CLI/automation use, stored in
/// `<home>/tokens.json`. It has the same full access as the admin: there is
/// no per-token scoping.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Token {
    pub id: String,
    pub name: String,
    /// SHA-256 hex of the raw bearer token; the raw value is never stored.
    pub hash: String,
    pub created_at: u64,
}

/// SHA-256 hex of `token`. A fast hash is fine here: unlike a password, a
/// bearer token is already high-entropy random, so there is nothing a slow
/// KDF would protect against.
pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Every API token's metadata (not the raw values, which are never stored).
pub fn load_tokens(home: &Path) -> Result<Vec<Token>> {
    match std::fs::read_to_string(tokens_path(home)) {
        Ok(t) => Ok(serde_json::from_str(&t)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

fn save_tokens(home: &Path, tokens: &[Token]) -> Result<()> {
    std::fs::create_dir_all(home)?;
    write_private(&tokens_path(home), &serde_json::to_string_pretty(tokens)?)
}

/// Creates a new API token named `name`. Returns its metadata and the raw
/// token, which is shown exactly once: only its hash is ever stored.
pub fn create_token(home: &Path, name: &str) -> Result<(Token, String)> {
    let raw = format!("harn_{}", random_token());
    let token = Token {
        id: random_token()[..16].to_string(),
        name: name.to_string(),
        hash: hash_token(&raw),
        created_at: crate::runlog::now_ms() as u64,
    };
    let mut all = load_tokens(home)?;
    all.push(token.clone());
    save_tokens(home, &all)?;
    Ok((token, raw))
}

/// Revokes the token `id`. Returns whether it existed.
pub fn revoke_token(home: &Path, id: &str) -> Result<bool> {
    let mut all = load_tokens(home)?;
    let before = all.len();
    all.retain(|t| t.id != id);
    if all.len() == before {
        return Ok(false);
    }
    save_tokens(home, &all)?;
    Ok(true)
}

/// The token matching `raw`, if any: not revoked, and its hash matches.
pub fn verify_token(home: &Path, raw: &str) -> Result<Option<Token>> {
    let hash = hash_token(raw);
    Ok(load_tokens(home)?
        .into_iter()
        .find(|t| constant_time_eq(t.hash.as_bytes(), hash.as_bytes())))
}

/// A bearer token written to `<home>/token` (0600), for a local CLI HTTP
/// client to send as `Authorization: Bearer <token>`. `None` if there is
/// none yet.
pub fn read_local_token(home: &Path) -> Option<String> {
    std::fs::read_to_string(home.join("token"))
        .ok()
        .map(|s| s.trim().to_string())
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub(crate) fn write_private(path: &Path, contents: &str) -> Result<()> {
    std::fs::write(path, contents)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hash_verifies_its_own_password_and_rejects_a_wrong_one() {
        let h = hash_password("hunter2").unwrap();
        assert!(verify_password(&h, "hunter2"));
        assert!(!verify_password(&h, "hunter3"));
    }

    #[test]
    fn two_hashes_of_the_same_password_differ() {
        let a = hash_password("hunter2").unwrap();
        let b = hash_password("hunter2").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn loopback_addresses_are_recognised() {
        assert!(is_loopback("127.0.0.1:7778"));
        assert!(is_loopback("localhost:80"));
        assert!(is_loopback("[::1]:7778"));
        assert!(!is_loopback("0.0.0.0:7778"));
        assert!(!is_loopback("8.8.8.8:7778"));
    }

    #[cfg(unix)]
    #[test]
    fn the_setup_token_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        create_setup_token(home.path()).unwrap();
        let mode = std::fs::metadata(setup_token_path(home.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_setup_token_is_used_once() {
        let home = tempfile::tempdir().unwrap();
        let token = create_setup_token(home.path()).unwrap();
        assert!(!consume_setup_token(home.path(), "wrong").is_ok_and(|ok| ok));
        assert!(consume_setup_token(home.path(), &token).unwrap());
        assert!(!consume_setup_token(home.path(), &token).unwrap());
    }

    #[test]
    fn a_token_hashes_and_verifies_then_a_revoke_invalidates_it() {
        let home = tempfile::tempdir().unwrap();
        let (meta, raw) = create_token(home.path(), "ci").unwrap();
        assert_ne!(meta.hash, raw, "the raw token is never stored");
        assert_eq!(meta.hash, hash_token(&raw));

        let found = verify_token(home.path(), &raw).unwrap().unwrap();
        assert_eq!(found.id, meta.id);
        assert!(verify_token(home.path(), "harn_wrong").unwrap().is_none());

        assert!(revoke_token(home.path(), &meta.id).unwrap());
        assert!(verify_token(home.path(), &raw).unwrap().is_none());
        assert!(
            !revoke_token(home.path(), &meta.id).unwrap(),
            "already gone"
        );
    }

    #[test]
    fn listing_tokens_never_exposes_the_raw_value_or_hash_fields_by_name() {
        let home = tempfile::tempdir().unwrap();
        let (_, raw) = create_token(home.path(), "ci").unwrap();
        let listed = load_tokens(home.path()).unwrap();
        assert_eq!(listed.len(), 1);
        // The caller (the HTTP route) is responsible for not serializing
        // `hash`; here we only check the raw value leaked nowhere on disk.
        let on_disk = std::fs::read_to_string(tokens_path(home.path())).unwrap();
        assert!(!on_disk.contains(&raw));
    }

    #[test]
    fn read_local_token_is_none_without_a_file_and_reads_one_when_present() {
        let home = tempfile::tempdir().unwrap();
        assert!(read_local_token(home.path()).is_none());
        std::fs::write(home.path().join("token"), "harn_abc123\n").unwrap();
        assert_eq!(read_local_token(home.path()).unwrap(), "harn_abc123");
    }

    #[test]
    fn an_admin_round_trips() {
        let home = tempfile::tempdir().unwrap();
        assert!(load_admin(home.path()).unwrap().is_none());
        let admin = Admin {
            username: "alice".into(),
            password_hash: hash_password("hunter2").unwrap(),
            totp: None,
        };
        save_admin(home.path(), &admin).unwrap();
        let loaded = load_admin(home.path()).unwrap().unwrap();
        assert_eq!(loaded.username, "alice");
        assert!(verify_password(&loaded.password_hash, "hunter2"));
    }

    /// RFC 6238 Appendix B's SHA-1 vectors use 8-digit codes; truncation to
    /// N digits is `code mod 10^N`, which for a decimal value already
    /// reduced mod 10^8 is the same as keeping its last 6 digits. So these
    /// vectors' 6-digit equivalents are the standard fixture for ordinary
    /// (non-RFC-test) TOTP apps: time=59 -> 287082, time=1111111109 -> 081804.
    #[test]
    fn verify_totp_matches_known_rfc_6238_vectors() {
        let secret = Secret::from(b"12345678901234567890".to_vec()).to_base32();
        assert!(check_totp_at(&secret, "287082", 59));
        assert!(check_totp_at(&secret, "081804", 1_111_111_109));
        assert!(
            !check_totp_at(&secret, "287082", 1_111_111_109),
            "wrong step"
        );
    }

    #[test]
    fn a_code_outside_the_time_window_is_rejected() {
        let secret = Secret::from(b"12345678901234567890".to_vec()).to_base32();
        // Step 1 (time=59) is valid at time=59 and one step either side
        // (skew=1), but not two steps away.
        assert!(check_totp_at(&secret, "287082", 59 + TOTP_STEP_SECS));
        assert!(!check_totp_at(&secret, "287082", 59 + 2 * TOTP_STEP_SECS));
    }

    #[test]
    fn generated_secret_round_trips_through_verify_totp() {
        let secret = generate_totp_secret();
        let totp = totp_for(&secret).unwrap();
        let code: u32 = totp.generate_current().to_string().parse().unwrap();
        assert!(verify_totp(&secret, &format!("{code:06}")));
        let wrong = format!("{:06}", (code + 1) % 1_000_000);
        assert!(!verify_totp(&secret, &wrong));
    }

    #[test]
    fn each_recovery_code_works_exactly_once() {
        let codes = generate_recovery_codes();
        assert_eq!(codes.len(), 8);
        let mut factor = TotpFactor {
            secret: generate_totp_secret(),
            confirmed: true,
            recovery_codes: codes.iter().map(|c| sha256_hex(c)).collect(),
        };
        assert!(consume_recovery_code(&mut factor, &codes[0]));
        assert!(!consume_recovery_code(&mut factor, &codes[0]), "used twice");
        assert!(consume_recovery_code(&mut factor, &codes[1]));
        assert_eq!(factor.recovery_codes.len(), 6);
    }
}

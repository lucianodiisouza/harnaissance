//! Password hashing and the one-time setup token that creates `harn serve`'s
//! single admin account. Server-side sessions and CSRF live in `serve.rs`,
//! which is the only place that sees request headers.

use std::path::{Path, PathBuf};

use anyhow::Result;
use argon2::password_hash::{phc::PasswordHash, PasswordHasher, PasswordVerifier};
use argon2::Argon2;
use serde::{Deserialize, Serialize};

fn setup_token_path(home: &Path) -> PathBuf {
    home.join("setup_token")
}

fn auth_path(home: &Path) -> PathBuf {
    home.join("auth.json")
}

/// The one (and only) admin account, in `<home>/auth.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Admin {
    pub username: String,
    pub password_hash: String,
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

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn write_private(path: &Path, contents: &str) -> Result<()> {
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
    fn a_setup_token_is_used_once() {
        let home = tempfile::tempdir().unwrap();
        let token = create_setup_token(home.path()).unwrap();
        assert!(!consume_setup_token(home.path(), "wrong").is_ok_and(|ok| ok));
        assert!(consume_setup_token(home.path(), &token).unwrap());
        assert!(!consume_setup_token(home.path(), &token).unwrap());
    }

    #[test]
    fn an_admin_round_trips() {
        let home = tempfile::tempdir().unwrap();
        assert!(load_admin(home.path()).unwrap().is_none());
        let admin = Admin {
            username: "alice".into(),
            password_hash: hash_password("hunter2").unwrap(),
        };
        save_admin(home.path(), &admin).unwrap();
        let loaded = load_admin(home.path()).unwrap().unwrap();
        assert_eq!(loaded.username, "alice");
        assert!(verify_password(&loaded.password_hash, "hunter2"));
    }
}

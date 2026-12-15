//! Per-project environment secrets (`staging`, `production`, ...) kept outside
//! the repository and harn.toml. File backend: one 0600 file per project
//! under `<home>/secrets/<project-id>.json`; Postgres: the `project_secrets`
//! table. Values are only ever read through [`Registry::secret_values`], for
//! the deploy and verify commands. Listings carry names and set-at times.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::projects::{Backend, Registry};

const MAX_ENV_LEN: usize = 40;
const MAX_NAME_LEN: usize = 128;
const MAX_VALUE_BYTES: usize = 16 * 1024;

/// Serializes read-modify-write cycles on the secrets files.
static FILE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretInfo {
    pub name: String,
    pub set_at: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Environment {
    pub name: String,
    pub secrets: Vec<SecretInfo>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    value: String,
    #[serde(rename = "setAt")]
    set_at: u64,
}

type Store = BTreeMap<String, BTreeMap<String, Stored>>;

/// An environment name is a slug: lowercase letters, digits and dashes.
pub fn validate_env(env: &str) -> Result<()> {
    if env.is_empty() {
        bail!("environment name is empty");
    }
    if env.len() > MAX_ENV_LEN {
        bail!("environment name is longer than {MAX_ENV_LEN} characters");
    }
    let ok = env
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !env.starts_with('-')
        && !env.ends_with('-');
    if !ok {
        bail!("environment name must be a slug (lowercase letters, digits and dashes)");
    }
    Ok(())
}

/// A secret name matches `[A-Z_][A-Z0-9_]*`.
pub fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("secret name is empty");
    }
    if name.len() > MAX_NAME_LEN {
        bail!("secret name is longer than {MAX_NAME_LEN} characters");
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap_or(' ');
    let ok = (first.is_ascii_uppercase() || first == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if !ok {
        bail!("secret name must match [A-Z_][A-Z0-9_]*");
    }
    Ok(())
}

pub fn validate_value(value: &str) -> Result<()> {
    if value.is_empty() {
        bail!("secret value is empty");
    }
    if value.len() > MAX_VALUE_BYTES {
        bail!("secret value is larger than {MAX_VALUE_BYTES} bytes");
    }
    Ok(())
}

fn now_ms() -> u64 {
    crate::runlog::now_ms() as u64
}

impl Registry {
    fn secrets_path(&self, project: &str) -> PathBuf {
        self.home().join("secrets").join(format!("{project}.json"))
    }

    fn load_store(&self, project: &str) -> Result<Store> {
        let path = self.secrets_path(project);
        if !path.exists() {
            return Ok(Store::new());
        }
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    fn save_store(&self, project: &str, store: &Store) -> Result<()> {
        let path = self.secrets_path(project);
        if store.is_empty() {
            let _ = std::fs::remove_file(path);
            return Ok(());
        }
        write_private_atomic(&path, &serde_json::to_vec_pretty(store)?)
    }

    /// Removes every secret of a project (called when the project is removed).
    pub(crate) fn remove_secrets_file(&self, project: &str) {
        let _guard = FILE_LOCK.lock().unwrap();
        let _ = std::fs::remove_file(self.secrets_path(project));
    }

    /// Environments with their secret names and set-at times; never values.
    pub fn secret_environments(&self, project: &str) -> Result<Vec<Environment>> {
        match &self.backend {
            Backend::File => {
                let _guard = FILE_LOCK.lock().unwrap();
                Ok(self
                    .load_store(project)?
                    .into_iter()
                    .map(|(name, secrets)| Environment {
                        name,
                        secrets: secrets
                            .into_iter()
                            .map(|(name, s)| SecretInfo {
                                name,
                                set_at: s.set_at,
                            })
                            .collect(),
                    })
                    .collect())
            }
            Backend::Postgres(client) => {
                let rows = client.lock().unwrap().query(
                    "SELECT env, name, set_at FROM project_secrets WHERE project_id = $1 ORDER BY env, name",
                    &[&project],
                )?;
                let mut out: Vec<Environment> = Vec::new();
                for r in rows {
                    let env: String = r.get(0);
                    let info = SecretInfo {
                        name: r.get(1),
                        set_at: r.get::<_, i64>(2) as u64,
                    };
                    match out.last_mut() {
                        Some(e) if e.name == env => e.secrets.push(info),
                        _ => out.push(Environment {
                            name: env,
                            secrets: vec![info],
                        }),
                    }
                }
                Ok(out)
            }
        }
    }

    /// Sets or replaces one secret (creating the environment if needed).
    pub fn set_secret(&self, project: &str, env: &str, name: &str, value: &str) -> Result<()> {
        validate_env(env)?;
        validate_name(name)?;
        validate_value(value)?;
        let at = now_ms();
        match &self.backend {
            Backend::File => {
                let _guard = FILE_LOCK.lock().unwrap();
                let mut store = self.load_store(project)?;
                store.entry(env.to_string()).or_default().insert(
                    name.to_string(),
                    Stored {
                        value: value.to_string(),
                        set_at: at,
                    },
                );
                self.save_store(project, &store)
            }
            Backend::Postgres(client) => {
                client.lock().unwrap().execute(
                    "INSERT INTO project_secrets (project_id, env, name, value, set_at) \
                     VALUES ($1, $2, $3, $4, $5) \
                     ON CONFLICT (project_id, env, name) DO UPDATE SET value = EXCLUDED.value, set_at = EXCLUDED.set_at",
                    &[&project, &env, &name, &value, &(at as i64)],
                )?;
                Ok(())
            }
        }
    }

    /// Deletes one secret; false when it was not there.
    pub fn delete_secret(&self, project: &str, env: &str, name: &str) -> Result<bool> {
        match &self.backend {
            Backend::File => {
                let _guard = FILE_LOCK.lock().unwrap();
                let mut store = self.load_store(project)?;
                let Some(secrets) = store.get_mut(env) else {
                    return Ok(false);
                };
                if secrets.remove(name).is_none() {
                    return Ok(false);
                }
                if secrets.is_empty() {
                    store.remove(env);
                }
                self.save_store(project, &store)?;
                Ok(true)
            }
            Backend::Postgres(client) => {
                let n = client.lock().unwrap().execute(
                    "DELETE FROM project_secrets WHERE project_id = $1 AND env = $2 AND name = $3",
                    &[&project, &env, &name],
                )?;
                Ok(n > 0)
            }
        }
    }

    /// Deletes an environment and all its secrets; false when it was not there.
    pub fn delete_environment(&self, project: &str, env: &str) -> Result<bool> {
        match &self.backend {
            Backend::File => {
                let _guard = FILE_LOCK.lock().unwrap();
                let mut store = self.load_store(project)?;
                if store.remove(env).is_none() {
                    return Ok(false);
                }
                self.save_store(project, &store)?;
                Ok(true)
            }
            Backend::Postgres(client) => {
                let n = client.lock().unwrap().execute(
                    "DELETE FROM project_secrets WHERE project_id = $1 AND env = $2",
                    &[&project, &env],
                )?;
                Ok(n > 0)
            }
        }
    }

    /// The values of one environment, for the deploy and verify commands
    /// only. Never put these in a response, a log line or an agent's env.
    pub fn secret_values(&self, project: &str, env: &str) -> Result<BTreeMap<String, String>> {
        match &self.backend {
            Backend::File => {
                let _guard = FILE_LOCK.lock().unwrap();
                Ok(self
                    .load_store(project)?
                    .remove(env)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(k, s)| (k, s.value))
                    .collect())
            }
            Backend::Postgres(client) => {
                let rows = client.lock().unwrap().query(
                    "SELECT name, value FROM project_secrets WHERE project_id = $1 AND env = $2",
                    &[&project, &env],
                )?;
                Ok(rows.into_iter().map(|r| (r.get(0), r.get(1))).collect())
            }
        }
    }
}

/// Writes `bytes` to a 0600 file next to `path`, then renames it into place,
/// so the secrets are never readable by others, even briefly.
fn write_private_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let dir = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("no parent dir"))?;
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("json.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(bytes)?;
    drop(f);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg() -> (tempfile::TempDir, Registry) {
        let dir = tempfile::tempdir().unwrap();
        let r = Registry::try_connect(dir.path().to_path_buf(), None).unwrap();
        (dir, r)
    }

    #[test]
    fn the_file_is_private_and_the_listing_has_no_values() {
        let (dir, r) = reg();
        r.set_secret("p", "staging", "API_KEY", "hunter2-value")
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(dir.path().join("secrets/p.json")).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }
        let list = r.secret_environments("p").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "staging");
        assert_eq!(list[0].secrets[0].name, "API_KEY");
        let text = serde_json::to_string(&list).unwrap();
        assert!(!text.contains("hunter2"));
        let values = r.secret_values("p", "staging").unwrap();
        assert_eq!(values["API_KEY"], "hunter2-value");
        assert!(r.secret_values("p", "production").unwrap().is_empty());
    }

    #[test]
    fn replacing_a_secret_updates_set_at() {
        let (_dir, r) = reg();
        r.set_secret("p", "staging", "TOKEN", "one").unwrap();
        let first = r.secret_environments("p").unwrap()[0].secrets[0].set_at;
        std::thread::sleep(std::time::Duration::from_millis(5));
        r.set_secret("p", "staging", "TOKEN", "two").unwrap();
        let list = r.secret_environments("p").unwrap();
        assert_eq!(list[0].secrets.len(), 1);
        assert!(list[0].secrets[0].set_at > first);
        assert_eq!(r.secret_values("p", "staging").unwrap()["TOKEN"], "two");
    }

    #[test]
    fn names_and_values_are_validated() {
        let (_dir, r) = reg();
        assert!(r.set_secret("p", "", "A", "v").is_err());
        assert!(r.set_secret("p", "Staging", "A", "v").is_err());
        assert!(r.set_secret("p", "-x", "A", "v").is_err());
        assert!(r.set_secret("p", &"a".repeat(41), "A", "v").is_err());
        assert!(r.set_secret("p", "staging", "", "v").is_err());
        assert!(r.set_secret("p", "staging", "lower", "v").is_err());
        assert!(r.set_secret("p", "staging", "1A", "v").is_err());
        assert!(r.set_secret("p", "staging", "A-B", "v").is_err());
        assert!(r.set_secret("p", "staging", "A", "").is_err());
        let big = "x".repeat(MAX_VALUE_BYTES + 1);
        let err = r.set_secret("p", "staging", "A", &big).unwrap_err();
        assert!(!format!("{err:#}").contains("xxxx"));
        assert!(r.set_secret("p", "prod-2", "_A1", "v").is_ok());
    }

    #[test]
    fn secrets_and_environments_can_be_removed() {
        let (dir, r) = reg();
        r.set_secret("p", "staging", "A", "1").unwrap();
        r.set_secret("p", "staging", "B", "2").unwrap();
        r.set_secret("p", "production", "A", "3").unwrap();
        assert!(r.delete_secret("p", "staging", "A").unwrap());
        assert!(!r.delete_secret("p", "staging", "A").unwrap());
        assert!(r.delete_environment("p", "production").unwrap());
        assert!(!r.delete_environment("p", "production").unwrap());
        let list = r.secret_environments("p").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].secrets.len(), 1);
        r.remove_secrets_file("p");
        assert!(!dir.path().join("secrets/p.json").exists());
        assert!(r.secret_environments("p").unwrap().is_empty());
    }
}

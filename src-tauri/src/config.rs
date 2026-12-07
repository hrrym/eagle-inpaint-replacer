use crate::error::{AppError, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub const EAGLE_URL: &str = "http://localhost:41595";
pub const MAX_REQUEST_ANLAS: u64 = 500;
pub const MAX_SESSION_ANLAS: u64 = 2_000;

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    pub eagle_url: String,
    pub backup_dir: Option<PathBuf>,
    pub request_anlas_cap: u64,
    pub session_anlas_cap: u64,
    pub cost_locked: bool,
    pub clear_pool_on_replace: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            eagle_url: EAGLE_URL.into(),
            backup_dir: None,
            request_anlas_cap: 100,
            session_anlas_cap: 500,
            cost_locked: false,
            clear_pool_on_replace: true,
        }
    }
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub struct ConfigStore {
    path: PathBuf,
    legacy_path: Option<PathBuf>,
    value: Mutex<Config>,
}

impl ConfigStore {
    pub fn open(path: PathBuf, legacy_path: Option<&Path>) -> Result<Self> {
        let mut migrated = false;
        let mut value: Config = match fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data)
                .map_err(|_| AppError::invalid("Invalid native configuration"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut value = Config::default();
                if let Some(old) = legacy_path.filter(|old| old.is_file()) {
                    let mut legacy: Config = serde_json::from_slice(&fs::read(old)?)
                        .map_err(|_| AppError::invalid("Invalid legacy configuration"))?;
                    if let Some(dir) = legacy.backup_dir.take() {
                        let dir = old.parent().unwrap_or(Path::new(".")).join(dir);
                        if dir.is_dir() {
                            value.backup_dir = Some(dunce::canonicalize(dir)?);
                            migrated = true;
                        }
                    }
                }
                value
            }
            Err(e) => return Err(e.into()),
        };
        value.request_anlas_cap = value.request_anlas_cap.min(MAX_REQUEST_ANLAS);
        value.session_anlas_cap = value.session_anlas_cap.min(MAX_SESSION_ANLAS);
        let store = Self {
            path,
            legacy_path: legacy_path.map(Path::to_owned),
            value: Mutex::new(value),
        };
        if migrated {
            store.update(|_| {})?;
        }
        Ok(store)
    }

    pub fn get(&self) -> Config {
        self.value.lock().clone()
    }

    pub fn legacy_plaintext_token_present(&self) -> bool {
        self.legacy_path
            .as_ref()
            .and_then(|path| fs::read(path).ok())
            .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok())
            .is_some_and(|value| {
                value["nai_api_token"]
                    .as_str()
                    .is_some_and(|token| !token.trim().is_empty())
            })
    }

    pub fn update(&self, change: impl FnOnce(&mut Config)) -> Result<()> {
        let mut current = self.value.lock();
        let mut next = current.clone();
        change(&mut next);
        let bytes = serde_json::to_vec_pretty(&next).map_err(|_| AppError::internal())?;
        atomic_write(&self.path, &bytes)?;
        *current = next;
        Ok(())
    }
}

pub trait TokenStore: Send + Sync {
    fn read(&self) -> Result<Option<String>>;
    fn save(&self, token: &str) -> Result<()>;
    fn clear(&self) -> Result<()>;
}

pub struct Credentials {
    env: Option<String>,
    store: Box<dyn TokenStore>,
    saved: Mutex<Option<Option<String>>>,
    change_lock: Mutex<()>,
}

impl Credentials {
    pub fn new(env: Option<String>, store: Box<dyn TokenStore>) -> Result<Self> {
        let env = env
            .filter(|token| !token.trim().is_empty())
            .map(|token| validate_token(&token).map(str::to_owned))
            .transpose()?;
        let saved = if env.is_some() {
            Some(None)
        } else {
            store.read().ok()
        };
        Ok(Self {
            env,
            store,
            saved: Mutex::new(saved),
            change_lock: Mutex::default(),
        })
    }

    pub fn cached_token(&self) -> Option<String> {
        if let Some(token) = &self.env {
            return Some(token.clone());
        }
        self.saved.lock().clone().flatten()
    }

    pub fn current(&self) -> Result<(Option<String>, &'static str)> {
        if let Some(token) = &self.env {
            return Ok((Some(token.clone()), "env"));
        }
        if let Some(token) = self.saved.lock().clone() {
            let source = if token.is_some() { "keyring" } else { "none" };
            return Ok((token, source));
        }
        let _change = self.change_lock.lock();
        if let Some(token) = self.saved.lock().clone() {
            let source = if token.is_some() { "keyring" } else { "none" };
            return Ok((token, source));
        }
        let token = self.store.read()?;
        *self.saved.lock() = Some(token.clone());
        let source = if token.is_some() { "keyring" } else { "none" };
        Ok((token, source))
    }

    pub fn change(&self, token: Option<&str>) -> Result<()> {
        if self.env.is_some() {
            return Err(AppError::new(
                409,
                "NAI_API_TOKEN is configured in the environment",
            ));
        }
        let _change = self.change_lock.lock();
        let saved = match token {
            Some(token) => {
                let token = validate_token(token)?;
                self.store.save(token)?;
                Some(token.to_owned())
            }
            None => {
                self.store.clear()?;
                None
            }
        };
        *self.saved.lock() = Some(saved);
        Ok(())
    }
}

fn validate_token(token: &str) -> Result<&str> {
    if token.trim().is_empty() || token.chars().any(char::is_control) {
        return Err(AppError::coded(
            400,
            "invalid_token",
            "Invalid NovelAI token",
        ));
    }
    Ok(token.trim())
}

pub struct WindowsTokenStore;

#[cfg(windows)]
fn entry() -> Result<keyring::Entry> {
    keyring::Entry::new("eagle-inpaint-replacer", "nai_api_token").map_err(|_| keyring_error())
}

fn keyring_error() -> AppError {
    AppError::coded(
        500,
        "token_store_error",
        "Windows Credential Manager is unavailable. Use NAI_API_TOKEN to configure access",
    )
}

impl TokenStore for WindowsTokenStore {
    fn read(&self) -> Result<Option<String>> {
        #[cfg(windows)]
        return match entry()?.get_password() {
            Ok(value) => validate_token(&value).map(|token| Some(token.to_owned())),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(keyring_error()),
        };
        #[cfg(not(windows))]
        Err(keyring_error())
    }

    fn save(&self, _token: &str) -> Result<()> {
        #[cfg(windows)]
        return entry()?.set_password(_token).map_err(|_| keyring_error());
        #[cfg(not(windows))]
        Err(keyring_error())
    }

    fn clear(&self) -> Result<()> {
        #[cfg(windows)]
        return match entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(keyring_error()),
        };
        #[cfg(not(windows))]
        Err(keyring_error())
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn config_clear_pool_defaults_on_and_respects_an_explicit_opt_out() {
        let legacy: super::Config = serde_json::from_str(r#"{"request_anlas_cap":20}"#).unwrap();
        assert!(legacy.clear_pool_on_replace);
        assert_eq!(legacy.request_anlas_cap, 20);
        let opted_out: super::Config =
            serde_json::from_str(r#"{"clear_pool_on_replace":false}"#).unwrap();
        assert!(!opted_out.clear_pool_on_replace);
    }

    #[test]
    fn production_entry_selects_windows_native_without_reading_or_writing_credentials() {
        let entry = super::entry().unwrap();
        assert!(
            entry
                .get_credential()
                .is::<keyring::windows::WinCredential>()
        );
    }
}

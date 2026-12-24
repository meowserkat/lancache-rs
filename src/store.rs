//! What the admin page keeps on disk: the admin password (hashed) and changed settings.
//!
//! On Linux the service can't write to `/etc`, and rewriting `lancache.toml` would lose its
//! comments. So settings changed on the admin page are kept in a small file of their own and
//! applied on top of `lancache.toml`.

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::config::Config;

pub const MIN_PASSWORD: usize = 8;
const MAX_PASSWORD: usize = 200;

/// The settings the admin page can change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Settings {
    pub cache_dir: PathBuf,
    pub upstream_dns: Vec<IpAddr>,
    pub cache_ip: Ipv4Addr,
    pub listen_ip: Option<IpAddr>,
}

impl Settings {
    pub fn of(cfg: &Config) -> Self {
        Self {
            cache_dir: cfg.cache_dir.clone(),
            upstream_dns: cfg.upstream_dns.clone(),
            cache_ip: cfg.cache_ip,
            listen_ip: cfg.listen_ip,
        }
    }

    /// `cfg` with these settings.
    pub fn on(&self, cfg: &Config) -> Config {
        let mut cfg = cfg.clone();
        cfg.cache_dir = self.cache_dir.clone();
        cfg.upstream_dns = self.upstream_dns.clone();
        cfg.cache_ip = self.cache_ip;
        cfg.listen_ip = self.listen_ip;
        cfg
    }
}

/// A setting changed on the admin page. It only counts while `lancache.toml` still holds the
/// value it replaced, so editing the file afterwards works as expected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Change<T> {
    from: T,
    to: T,
}

fn change<T: PartialEq + Clone>(from: &T, to: &T) -> Option<Change<T>> {
    (from != to).then(|| Change {
        from: from.clone(),
        to: to.clone(),
    })
}

fn apply<T: PartialEq + Clone>(change: &Option<Change<T>>, value: &mut T, name: &str) {
    if let Some(c) = change {
        if c.from == *value {
            *value = c.to.clone();
        } else {
            info!("{name} was edited in lancache.toml; ignoring the older admin page setting");
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Changes {
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_dir: Option<Change<PathBuf>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    upstream_dns: Option<Change<Vec<IpAddr>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_ip: Option<Change<Ipv4Addr>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    listen_ip: Option<Change<Option<IpAddr>>>,
}

impl Changes {
    fn between(file: &Settings, new: &Settings) -> Self {
        Self {
            cache_dir: change(&file.cache_dir, &new.cache_dir),
            upstream_dns: change(&file.upstream_dns, &new.upstream_dns),
            cache_ip: change(&file.cache_ip, &new.cache_ip),
            listen_ip: change(&file.listen_ip, &new.listen_ip),
        }
    }

    fn on(&self, cfg: &Config) -> Config {
        let mut cfg = cfg.clone();
        apply(&self.cache_dir, &mut cfg.cache_dir, "cache_dir");
        apply(&self.upstream_dns, &mut cfg.upstream_dns, "upstream_dns");
        apply(&self.cache_ip, &mut cfg.cache_ip, "cache_ip");
        apply(&self.listen_ip, &mut cfg.listen_ip, "listen_ip");
        cfg
    }
}

/// Salt and Argon2id hash, in hex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordHash {
    salt: String,
    hash: String,
}

fn argon2(password: &str, salt: &[u8]) -> Result<[u8; 32]> {
    let mut out = [0u8; 32];
    argon2::Argon2::default()
        .hash_password_into(password.as_bytes(), salt, &mut out)
        .map_err(|e| anyhow!("hashing the password: {e}"))?;
    Ok(out)
}

impl PasswordHash {
    /// Slow on purpose (tens of milliseconds); don't call it on an async thread.
    pub fn new(password: &str) -> Result<Self> {
        if password.chars().count() < MIN_PASSWORD {
            bail!("the password needs at least {MIN_PASSWORD} characters");
        }
        if password.len() > MAX_PASSWORD {
            bail!("the password is too long");
        }
        let mut salt = [0u8; 16];
        rand::fill(&mut salt);
        Ok(Self {
            salt: hex::encode(salt),
            hash: hex::encode(argon2(password, &salt)?),
        })
    }

    pub fn matches(&self, password: &str) -> bool {
        if password.len() > MAX_PASSWORD {
            return false;
        }
        let (Ok(salt), Ok(want)) = (hex::decode(&self.salt), hex::decode(&self.hash)) else {
            return false;
        };
        argon2(password, &salt).is_ok_and(|got| {
            got.len() == want.len() && got.iter().zip(&want).fold(0, |d, (a, b)| d | (a ^ b)) == 0
        })
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    password: Option<PasswordHash>,
    settings: Changes,
}

/// Where the admin page's file is for a config file.
fn saved_path(config: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        const NAME: &str = "admin.json";
        // Set by systemd for the service (StateDirectory= in the unit).
        if let Some(dirs) = std::env::var_os("STATE_DIRECTORY")
            && let Some(dir) = std::env::split_paths(&dirs).next()
        {
            return dir.join(NAME);
        }
        // Commands run by hand must use the same file as the service.
        if crate::service::installed_for(config) {
            return Path::new("/var/lib/lancache").join(NAME);
        }
    }
    config.with_extension("admin.json")
}

pub struct Store {
    /// `None` keeps everything in memory.
    path: Option<PathBuf>,
    memory: Mutex<Saved>,
    /// The settings in `lancache.toml`.
    file: Settings,
}

impl Store {
    /// Keeps the password and settings only while the program runs.
    pub fn in_memory(cfg: &Config) -> Self {
        Self {
            path: None,
            memory: Mutex::default(),
            file: Settings::of(cfg),
        }
    }

    /// Load `lancache.toml` and the settings changed on the admin page. Returns the store,
    /// the config as written in the file, and the config to use.
    pub fn open(config: &Path) -> Result<(Self, Config, Config)> {
        let file = Config::load(config)?;
        let store = Self {
            path: Some(saved_path(config)),
            memory: Mutex::default(),
            file: Settings::of(&file),
        };
        let used = match store.read() {
            Ok(saved) => saved.settings.on(&file),
            Err(e) => {
                warn!("ignoring settings changed on the admin page: {e:#}");
                file.clone()
            }
        };
        let used = match used.validate() {
            Ok(()) => used,
            Err(e) => {
                warn!("ignoring settings changed on the admin page: {e:#}");
                file.clone()
            }
        };
        Ok((store, file, used))
    }

    pub fn file_settings(&self) -> &Settings {
        &self.file
    }

    /// Only a missing file counts as "nothing saved": one that can't be read must not look
    /// like a cache without a password.
    fn read(&self) -> Result<Saved> {
        let Some(path) = &self.path else {
            return Ok(self.memory.lock().unwrap().clone());
        };
        match std::fs::read(path) {
            Ok(data) => {
                serde_json::from_slice(&data).with_context(|| format!("reading {}", path.display()))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Saved::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn write(&self, saved: &Saved) -> Result<()> {
        let Some(path) = &self.path else {
            *self.memory.lock().unwrap() = saved.clone();
            return Ok(());
        };
        write_private(path, &serde_json::to_vec_pretty(saved)?)
            .with_context(|| format!("writing {}", path.display()))
    }

    pub fn password(&self) -> Result<Option<PasswordHash>> {
        Ok(self.read()?.password)
    }

    pub fn set_password(&self, password: PasswordHash) -> Result<()> {
        let mut saved = self.read()?;
        saved.password = Some(password);
        self.write(&saved)
    }

    pub fn save_settings(&self, new: &Settings) -> Result<()> {
        let mut saved = self.read()?;
        saved.settings = Changes::between(&self.file, new);
        self.write(&saved)
    }
}

/// Write a file only its owner can read, replacing the old one in one step.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    // `sudo lancache set-password` writes for the service, which runs as another user.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (d, t) = (std::fs::metadata(dir)?, std::fs::metadata(&tmp)?);
        if t.uid() == 0 && d.uid() != 0 {
            std::os::unix::fs::chown(&tmp, Some(d.uid()), Some(d.gid()))?;
        }
    }
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_config(dir: &Path, dns: &str) -> PathBuf {
        let p = dir.join("lancache.toml");
        std::fs::write(
            &p,
            format!("# mine\ncache_ip = \"10.0.0.2\"\nupstream_dns = [\"{dns}\"]\n"),
        )
        .unwrap();
        p
    }

    #[test]
    fn settings_apply_until_the_file_is_edited() {
        let dir = tempfile::tempdir().unwrap();
        let p = write_config(dir.path(), "9.9.9.9");
        let (store, _, used) = Store::open(&p).unwrap();
        let mut s = Settings::of(&used);
        s.upstream_dns = vec!["1.1.1.1".parse().unwrap()];
        s.listen_ip = Some("0.0.0.0".parse().unwrap());
        store.save_settings(&s).unwrap();

        let (_, file, used) = Store::open(&p).unwrap();
        assert_eq!(Settings::of(&used), s);
        assert_eq!(file.upstream_dns[0].to_string(), "9.9.9.9");
        assert!(std::fs::read_to_string(&p).unwrap().contains("# mine"));

        write_config(dir.path(), "8.8.8.8");
        let (_, _, used) = Store::open(&p).unwrap();
        assert_eq!(used.upstream_dns[0].to_string(), "8.8.8.8");
        assert_eq!(used.listen_ip, s.listen_ip, "other changes still count");
    }

    #[test]
    fn passwords() {
        assert!(PasswordHash::new("short").is_err());
        let h = PasswordHash::new("correct horse").unwrap();
        assert!(h.matches("correct horse"));
        assert!(!h.matches("correct horsf"));

        let dir = tempfile::tempdir().unwrap();
        let p = write_config(dir.path(), "9.9.9.9");
        let (store, ..) = Store::open(&p).unwrap();
        assert!(store.password().unwrap().is_none());
        store.set_password(h.clone()).unwrap();
        assert_eq!(store.password().unwrap(), Some(h));
        let saved = store.path.clone().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&saved).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // A damaged file must not look like "no password yet".
        std::fs::write(&saved, "{").unwrap();
        assert!(store.password().is_err());
        assert!(Store::open(&p).is_ok(), "the cache still starts");
    }
}

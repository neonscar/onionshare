use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::client_auth::{ClientAuthKey, random_token, validate_authorized_client_line};
use crate::tor;

const KEYS_DIR: &str = ".keys";
const CLIENT_KEY_FILE: &str = "client.key";
const SERVICE_DIR: &str = "service";
const GUESTS_DIR: &str = "guests";
const KNOWN_SHARES_FILE: &str = "known_shares";
const AUTH_SUFFIX: &str = ".auth";
const MAX_GUEST_NAME_CHARS: usize = 32;
const GUEST_SUFFIX_CHARS: usize = 8;

/// The `.keys` folder beside the program.
///
/// - `client.key`: this program's own private key for shares of others
/// - `known_shares`: onion addresses that accepted that key
/// - `service/`: tor's key of our own share, so its address stays the same
/// - `guests/*.auth`: public keys of guests allowed in with `--client-auth`
#[derive(Clone)]
pub struct KeyStore {
    dir: PathBuf,
}

impl KeyStore {
    pub fn beside_program() -> Result<Self> {
        let program = env::current_exe()?.canonicalize()?;
        let folder = program.parent().context("The program has no folder")?;
        Ok(KeyStore::at(folder.join(KEYS_DIR)))
    }

    pub fn at(dir: PathBuf) -> Self {
        KeyStore { dir }
    }

    pub fn client_key(&self) -> Result<Option<ClientAuthKey>> {
        let path = self.dir.join(CLIENT_KEY_FILE);
        if !path.exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(&path)
            .with_context(|| format!("{} cannot be read", path.display()))?;
        Ok(Some(ClientAuthKey::from_base32(&text)?))
    }

    pub fn client_key_or_create(&self) -> Result<ClientAuthKey> {
        if let Some(key) = self.client_key()? {
            return Ok(key);
        }
        tor::make_private_dir(&self.dir)?;
        let key = ClientAuthKey::generate();
        write_private(&self.dir.join(CLIENT_KEY_FILE), &key.private_base32())?;
        Ok(key)
    }

    /// tor's `HiddenServiceDir` for our own share.
    pub fn service_dir(&self) -> Result<PathBuf> {
        // The parent too: tor checks it when the folder came from an older run
        tor::make_private_dir(&self.dir)?;
        let dir = self.dir.join(SERVICE_DIR);
        tor::make_private_dir(&dir)?;
        Ok(dir)
    }

    /// Stores a guest's public key; returns the file name used.
    pub fn add_guest(&self, nick: &str, public_line: &str) -> Result<String> {
        let line = validate_authorized_client_line(public_line)?;
        // The same guest sharing again must not pile up copies of its key
        if let Some((name, _)) = self.guests()?.into_iter().find(|(_, known)| *known == line) {
            return Ok(name);
        }
        let dir = self.dir.join(GUESTS_DIR);
        tor::make_private_dir(&dir)?;
        // Random, because nicks repeat and participant numbers restart with every share
        let suffix: String = random_token().chars().take(GUEST_SUFFIX_CHARS).collect();
        let name = format!("{}-{suffix}{AUTH_SUFFIX}", file_safe(nick));
        write_private(&dir.join(&name), &line)?;
        Ok(name)
    }

    /// All stored guest keys as (file name, line), for tor's `authorized_clients`.
    pub fn guests(&self) -> Result<Vec<(String, String)>> {
        let dir = self.dir.join(GUESTS_DIR);
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut guests = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(AUTH_SUFFIX) {
                continue;
            }
            let line = fs::read_to_string(entry.path())?;
            // A hand-edited broken file must not break tor's configuration
            match validate_authorized_client_line(&line) {
                Ok(line) => guests.push((name, line)),
                Err(error) => eprintln!("Skipping guest key {name}: {error}"),
            }
        }
        guests.sort();
        Ok(guests)
    }

    pub fn remember_share(&self, onion_host: &str) -> Result<()> {
        if self.knows_share(onion_host)? {
            return Ok(());
        }
        tor::make_private_dir(&self.dir)?;
        let path = self.dir.join(KNOWN_SHARES_FILE);
        let mut known = fs::read_to_string(&path).unwrap_or_default();
        known.push_str(onion_host.trim());
        known.push('\n');
        write_private(&path, &known)
    }

    pub fn knows_share(&self, onion_host: &str) -> Result<bool> {
        let path = self.dir.join(KNOWN_SHARES_FILE);
        if !path.exists() {
            return Ok(false);
        }
        let known = fs::read_to_string(&path)?;
        Ok(known.lines().any(|line| line.trim() == onion_host.trim()))
    }
}

fn file_safe(nick: &str) -> String {
    let safe: String = nick
        .chars()
        .filter(|character| {
            character.is_ascii_alphanumeric() || *character == '-' || *character == '_'
        })
        .take(MAX_GUEST_NAME_CHARS)
        .collect();
    if safe.is_empty() {
        "guest".to_owned()
    } else {
        safe
    }
}

fn write_private(path: &Path, content: &str) -> Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    // Windows has no file modes; the folder's place in the profile protects it there
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        const PRIVATE_FILE_MODE: u32 = 0o600;
        options.mode(PRIVATE_FILE_MODE);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("{} cannot be written", path.display()))?;
    file.write_all(content.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_the_client_key_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = KeyStore::at(dir.path().join(".keys"));
        assert!(store.client_key().unwrap().is_none());
        let first = store.client_key_or_create().unwrap();
        let second = store.client_key_or_create().unwrap();
        assert_eq!(first.private_base32(), second.private_base32());
    }

    #[test]
    fn stores_guests_with_safe_names_and_remembers_shares() {
        let dir = tempfile::tempdir().unwrap();
        let store = KeyStore::at(dir.path().join(".keys"));
        let line = ClientAuthKey::generate().authorized_client_line();
        let name = store.add_guest("../Bö b", &line).unwrap();
        assert!(name.starts_with("Bb-") && name.ends_with(".auth"), "{name}");
        assert_eq!(store.add_guest("again", &line).unwrap(), name);
        assert!(store.add_guest("x", "descriptor:x25519:BAD").is_err());
        assert_ne!(
            store
                .add_guest("Bb", &ClientAuthKey::generate().authorized_client_line())
                .unwrap(),
            name
        );
        assert_eq!(store.guests().unwrap().len(), 2);

        assert!(!store.knows_share("abc.onion").unwrap());
        store.remember_share("abc.onion").unwrap();
        store.remember_share("abc.onion").unwrap();
        assert!(store.knows_share("abc.onion").unwrap());
    }
}

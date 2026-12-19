use std::collections::VecDeque;
use std::env;
use std::fs;
#[cfg(unix)]
use std::fs::{DirBuilder, Permissions};
use std::io::{BufRead, BufReader};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tempfile::TempDir;

const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(300);
const BOOTSTRAP_DONE: &str = "Bootstrapped 100%";
const BOOTSTRAP_PROGRESS: &str = "Bootstrapped ";
const KEPT_LOG_LINES: usize = 20;
#[cfg(unix)]
const TOR_EXECUTABLE: &str = "tor";
#[cfg(windows)]
const TOR_EXECUTABLE: &str = "tor.exe";
// Debian and Ubuntu install tor to sbin, which is often missing from a user's PATH
#[cfg(unix)]
const EXTRA_TOR_DIRS: [&str; 2] = ["/usr/sbin", "/usr/local/sbin"];
#[cfg(unix)]
const TOR_MISSING: &str = "tor is not installed (sudo apt install tor)";
#[cfg(windows)]
const TOR_MISSING: &str = "tor.exe not found: put the Tor Expert Bundle's tor.exe next to \
                           onionshare.exe, add it to PATH or install Tor Browser";
#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;

/// A tor process owned by this program; it is killed when the value is dropped.
pub struct TorProcess {
    child: Child,
}

impl TorProcess {
    /// Starts tor with `torrc` and blocks until tor has connected to the network.
    /// `progress` receives tor's bootstrap messages such as "Bootstrapped 45% ...".
    pub fn start(torrc: &Path, progress: &mut dyn FnMut(&str)) -> Result<Self> {
        let mut child = Command::new(find_tor()?)
            .arg("--defaults-torrc")
            .arg("/dev/null")
            .arg("-f")
            .arg(torrc)
            // tor exits by itself if this program dies without cleaning up
            .arg("__OwningControllerProcess")
            .arg(std::process::id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("tor could not be started")?;
        let stdout = child.stdout.take().context("tor has no output")?;
        let process = TorProcess { child };

        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                // After bootstrap nobody receives anymore, but reading on keeps
                // tor from blocking on a full pipe, so a failed send is expected.
                if sender.send(line).is_err() {
                    continue;
                }
            }
        });

        let deadline = Instant::now() + BOOTSTRAP_TIMEOUT;
        let mut recent_lines = VecDeque::with_capacity(KEPT_LOG_LINES);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match receiver.recv_timeout(remaining) {
                Ok(line) => {
                    if line.contains(BOOTSTRAP_DONE) {
                        return Ok(process);
                    }
                    if let Some(index) = line.find(BOOTSTRAP_PROGRESS) {
                        progress(&line[index..]);
                    }
                    if recent_lines.len() == KEPT_LOG_LINES {
                        recent_lines.pop_front();
                    }
                    recent_lines.push_back(line);
                }
                Err(RecvTimeoutError::Timeout) => bail!(
                    "Tor is still not connected after {} s",
                    BOOTSTRAP_TIMEOUT.as_secs()
                ),
                Err(RecvTimeoutError::Disconnected) => {
                    let log: Vec<String> = recent_lines.into();
                    bail!("Tor exited:\n{}", log.join("\n"));
                }
            }
        }
    }
}

impl Drop for TorProcess {
    fn drop(&mut self) {
        if let Err(error) = self.child.kill() {
            eprintln!("Tor could not be stopped: {error}");
            return;
        }
        if let Err(error) = self.child.wait() {
            eprintln!("Could not wait for Tor to exit: {error}");
        }
    }
}

fn find_tor() -> Result<PathBuf> {
    // Next to the program first: that is where a Windows user puts tor.exe
    let beside_program = env::current_exe()
        .ok()
        .and_then(|program| program.parent().map(Path::to_path_buf));
    let path = env::var_os("PATH").unwrap_or_default();
    beside_program
        .into_iter()
        .chain(env::split_paths(&path))
        .chain(extra_tor_dirs())
        .map(|directory| directory.join(TOR_EXECUTABLE))
        .find(|candidate| candidate.is_file())
        .context(TOR_MISSING)
}

#[cfg(unix)]
fn extra_tor_dirs() -> Vec<PathBuf> {
    EXTRA_TOR_DIRS.iter().map(PathBuf::from).collect()
}

/// Tor Browser's default install places, whose tor.exe works on its own.
#[cfg(windows)]
fn extra_tor_dirs() -> Vec<PathBuf> {
    let tor_in_browser = |base: PathBuf| {
        base.join("Tor Browser")
            .join("Browser")
            .join("TorBrowser")
            .join("Tor")
    };
    let mut dirs = Vec::new();
    if let Some(profile) = env::var_os("USERPROFILE") {
        dirs.push(tor_in_browser(PathBuf::from(profile).join("Desktop")));
    }
    if let Some(programs) = env::var_os("ProgramFiles") {
        dirs.push(tor_in_browser(PathBuf::from(programs)));
    }
    dirs
}

/// The user's home folder (`HOME`, on Windows `USERPROFILE`).
pub fn home_dir() -> Option<PathBuf> {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env::var_os(variable)
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// Kept between runs so tor starts faster and keeps its entry guards.
#[cfg(unix)]
pub fn state_dir() -> Result<PathBuf> {
    let base = match env::var_os("XDG_STATE_HOME") {
        Some(directory) if !directory.is_empty() => PathBuf::from(directory),
        _ => home_dir()
            .context("HOME is not set")?
            .join(".local")
            .join("state"),
    };
    Ok(base.join("onionshare"))
}

/// Kept between runs so tor starts faster and keeps its entry guards.
#[cfg(windows)]
pub fn state_dir() -> Result<PathBuf> {
    let base = env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
    Ok(PathBuf::from(base).join("onionshare"))
}

/// Creates `path` and its parents; tor refuses data and key directories others can read.
#[cfg(unix)]
pub fn make_private_dir(path: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_DIR_MODE)
        .create(path)
        .with_context(|| format!("{} could not be created", path.display()))?;
    // An existing folder keeps its old mode, and tor refuses key folders others can read
    fs::set_permissions(path, Permissions::from_mode(PRIVATE_DIR_MODE))
        .with_context(|| format!("{} could not be made private", path.display()))
}

/// Creates `path` and its parents. Windows has no such modes: folders below the
/// user's profile and temp folder are already closed to other users, and tor does
/// not check them there.
#[cfg(windows)]
pub fn make_private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("{} could not be created", path.display()))
}

/// A directory for keys and torrc of one run, removed when dropped.
pub fn private_temp_dir() -> Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("onionshare-");
    #[cfg(unix)]
    builder.permissions(Permissions::from_mode(PRIVATE_DIR_MODE));
    Ok(builder.tempdir()?)
}

/// Quotes a path for a torrc line, so spaces in it are allowed.
pub fn torrc_path(path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .with_context(|| format!("Path is not UTF-8: {}", path.display()))?;
    Ok(format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn torrc_path_quotes_spaces_and_escapes() {
        let quoted = torrc_path(Path::new("/tmp/a b/\"c\"")).unwrap();
        assert_eq!(quoted, r#""/tmp/a b/\"c\"""#);
    }

    #[cfg(unix)]
    #[test]
    fn private_dirs_are_tightened_even_if_they_exist() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("service");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
        make_private_dir(&dir).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, PRIVATE_DIR_MODE);
    }
}

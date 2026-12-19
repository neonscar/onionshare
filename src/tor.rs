use std::collections::VecDeque;
use std::env;
use std::fs::{DirBuilder, Permissions};
use std::io::{BufRead, BufReader};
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
// Debian and Ubuntu install tor to sbin, which is often missing from a user's PATH
const EXTRA_TOR_DIRS: [&str; 2] = ["/usr/sbin", "/usr/local/sbin"];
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
    let path = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&path)
        .chain(EXTRA_TOR_DIRS.iter().map(PathBuf::from))
        .map(|directory| directory.join("tor"))
        .find(|candidate| candidate.is_file())
        .context("tor is not installed (sudo apt install tor)")
}

/// Kept between runs so tor starts faster and keeps its entry guards.
pub fn state_dir() -> Result<PathBuf> {
    let base = match env::var_os("XDG_STATE_HOME") {
        Some(directory) if !directory.is_empty() => PathBuf::from(directory),
        _ => {
            let home = env::var_os("HOME").context("HOME is not set")?;
            PathBuf::from(home).join(".local").join("state")
        }
    };
    Ok(base.join("onionshare"))
}

/// Creates `path` and its parents; tor refuses data and key directories others can read.
pub fn make_private_dir(path: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_DIR_MODE)
        .create(path)
        .with_context(|| format!("{} could not be created", path.display()))
}

/// A directory for keys and torrc of one run, removed when dropped.
pub fn private_temp_dir() -> Result<TempDir> {
    Ok(tempfile::Builder::new()
        .prefix("onionshare-")
        .permissions(Permissions::from_mode(PRIVATE_DIR_MODE))
        .tempdir()?)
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
}

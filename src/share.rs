use std::fs;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::Url;
use tempfile::TempDir;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::chat_room::{ChatObserver, ChatRoom};
use crate::client_auth::ClientAuthKey;
use crate::keyshare::KeyshareDesk;
use crate::keystore::KeyStore;
use crate::password_guard::PasswordGuard;
use crate::server::{self, ServerState};
use crate::tor::{self, TorProcess};
use crate::tor_control::{self, TorControl};

const ONION_PORT: u16 = 80;
const AUTHORIZED_CLIENT_FILE: &str = "client.auth";
const AUTHORIZED_CLIENTS_DIR: &str = "authorized_clients";
// Running downloads get this long to finish before they are cut off
const STOP_GRACE: Duration = Duration::from_secs(5);
#[cfg(unix)]
pub const PROGRAM: &str = "./onionshare";
#[cfg(windows)]
pub const PROGRAM: &str = r".\onionshare.exe";

/// What a share offers besides downloads.
pub struct ShareOptions {
    /// Tor client authorization: visitors also need a private key; off by default,
    /// because the address alone is hard enough to guess and a password comes first
    pub client_auth: bool,
    pub allow_upload: bool,
    pub chat: bool,
    /// HTTP basic auth on top of the onion address, as in onionserve
    pub password: Option<String>,
    /// Sees every chat message, for example to print it in the terminal
    pub chat_observer: Option<ChatObserver>,
    /// Holds the share's onion key and the guests' keys
    pub keys: KeyStore,
}

/// A directory shared as an onion service; dropping it ends the share.
pub struct Share {
    pub root: PathBuf,
    /// For example `http://….onion/`
    pub address: String,
    /// Base32 client-auth key, `None` without client auth
    pub private_key: Option<String>,
    /// The web server as seen from this computer, without Tor, e.g. for the host's own chat
    pub local_url: Url,
    pub allow_upload: bool,
    pub chat: bool,
    pub password_protected: bool,
    /// Guests whose keys are stored here get in with client auth
    pub guest_keys: usize,
    pub chat_room: Option<Arc<ChatRoom>>,
    pub keyshare: Option<Arc<KeyshareDesk>>,
    /// Shows the circuits of the share's tor process
    pub tor_control: TorControl,
    // Field order is drop order: server first, then tor, then its key directory
    shutdown: Option<oneshot::Sender<()>>,
    server: Option<JoinHandle<Result<()>>>,
    runtime: Runtime,
    _tor: TorProcess,
    _work_dir: TempDir,
}

impl Share {
    /// Starts tor and the web server; blocks until the address is published.
    pub fn start(
        directory: &Path,
        options: ShareOptions,
        progress: &mut dyn FnMut(&str),
    ) -> Result<Self> {
        // Checked before Tor starts, so a too short password fails fast
        let password = options
            .password
            .as_deref()
            .map(PasswordGuard::new)
            .transpose()?
            .map(Arc::new);
        let root = directory
            .canonicalize()
            .with_context(|| format!("{} not found", directory.display()))?;
        if !root.is_dir() {
            bail!("{} is not a directory", root.display());
        }

        // Only tor connects; the web server is never reachable from the network
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let local_port = listener.local_addr()?.port();

        // The address stays the same across starts, so keys shared with guests keep working
        let work_dir = tor::private_temp_dir()?;
        let service_dir = options.keys.service_dir()?;
        let key = options.client_auth.then(ClientAuthKey::generate);
        let guests = options.keys.guests()?;
        write_authorized_clients(&service_dir, key.as_ref(), &guests)?;
        let data_dir = tor::state_dir()?.join("tor-server");
        tor::make_private_dir(&data_dir)?;

        let torrc = work_dir.path().join("torrc");
        fs::write(
            &torrc,
            format!(
                "SocksPort 0\nDataDirectory {}\nHiddenServiceDir {}\n\
                 HiddenServicePort {ONION_PORT} 127.0.0.1:{local_port}\nLog notice stdout\n{}",
                tor::torrc_path(&data_dir)?,
                tor::torrc_path(&service_dir)?,
                tor_control::torrc_lines(work_dir.path())?,
            ),
        )?;

        progress("Starting Tor ...");
        let tor_process = TorProcess::start(&torrc, progress)?;
        let host = fs::read_to_string(service_dir.join("hostname"))
            .context("Tor did not create an onion address")?;

        let runtime = Runtime::new()?;
        let (shutdown, shutdown_signal) = oneshot::channel::<()>();
        let chat_room = options
            .chat
            .then(|| Arc::new(ChatRoom::new(options.chat_observer)));
        let keyshare = chat_room
            .as_ref()
            .map(|room| Arc::new(KeyshareDesk::new(options.keys.clone(), Arc::clone(room))));
        let state = ServerState {
            root: Arc::new(root.clone()),
            upload: options.allow_upload,
            chat: chat_room.clone(),
            password,
            keyshare: keyshare.clone(),
        };
        let server = runtime.spawn(server::serve(listener, state, async {
            // Both a stop request and a dropped sender end the share
            let _ = shutdown_signal.await;
        }));

        Ok(Share {
            root,
            address: format!("http://{}/", host.trim()),
            local_url: Url::parse(&format!("http://127.0.0.1:{local_port}/"))?,
            allow_upload: options.allow_upload,
            chat: options.chat,
            password_protected: options.password.is_some(),
            guest_keys: if options.client_auth { guests.len() } else { 0 },
            chat_room,
            keyshare,
            tor_control: TorControl::in_dir(work_dir.path()),
            private_key: key.map(|key| key.private_base32()),
            shutdown: Some(shutdown),
            server: Some(server),
            runtime,
            _tor: tor_process,
            _work_dir: work_dir,
        })
    }

    /// The command the other side runs to open this share.
    pub fn browse_command(&self) -> String {
        match &self.private_key {
            Some(key) => format!("{PROGRAM} browse {} --key {key}", self.address),
            None => format!("{PROGRAM} browse {}", self.address),
        }
    }

    /// Blocks until Ctrl+C, for the terminal mode.
    pub fn wait_for_interrupt(&self) -> Result<()> {
        self.runtime
            .block_on(tokio::signal::ctrl_c())
            .context("Ctrl+C cannot be caught")
    }

    /// Lets running requests finish for a moment, then stops the server and tor.
    pub fn stop(mut self) -> Result<()> {
        if let Some(shutdown) = self.shutdown.take() {
            // An error only means the server has already ended
            let _ = shutdown.send(());
        }
        let Some(server) = self.server.take() else {
            return Ok(());
        };
        // The timer must be created inside the runtime, hence the async block
        let waited = self
            .runtime
            .block_on(async { tokio::time::timeout(STOP_GRACE, server).await });
        match waited {
            Ok(joined) => joined?,
            // Dropping the runtime afterwards aborts the remaining downloads
            Err(_elapsed) => Ok(()),
        }
    }
}

/// Rewrites tor's `authorized_clients`: empty means no client auth at all.
fn write_authorized_clients(
    service_dir: &Path,
    share_key: Option<&ClientAuthKey>,
    guests: &[(String, String)],
) -> Result<()> {
    let clients_dir = service_dir.join(AUTHORIZED_CLIENTS_DIR);
    // Only files this program wrote live here; leftovers would keep client auth on
    if clients_dir.exists() {
        fs::remove_dir_all(&clients_dir)
            .with_context(|| format!("{} cannot be cleared", clients_dir.display()))?;
    }
    let Some(share_key) = share_key else {
        return Ok(());
    };
    tor::make_private_dir(&clients_dir)?;
    fs::write(
        clients_dir.join(AUTHORIZED_CLIENT_FILE),
        share_key.authorized_client_line(),
    )?;
    for (name, line) in guests {
        fs::write(clients_dir.join(name), line)?;
    }
    Ok(())
}

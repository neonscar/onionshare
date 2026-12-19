use std::fs;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};

use anyhow::{Context, Result, bail};
use reqwest::Url;
use tempfile::TempDir;

use crate::client_auth::ClientAuthKey;
use crate::keystore::KeyStore;
use crate::listing;
use crate::remote::RemoteClient;
use crate::tor::{self, TorProcess};
use crate::tor_control::{self, TorControl};

/// What is needed to reach a remote directory: the address and, for .onion, a way through Tor.
pub struct ConnectionRequest<'a> {
    pub address: &'a str,
    pub key: Option<&'a str>,
    pub socks: Option<SocketAddr>,
    pub force_tor: bool,
    /// Supplies our own key for shares we did a keyshare with
    pub keys: &'a KeyStore,
}

/// An HTTP client for one remote directory, with the tor process it may need.
pub struct Connection {
    pub client: RemoteClient,
    pub root: Url,
    /// Present when this connection runs its own tor
    pub tor_control: Option<TorControl>,
    _tor: Option<ClientTor>,
}

/// Keeps the client's tor running and its key directory alive.
struct ClientTor {
    // Dropped first, so tor stops before its directory disappears
    _process: TorProcess,
    _work_dir: TempDir,
}

impl Connection {
    /// Validates the request and starts tor if needed; blocks until tor is ready.
    pub fn open(request: &ConnectionRequest, progress: &mut dyn FnMut(&str)) -> Result<Self> {
        let root = parse_address(request.address)?;
        let host = root.host_str().context("Address without host")?.to_owned();
        let is_onion = host.ends_with(".onion");
        let key = request
            .key
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(ClientAuthKey::from_base32)
            .transpose()?;
        if key.is_some() && !is_onion {
            bail!("A key only applies to .onion addresses");
        }
        // Harmless if the share does not require it, so it is always offered;
        // an existing Tor (--socks) does not know the key, so it is left out there
        let key = match key {
            None if is_onion && request.socks.is_none() && request.keys.knows_share(&host)? => {
                progress("Using the key from an earlier keyshare");
                request.keys.client_key()?
            }
            key => key,
        };

        let mut client_tor = None;
        let mut tor_control = None;
        let proxy = match (is_onion || request.force_tor, request.socks) {
            (false, _) => None,
            (true, Some(_)) if key.is_some() => bail!(
                "A key needs the built-in Tor process: leave out --socks \
                 or add the key to the existing Tor"
            ),
            (true, Some(socks)) => Some(socks),
            (true, None) => {
                let (tor, socks) = start_client_tor(&host, key.as_ref(), progress)?;
                tor_control = Some(TorControl::in_dir(tor._work_dir.path()));
                client_tor = Some(tor);
                Some(socks)
            }
        };
        Ok(Connection {
            client: RemoteClient::new(proxy)?,
            root,
            tor_control,
            _tor: client_tor,
        })
    }
}

/// Accepts addresses without scheme, as they are often copied from OnionShare.
fn parse_address(address: &str) -> Result<Url> {
    let address = address.trim();
    if address.is_empty() {
        bail!("No address given");
    }
    let with_scheme = if address.contains("://") {
        address.to_owned()
    } else {
        format!("http://{address}")
    };
    let url = Url::parse(&with_scheme).with_context(|| format!("Invalid address: {address}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("Only http and https are supported");
    }
    if url.host_str().is_none() {
        bail!("Address without host: {address}");
    }
    Ok(listing::as_directory(&url))
}

fn start_client_tor(
    host: &str,
    key: Option<&ClientAuthKey>,
    progress: &mut dyn FnMut(&str),
) -> Result<(ClientTor, SocketAddr)> {
    let work_dir = tor::private_temp_dir()?;
    let data_dir = tor::state_dir()?.join("tor-client");
    tor::make_private_dir(&data_dir)?;
    // tor binds the port itself, so ask the system for a free one first
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port();
    let socks = SocketAddr::from((Ipv4Addr::LOCALHOST, port));

    let mut torrc = format!(
        "SocksPort {socks}\nDataDirectory {}\nLog notice stdout\n{}",
        tor::torrc_path(&data_dir)?,
        tor_control::torrc_lines(work_dir.path())?,
    );
    if let Some(key) = key {
        let auth_dir = work_dir.path().join("auth");
        tor::make_private_dir(&auth_dir)?;
        let line = key.private_auth_line(host);
        let address = line.split(':').next().unwrap_or_default();
        fs::write(auth_dir.join(format!("{address}.auth_private")), &line)?;
        torrc.push_str(&format!(
            "ClientOnionAuthDir {}\n",
            tor::torrc_path(&auth_dir)?
        ));
    }
    let torrc_file = work_dir.path().join("torrc");
    fs::write(&torrc_file, torrc)?;

    progress("Starting Tor ...");
    let process = TorProcess::start(&torrc_file, progress)?;
    let tor = ClientTor {
        _process: process,
        _work_dir: work_dir,
    };
    Ok((tor, socks))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_addresses_with_and_without_scheme() {
        let url = parse_address("abc.onion").unwrap();
        assert_eq!(url.as_str(), "http://abc.onion/");
        let url = parse_address("https://example.org/files").unwrap();
        assert_eq!(url.as_str(), "https://example.org/files/");
        assert!(parse_address("ftp://example.org/").is_err());
        assert!(parse_address("  ").is_err());
    }

    #[test]
    fn rejects_key_for_normal_domains() {
        let request = ConnectionRequest {
            address: "example.org",
            key: Some("ABC"),
            socks: None,
            force_tor: false,
            keys: &KeyStore::at(std::env::temp_dir().join("onionshare-test-unused")),
        };
        assert!(Connection::open(&request, &mut |_| {}).is_err());
    }
}

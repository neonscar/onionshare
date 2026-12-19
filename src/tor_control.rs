use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::tor;

const PORT_FILE: &str = "control.port";
const PORT_PREFIX: &str = "PORT=";
const COOKIE_FILE: &str = "control.cookie";
// Each answer is local and small; a hanging tor must not freeze the window
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const COUNTRY_UNKNOWN: &str = "??";
const GENERAL_PURPOSE: &str = "GENERAL";
const ONION_PURPOSES: [&str; 4] = [
    "HS_SERVICE_REND",
    "HS_CLIENT_REND",
    "HS_SERVICE_INTRO",
    "HS_CLIENT_INTRO",
];

/// One relay of a circuit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hop {
    pub nickname: String,
    pub fingerprint: String,
    pub address: Option<String>,
    /// Two-letter code from tor's GeoIP file, e.g. `DE`
    pub country: Option<String>,
}

/// A built circuit of our tor process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Circuit {
    pub id: String,
    /// tor's purpose, e.g. `HS_SERVICE_REND`
    pub purpose: String,
    pub hops: Vec<Hop>,
}

impl Circuit {
    /// What this circuit is for, in words.
    pub fn describe(&self) -> &'static str {
        match self.purpose.as_str() {
            "HS_SERVICE_REND" => "To a visitor (via rendezvous point)",
            "HS_CLIENT_REND" => "To the share (via rendezvous point)",
            "HS_SERVICE_INTRO" => "Introduction point of the share",
            "HS_CLIENT_INTRO" => "To an introduction point of the share",
            "GENERAL" => "General (exit to the internet)",
            _ => "Other",
        }
    }

    /// The role of hop `index`: the last one is where the circuit leaves our side.
    pub fn role(&self, index: usize) -> &'static str {
        let last = index + 1 == self.hops.len();
        match (index, last, self.purpose.as_str()) {
            (0, _, _) => "Entry",
            (_, true, "HS_SERVICE_REND" | "HS_CLIENT_REND") => "Rendezvous",
            (_, true, "HS_SERVICE_INTRO" | "HS_CLIENT_INTRO") => "Introduction",
            (_, true, "GENERAL") => "Exit",
            (_, true, _) => "End",
            _ => "Middle",
        }
    }
}

/// Lines for the torrc: a control port on 127.0.0.1 that only answers to the cookie in
/// `work_dir`, which only this user can read. A TCP port, because Windows has no
/// Unix sockets; tor picks a free port and writes it to a file.
pub fn torrc_lines(work_dir: &Path) -> Result<String> {
    Ok(format!(
        "ControlPort 127.0.0.1:auto\nControlPortWriteToFile {}\n\
         CookieAuthentication 1\nCookieAuthFile {}\n",
        tor::torrc_path(&work_dir.join(PORT_FILE))?,
        tor::torrc_path(&work_dir.join(COOKIE_FILE))?,
    ))
}

/// Reads circuits from the control socket of a tor process this program started.
#[derive(Clone)]
pub struct TorControl {
    port_file: PathBuf,
    cookie: PathBuf,
}

impl TorControl {
    pub fn in_dir(work_dir: &Path) -> Self {
        TorControl {
            port_file: work_dir.join(PORT_FILE),
            cookie: work_dir.join(COOKIE_FILE),
        }
    }

    /// The built circuits that carry share traffic, with countries of their relays.
    pub fn circuits(&self) -> Result<Vec<Circuit>> {
        let mut session = self.connect()?;
        let status = session.get_info("circuit-status")?;
        let built: Vec<Circuit> = status
            .iter()
            .filter_map(|line| parse_circuit(line))
            .collect();
        let onion: Vec<Circuit> = built
            .iter()
            .filter(|circuit| ONION_PURPOSES.contains(&circuit.purpose.as_str()))
            .cloned()
            .collect();
        // tor keeps general circuits ready all the time; they only matter for
        // regular addresses fetched over Tor, where no onion circuit exists
        let mut circuits = if onion.is_empty() {
            built
                .into_iter()
                .filter(|circuit| circuit.purpose == GENERAL_PURPOSE)
                .collect()
        } else {
            onion
        };
        for hop in circuits
            .iter_mut()
            .flat_map(|circuit| circuit.hops.iter_mut())
        {
            // A relay missing from the consensus is still shown, just without place
            hop.address = session
                .get_info(&format!("ns/id/{}", hop.fingerprint))
                .ok()
                .and_then(|lines| lines.iter().find_map(|line| address_from_router_line(line)));
            hop.country = match &hop.address {
                Some(address) => session
                    .get_info(&format!("ip-to-country/{address}"))
                    .ok()
                    .and_then(|lines| lines.first().cloned())
                    .filter(|code| code != COUNTRY_UNKNOWN)
                    .map(|code| code.to_uppercase()),
                None => None,
            };
        }
        Ok(circuits)
    }

    fn connect(&self) -> Result<ControlSession> {
        let cookie = fs::read(&self.cookie).context("Tor's control cookie cannot be read")?;
        let port_text =
            fs::read_to_string(&self.port_file).context("Tor's control port is not known")?;
        let address = control_address(&port_text).context("Tor wrote no control port")?;
        let stream = TcpStream::connect_timeout(&address, REPLY_TIMEOUT)
            .context("Tor's control port is not reachable")?;
        stream.set_read_timeout(Some(REPLY_TIMEOUT))?;
        let mut session = ControlSession {
            reader: BufReader::new(stream.try_clone()?),
            writer: stream,
        };
        let hex: String = cookie.iter().map(|byte| format!("{byte:02X}")).collect();
        session.command(&format!("AUTHENTICATE {hex}"))?;
        Ok(session)
    }
}

struct ControlSession {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl ControlSession {
    /// Sends one command and returns its data lines; fails on any non-250 reply.
    fn command(&mut self, command: &str) -> Result<Vec<String>> {
        self.writer.write_all(format!("{command}\r\n").as_bytes())?;
        let mut lines = Vec::new();
        let mut in_data_block = false;
        loop {
            let mut line = String::new();
            if self.reader.read_line(&mut line)? == 0 {
                bail!("Tor closed the control connection");
            }
            let line = line.trim_end_matches(['\r', '\n']).to_owned();
            if in_data_block {
                if line == "." {
                    in_data_block = false;
                } else {
                    lines.push(line);
                }
                continue;
            }
            if !line.starts_with("250") {
                bail!("Tor refused: {line}");
            }
            match line.as_bytes().get(3) {
                Some(b'+') => {
                    in_data_block = true;
                    // "250+key=" starts a block; text after '=' is its first line
                    if let Some((_, rest)) = line.split_once('=')
                        && !rest.is_empty()
                    {
                        lines.push(rest.to_owned());
                    }
                }
                Some(b'-') => lines.push(line[4..].to_owned()),
                _ => return Ok(lines),
            }
        }
    }

    /// `GETINFO key`: the value, one entry per line, without the `key=` prefix.
    fn get_info(&mut self, key: &str) -> Result<Vec<String>> {
        let prefix = format!("{key}=");
        let lines = self.command(&format!("GETINFO {key}"))?;
        Ok(lines
            .into_iter()
            .map(|line| {
                line.strip_prefix(&prefix)
                    .map(str::to_owned)
                    .unwrap_or(line)
            })
            .filter(|line| !line.is_empty())
            .collect())
    }
}

/// Reads `PORT=127.0.0.1:9151`; only a loopback address is accepted, so the cookie
/// never leaves this computer even if the file was tampered with.
fn control_address(port_file: &str) -> Option<SocketAddr> {
    let address: SocketAddr = port_file
        .lines()
        .find_map(|line| line.trim().strip_prefix(PORT_PREFIX))?
        .parse()
        .ok()?;
    address.ip().is_loopback().then_some(address)
}

/// `<id> BUILT $FP~name,$FP~name PURPOSE=… …`; other states are left out.
fn parse_circuit(line: &str) -> Option<Circuit> {
    let mut fields = line.split_whitespace();
    let id = fields.next()?.to_owned();
    if fields.next()? != "BUILT" {
        return None;
    }
    let path = fields.next()?;
    let purpose = fields
        .find_map(|field| field.strip_prefix("PURPOSE="))
        .unwrap_or(GENERAL_PURPOSE)
        .to_owned();
    let hops = path
        .split(',')
        .map(|relay| {
            let relay = relay.trim_start_matches('$');
            let (fingerprint, nickname) = relay.split_once(['~', '=']).unwrap_or((relay, relay));
            Hop {
                nickname: nickname.to_owned(),
                fingerprint: fingerprint.to_owned(),
                address: None,
                country: None,
            }
        })
        .collect();
    Some(Circuit { id, purpose, hops })
}

/// `r <nick> <identity> <digest?> <date> <time> <ip> <orport> <dirport>`
fn address_from_router_line(line: &str) -> Option<String> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.first() != Some(&"r") {
        return None;
    }
    // The microdescriptor consensus leaves out the digest, so count from the end
    let address = fields.get(fields.len().checked_sub(3)?)?;
    address.parse::<std::net::IpAddr>().ok()?;
    Some((*address).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_built_circuits_only() {
        let built = "12 BUILT $AAAA~guard,$BBBB~middle,$CCCC~rend \
                     BUILD_FLAGS=IS_INTERNAL PURPOSE=HS_CLIENT_REND HS_STATE=HSCR_JOINED";
        let circuit = parse_circuit(built).unwrap();
        assert_eq!(circuit.purpose, "HS_CLIENT_REND");
        let names: Vec<&str> = circuit
            .hops
            .iter()
            .map(|hop| hop.nickname.as_str())
            .collect();
        assert_eq!(names, ["guard", "middle", "rend"]);
        assert_eq!(circuit.hops[0].fingerprint, "AAAA");
        assert_eq!(
            (circuit.role(0), circuit.role(1), circuit.role(2)),
            ("Entry", "Middle", "Rendezvous")
        );
        assert!(parse_circuit("13 EXTENDED $AAAA~guard PURPOSE=GENERAL").is_none());
    }

    #[test]
    fn reads_only_local_control_ports() {
        assert_eq!(
            control_address("PORT=127.0.0.1:9151\n"),
            Some(SocketAddr::from(([127, 0, 0, 1], 9151)))
        );
        assert_eq!(control_address("PORT=203.0.113.5:9151\n"), None);
        assert_eq!(control_address("nothing"), None);
    }

    #[test]
    fn reads_addresses_from_both_consensus_flavors() {
        let full = "r relay AAAA BBBB 2026-12-19 12:00:00 192.0.2.7 9001 0";
        let micro = "r relay AAAA 2026-12-19 12:00:00 198.51.100.3 443 0";
        assert_eq!(address_from_router_line(full).as_deref(), Some("192.0.2.7"));
        assert_eq!(
            address_from_router_line(micro).as_deref(),
            Some("198.51.100.3")
        );
        assert_eq!(address_from_router_line("s Fast Guard"), None);
    }
}

use std::fmt;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, anyhow};
use reqwest::blocking::multipart::Form;
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::{Proxy, StatusCode, Url, header};

use crate::chat_protocol::{
    ChatMessage, HAS_KEY_PARAM, KEY_PARAM, KEYSHARE_OFFER_HEADER, LAST_ID_HEADER, NICK_PARAM,
    Presence, SESSION_PARAM,
};
use crate::files::{create_unique, safe_file_name};
use crate::listing::{self, Listing};

// Building an onion circuit can take a while; downloads themselves have no time limit
const CONNECT_TIMEOUT: Duration = Duration::from_secs(120);
const CHUNK_SIZE: usize = 64 * 1024;
// Password-protected shares such as onionserve ignore the user name
const BASIC_AUTH_USER: &str = "onionshare";
// Asks this program's server for plain answers instead of redirects to HTML pages
const PLAIN_ACCEPT: &str = "text/plain";

#[derive(Debug)]
pub enum FetchError {
    Unauthorized,
    Failed(anyhow::Error),
}

impl fmt::Display for FetchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FetchError::Unauthorized => write!(formatter, "Password required or wrong"),
            FetchError::Failed(error) => write!(formatter, "{error:#}"),
        }
    }
}

impl From<reqwest::Error> for FetchError {
    fn from(error: reqwest::Error) -> Self {
        FetchError::Failed(error.into())
    }
}

impl From<anyhow::Error> for FetchError {
    fn from(error: anyhow::Error) -> Self {
        FetchError::Failed(error)
    }
}

impl From<std::io::Error> for FetchError {
    fn from(error: std::io::Error) -> Self {
        FetchError::Failed(error.into())
    }
}

/// HTTP access to a remote directory, directly or through a Tor SOCKS port.
/// One answer of the chat's long poll.
pub struct ChatPoll {
    pub latest: u64,
    pub messages: Vec<ChatMessage>,
    pub keyshare_offered: bool,
}

#[derive(Clone)]
pub struct RemoteClient {
    http: Client,
    password: Option<String>,
}

impl RemoteClient {
    pub fn new(socks: Option<SocketAddr>) -> anyhow::Result<Self> {
        let mut builder = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(None);
        if let Some(socks) = socks {
            // socks5h lets tor resolve the name, which .onion requires
            builder = builder
                .no_proxy()
                .proxy(Proxy::all(format!("socks5h://{socks}"))?);
        }
        Ok(RemoteClient {
            http: builder.build()?,
            password: None,
        })
    }

    pub fn set_password(&mut self, password: String) {
        self.password = Some(password);
    }

    pub fn list(&self, url: &Url) -> Result<Listing, FetchError> {
        let response = self.get(url)?;
        let page_url = response.url().clone();
        let html = response.text()?;
        Ok(listing::parse(&page_url, &html))
    }

    /// Saves `url` in `directory` under `name`, never overwriting an existing file.
    pub fn download(
        &self,
        url: &Url,
        directory: &Path,
        name: &str,
        mut progress: impl FnMut(u64, Option<u64>),
    ) -> Result<PathBuf, FetchError> {
        let name = safe_file_name(name)?;
        let mut response = self.get(url)?;
        let total = response.content_length();
        let (path, mut file) = create_unique(directory, name)?;
        let copied = copy_with_progress(&mut response, &mut file, total, &mut progress);
        if let Err(error) = copied {
            // Printing would garble the terminal UI, so a cleanup failure joins the error
            if let Err(remove_error) = fs::remove_file(&path) {
                return Err(anyhow!(
                    "{error}; partial file {} could not be removed: {remove_error}",
                    path.display()
                )
                .into());
            }
            return Err(error);
        }
        Ok(path)
    }

    /// Uploads the file at `path` into the remote directory `directory_url`.
    pub fn upload(&self, directory_url: &Url, path: &Path) -> Result<String, FetchError> {
        let form = Form::new()
            .file("file", path)
            .with_context(|| format!("{} cannot be read", path.display()))?;
        let request = self
            .http
            .post(directory_url.clone())
            .header(header::ACCEPT, PLAIN_ACCEPT)
            .multipart(form);
        Ok(self.send(request)?.text()?)
    }

    /// Waits for chat messages newer than `after`; without `after` only the newest id comes back.
    pub fn chat_poll(
        &self,
        chat_url: &Url,
        after: Option<u64>,
        presence: Option<&Presence>,
    ) -> Result<ChatPoll, FetchError> {
        let mut url = chat_url.join("messages").context("Invalid chat address")?;
        if let Some(presence) = presence {
            let mut query = url.query_pairs_mut();
            query
                .append_pair(SESSION_PARAM, &presence.session)
                .append_pair(NICK_PARAM, &presence.nick);
            if presence.has_key {
                query.append_pair(HAS_KEY_PARAM, "1");
            }
        }
        if let Some(after) = after {
            url.query_pairs_mut()
                .append_pair("after", &after.to_string())
                .append_pair("wait", "1");
        }
        let response = self.get(&url)?;
        let latest = response
            .headers()
            .get(LAST_ID_HEADER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok())
            .context("The server has no chat")?;
        let keyshare_offered = response.headers().contains_key(KEYSHARE_OFFER_HEADER);
        let messages = response
            .text()?
            .lines()
            .filter_map(ChatMessage::from_line)
            .collect();
        Ok(ChatPoll {
            latest,
            messages,
            keyshare_offered,
        })
    }

    /// Answers a keyshare offer with our public key.
    pub fn chat_keyshare(
        &self,
        chat_url: &Url,
        session: &str,
        public_line: &str,
    ) -> Result<(), FetchError> {
        let url = chat_url.join("keyshare").context("Invalid chat address")?;
        let request = self
            .http
            .post(url)
            .form(&[(SESSION_PARAM, session), (KEY_PARAM, public_line)]);
        self.send(request)?;
        Ok(())
    }

    pub fn chat_send(&self, chat_url: &Url, nick: &str, text: &str) -> Result<(), FetchError> {
        let url = chat_url.join("send").context("Invalid chat address")?;
        let request = self
            .http
            .post(url)
            .header(header::ACCEPT, PLAIN_ACCEPT)
            .form(&[("nick", nick), ("text", text)]);
        self.send(request)?;
        Ok(())
    }

    fn get(&self, url: &Url) -> Result<Response, FetchError> {
        self.send(self.http.get(url.clone()))
    }

    fn send(&self, mut request: RequestBuilder) -> Result<Response, FetchError> {
        if let Some(password) = &self.password {
            request = request.basic_auth(BASIC_AUTH_USER, Some(password));
        }
        let response = request.send()?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(FetchError::Unauthorized);
        }
        Ok(response.error_for_status()?)
    }
}

fn copy_with_progress(
    response: &mut Response,
    file: &mut File,
    total: Option<u64>,
    progress: &mut impl FnMut(u64, Option<u64>),
) -> Result<(), FetchError> {
    let mut buffer = vec![0; CHUNK_SIZE];
    let mut done: u64 = 0;
    loop {
        let read = match response.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        file.write_all(&buffer[..read])?;
        done += read as u64;
        progress(done, total);
    }
    file.sync_all()?;
    if let Some(total) = total
        && done != total
    {
        return Err(anyhow!("Download incomplete: {done} of {total} bytes").into());
    }
    Ok(())
}

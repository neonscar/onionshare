use std::time::Duration;

use anyhow::{Result, bail};
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::server::ServerState;

pub const MIN_PASSWORD_CHARS: usize = 8;
// Every wrong guess costs this long, one guess at a time: all Tor visitors look alike,
// so guesses cannot be limited per visitor
const FAILURE_DELAY: Duration = Duration::from_secs(1);
const CHALLENGE: &str = "Basic realm=\"onionshare\", charset=\"UTF-8\"";
const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// The share's password (HTTP basic auth; the user name is ignored, as in onionserve).
pub struct PasswordGuard {
    password: String,
    guesses: tokio::sync::Mutex<()>,
}

impl PasswordGuard {
    pub fn new(password: &str) -> Result<Self> {
        if password.chars().count() < MIN_PASSWORD_CHARS {
            bail!("The password needs at least {MIN_PASSWORD_CHARS} characters");
        }
        Ok(PasswordGuard {
            password: password.to_owned(),
            guesses: tokio::sync::Mutex::new(()),
        })
    }

    pub async fn check(&self, authorization: Option<&str>) -> bool {
        let given = authorization.and_then(password_from_header);
        let matches = given
            .as_deref()
            .is_some_and(|given| constant_time_equal(given.as_bytes(), self.password.as_bytes()));
        if !matches && given.is_some() {
            let _turn = self.guesses.lock().await;
            tokio::time::sleep(FAILURE_DELAY).await;
        }
        matches
    }
}

/// Middleware that lets a request through only with the right password.
pub async fn require_password(
    State(state): State<ServerState>,
    request: Request,
    next: Next,
) -> Response {
    let Some(guard) = &state.password else {
        return next.run(request).await;
    };
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    if guard.check(authorization).await {
        return next.run(request).await;
    }
    let mut response = (StatusCode::UNAUTHORIZED, "Password required").into_response();
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static(CHALLENGE),
    );
    response
}

fn password_from_header(header: &str) -> Option<String> {
    let encoded = header.strip_prefix("Basic ")?.trim();
    let decoded = String::from_utf8(base64_decode(encoded)?).ok()?;
    let (_user, password) = decoded.split_once(':')?;
    Some(password.to_owned())
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut output = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for character in text.trim_end_matches('=').bytes() {
        let value = BASE64_ALPHABET
            .iter()
            .position(|&symbol| symbol == character)?;
        buffer = (buffer << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
        }
        buffer &= (1 << bits) - 1;
    }
    Some(output)
}

/// Takes as long for an almost right guess as for a wrong one.
fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    let length = left.len().max(right.len());
    let mut difference = left.len() ^ right.len();
    for index in 0..length {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        difference |= usize::from(a ^ b);
    }
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_basic_auth_headers() {
        // "user:geheim123" in base64
        assert_eq!(
            password_from_header("Basic dXNlcjpnZWhlaW0xMjM="),
            Some("geheim123".to_owned())
        );
        assert_eq!(password_from_header("Bearer x"), None);
        assert_eq!(password_from_header("Basic !!!"), None);
    }

    #[test]
    fn compares_whole_passwords() {
        assert!(constant_time_equal(b"geheim123", b"geheim123"));
        assert!(!constant_time_equal(b"geheim12", b"geheim123"));
        assert!(!constant_time_equal(b"geheim124", b"geheim123"));
    }

    #[test]
    fn rejects_short_passwords() {
        assert!(PasswordGuard::new("kurz").is_err());
        assert!(PasswordGuard::new("lang genug").is_ok());
    }

    #[tokio::test]
    async fn wrong_guesses_are_slowed_down() {
        let guard = PasswordGuard::new("geheim123").unwrap();
        assert!(guard.check(Some("Basic dXNlcjpnZWhlaW0xMjM=")).await);
        assert!(!guard.check(None).await);
        let started = std::time::Instant::now();
        // "user:falsch123"
        assert!(!guard.check(Some("Basic dXNlcjpmYWxzY2gxMjM=")).await);
        assert!(started.elapsed() >= FAILURE_DELAY);
    }
}

use std::collections::HashMap;
use std::time::Duration;

use axum::Form;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};

use crate::chat_protocol::{
    CHAT_PATH, DEFAULT_NICK, HAS_KEY_PARAM, KEY_PARAM, KEYSHARE_OFFER_HEADER, LAST_ID_HEADER,
    NICK_PARAM, SESSION_PARAM, is_valid_session,
};
use crate::page;
use crate::server::{ServerState, add_security_headers};

// Below Tor's and most proxies' idle timeouts, so a waiting poll is not cut off
const LONG_POLL: Duration = Duration::from_secs(25);
const SEND_BODY_LIMIT: usize = 16 * 1024;
const PAGE_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; script-src 'self'; \
                           connect-src 'self'; form-action 'self'; frame-ancestors 'none'";
const SCRIPT: &str = include_str!("chat.js");

pub fn routes() -> Router<ServerState> {
    Router::new()
        .route(CHAT_PATH, get(chat_page))
        .route(&format!("{CHAT_PATH}chat.js"), get(chat_script))
        .route(&format!("{CHAT_PATH}messages"), get(messages))
        .route(
            &format!("{CHAT_PATH}send"),
            post(send).layer(DefaultBodyLimit::max(SEND_BODY_LIMIT)),
        )
        .route(
            &format!("{CHAT_PATH}keyshare"),
            post(keyshare).layer(DefaultBodyLimit::max(SEND_BODY_LIMIT)),
        )
}

fn with_headers(mut response: Response) -> Response {
    add_security_headers(&mut response, PAGE_POLICY);
    response
}

async fn chat_page(
    State(state): State<ServerState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some(room) = state.chat else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let nick = query
        .get("nick")
        .map(String::as_str)
        .unwrap_or(DEFAULT_NICK);
    let html = page::render_chat(&room.recent(usize::MAX), room.latest_id(), nick);
    with_headers(Html(html).into_response())
}

async fn chat_script() -> Response {
    with_headers(
        (
            [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
            SCRIPT,
        )
            .into_response(),
    )
}

/// Without `after` only the newest id is returned, so a new client starts with an empty chat.
async fn messages(
    State(state): State<ServerState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some(room) = state.chat else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let participant = query
        .get(SESSION_PARAM)
        .filter(|session| is_valid_session(session))
        .map(|session| {
            let nick = query
                .get(NICK_PARAM)
                .map(String::as_str)
                .unwrap_or(DEFAULT_NICK);
            room.touch(session, nick, query.contains_key(HAS_KEY_PARAM))
        });
    let after: Option<u64> = query.get("after").and_then(|after| after.parse().ok());
    let body = match after {
        None => String::new(),
        Some(after) => {
            if query.contains_key("wait") {
                room.wait_for_newer(after, LONG_POLL).await;
            }
            room.since(after)
                .iter()
                .map(|message| message.to_line() + "\n")
                .collect()
        }
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    headers.insert(LAST_ID_HEADER, HeaderValue::from(room.latest_id()));
    let offered = participant
        .zip(state.keyshare.as_ref())
        .is_some_and(|(id, desk)| desk.is_offered(id));
    if offered {
        headers.insert(KEYSHARE_OFFER_HEADER, HeaderValue::from_static("1"));
    }
    with_headers((headers, body).into_response())
}

/// A guest answers the host's keyshare offer with its public key.
async fn keyshare(
    State(state): State<ServerState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(desk) = state.keyshare else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let session = form
        .get(SESSION_PARAM)
        .map(String::as_str)
        .unwrap_or_default();
    let key = form.get(KEY_PARAM).map(String::as_str).unwrap_or_default();
    match desk.accept(session, key) {
        Ok(()) => with_headers(StatusCode::NO_CONTENT.into_response()),
        Err(error) => {
            // The reason can contain local paths, so visitors only get a plain refusal
            eprintln!("Keyshare refused: {error:#}");
            with_headers((StatusCode::FORBIDDEN, "Keyshare refused").into_response())
        }
    }
}

async fn send(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Some(room) = state.chat else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let nick = form.get("nick").map(String::as_str).unwrap_or(DEFAULT_NICK);
    let text = form.get("text").map(String::as_str).unwrap_or_default();
    room.post(nick, text);
    let wants_plain = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| accept.contains("text/plain"));
    if wants_plain {
        return with_headers(StatusCode::NO_CONTENT.into_response());
    }
    let encoded = percent_encoding::utf8_percent_encode(nick, percent_encoding::NON_ALPHANUMERIC);
    let location = format!("{CHAT_PATH}?nick={encoded}");
    with_headers((StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response())
}

//! Wire format of the chat, shared by the server and the clients.
//!
//! `GET /.chat/messages?after=<id>&wait=1` answers with one message per line,
//! `<id>\t<nick>\t<text>`, and the newest id in the `x-chat-last-id` header.
//! `POST /.chat/send` takes the form fields `nick` and `text`.
//!
//! Native clients add `session=<random token>&nick=<nick>&has_key=1` to the poll,
//! so the host sees who is connected. When the host offers a keyshare, the poll of
//! that session answers with `x-keyshare-offer: 1`; the client then posts
//! `session` and its public client auth line as `key` to `/.chat/keyshare`.

pub const CHAT_PATH: &str = "/.chat/";
pub const LAST_ID_HEADER: &str = "x-chat-last-id";
pub const MAX_NICK_CHARS: usize = 32;
pub const MAX_TEXT_CHARS: usize = 1000;
pub const DEFAULT_NICK: &str = "guest";
pub const SESSION_PARAM: &str = "session";
pub const NICK_PARAM: &str = "nick";
pub const HAS_KEY_PARAM: &str = "has_key";
pub const KEY_PARAM: &str = "key";
pub const KEYSHARE_OFFER_HEADER: &str = "x-keyshare-offer";
const MAX_SESSION_CHARS: usize = 64;

/// Who is polling, sent by native clients.
#[derive(Debug, Clone)]
pub struct Presence {
    /// Random and secret; it proves later that a keyshare answer comes from this client
    pub session: String,
    pub nick: String,
    /// The client already holds a key this share accepted
    pub has_key: bool,
}

/// Session tokens come from strangers; only short alphanumeric ones are kept.
pub fn is_valid_session(session: &str) -> bool {
    !session.is_empty()
        && session.len() <= MAX_SESSION_CHARS
        && session
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub id: u64,
    pub nick: String,
    pub text: String,
}

impl ChatMessage {
    pub fn to_line(&self) -> String {
        format!("{}\t{}\t{}", self.id, self.nick, self.text)
    }

    pub fn from_line(line: &str) -> Option<Self> {
        let mut parts = line.splitn(3, '\t');
        let id = parts.next()?.parse().ok()?;
        let nick = parts.next()?.to_owned();
        let text = parts.next()?.to_owned();
        Some(ChatMessage { id, nick, text })
    }
}

/// Removes tabs, newlines and other control characters and cuts to `max_chars`.
///
/// Both come from strangers, and a line break would forge a second message.
pub fn clean(text: &str, max_chars: usize) -> String {
    let cleaned: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(max_chars)
        .collect();
    cleaned.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_round_trip_and_keep_tabs_out() {
        let message = ChatMessage {
            id: 7,
            nick: clean("a\tb", MAX_NICK_CHARS),
            text: clean("hi\nthere\t!", MAX_TEXT_CHARS),
        };
        assert_eq!(message.to_line(), "7\ta b\thi there !");
        assert_eq!(ChatMessage::from_line(&message.to_line()), Some(message));
        assert_eq!(ChatMessage::from_line("x\ty\tz"), None);
    }

    #[test]
    fn clean_cuts_long_input() {
        assert_eq!(clean(&"x".repeat(50), MAX_NICK_CHARS).len(), MAX_NICK_CHARS);
        assert_eq!(clean("  \n ", MAX_TEXT_CHARS), "");
    }
}

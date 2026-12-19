use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::chat_protocol::{ChatMessage, MAX_NICK_CHARS, MAX_TEXT_CHARS, clean};

/// Messages are kept only in memory and only this many, so late pollers can catch up.
const KEPT_MESSAGES: usize = 200;
/// Clients poll at least every 25 s, so a quiet minute means they left.
const PRESENCE_TIMEOUT: Duration = Duration::from_secs(60);

/// Someone currently following the chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Participant {
    /// Public number of the session; the session token itself stays secret
    pub id: u64,
    pub nick: String,
    pub has_key: bool,
}

struct Presence {
    participant: Participant,
    last_seen: Instant,
}

/// Sees every message, for example to print it in the terminal.
pub type ChatObserver = Box<dyn Fn(&ChatMessage) + Send + Sync>;

/// The share's chat: nothing is written to disk, everything is gone when the share stops.
pub struct ChatRoom {
    messages: Mutex<VecDeque<ChatMessage>>,
    presence: Mutex<HashMap<String, Presence>>,
    participant_ids: AtomicU64,
    nudges: watch::Sender<u64>,
    latest: watch::Sender<u64>,
    observer: Option<ChatObserver>,
}

impl ChatRoom {
    /// `observer` sees every message, for example to print it in the terminal.
    pub fn new(observer: Option<ChatObserver>) -> Self {
        ChatRoom {
            messages: Mutex::new(VecDeque::with_capacity(KEPT_MESSAGES)),
            presence: Mutex::new(HashMap::new()),
            participant_ids: AtomicU64::new(0),
            nudges: watch::Sender::new(0),
            latest: watch::Sender::new(0),
            observer,
        }
    }

    /// Adds a message; `None` if the text is empty after cleaning.
    pub fn post(&self, nick: &str, text: &str) -> Option<ChatMessage> {
        let text = clean(text, MAX_TEXT_CHARS);
        if text.is_empty() {
            return None;
        }
        let nick = match clean(nick, MAX_NICK_CHARS) {
            nick if nick.is_empty() => crate::chat_protocol::DEFAULT_NICK.to_owned(),
            nick => nick,
        };
        let message = {
            let mut messages = self.lock();
            let message = ChatMessage {
                id: self.latest_id() + 1,
                nick,
                text,
            };
            if messages.len() == KEPT_MESSAGES {
                messages.pop_front();
            }
            messages.push_back(message.clone());
            self.latest.send_replace(message.id);
            message
        };
        if let Some(observer) = &self.observer {
            observer(&message);
        }
        Some(message)
    }

    /// Records that `session` is following the chat as `nick`; returns its public id.
    pub fn touch(&self, session: &str, nick: &str, has_key: bool) -> u64 {
        let nick = match clean(nick, MAX_NICK_CHARS) {
            nick if nick.is_empty() => crate::chat_protocol::DEFAULT_NICK.to_owned(),
            nick => nick,
        };
        let mut presence = lock(&self.presence);
        let entry = presence
            .entry(session.to_owned())
            .or_insert_with(|| Presence {
                participant: Participant {
                    // Never reused, so a keyshare offer cannot pass to a later visitor
                    id: self.participant_ids.fetch_add(1, Ordering::Relaxed) + 1,
                    nick: nick.clone(),
                    has_key,
                },
                last_seen: Instant::now(),
            });
        entry.participant.nick = nick;
        entry.participant.has_key = has_key;
        entry.last_seen = Instant::now();
        entry.participant.id
    }

    pub fn session_id(&self, session: &str) -> Option<u64> {
        lock(&self.presence)
            .get(session)
            .map(|entry| entry.participant.id)
    }

    pub fn participant(&self, id: u64) -> Option<Participant> {
        self.participants()
            .into_iter()
            .find(|participant| participant.id == id)
    }

    /// Everyone seen within the last minute, in order of joining.
    pub fn participants(&self) -> Vec<Participant> {
        let mut presence = lock(&self.presence);
        presence.retain(|_, entry| entry.last_seen.elapsed() < PRESENCE_TIMEOUT);
        let mut participants: Vec<Participant> = presence
            .values()
            .map(|entry| entry.participant.clone())
            .collect();
        participants.sort_by_key(|participant| participant.id);
        participants
    }

    pub fn latest_id(&self) -> u64 {
        *self.latest.borrow()
    }

    pub fn since(&self, after: u64) -> Vec<ChatMessage> {
        self.lock()
            .iter()
            .filter(|message| message.id > after)
            .cloned()
            .collect()
    }

    pub fn recent(&self, count: usize) -> Vec<ChatMessage> {
        let messages = self.lock();
        let skip = messages.len().saturating_sub(count);
        messages.iter().skip(skip).cloned().collect()
    }

    /// Waits until a message newer than `after` exists, at most `timeout`.
    pub async fn wait_for_newer(&self, after: u64, timeout: Duration) {
        let mut receiver = self.latest.subscribe();
        let mut nudges = self.nudges.subscribe();
        let newer = async {
            tokio::select! {
                _ = receiver.wait_for(|latest| *latest > after) => {}
                _ = nudges.changed() => {}
            }
        };
        // Timing out is the normal end of a long poll, so the result does not matter
        let _ = tokio::time::timeout(timeout, newer).await;
    }

    /// Ends all waiting polls early, so clients learn about something else than messages.
    pub fn nudge(&self) {
        self.nudges.send_modify(|count| *count += 1);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<ChatMessage>> {
        lock(&self.messages)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // A panic while holding the lock cannot leave these collections half-changed
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn keeps_order_ids_and_only_recent_messages() {
        let room = ChatRoom::new(None);
        assert!(room.post("a", "   ").is_none());
        for number in 0..KEPT_MESSAGES + 5 {
            room.post("a", &format!("m{number}")).unwrap();
        }
        assert_eq!(room.latest_id(), (KEPT_MESSAGES + 5) as u64);
        assert_eq!(room.since(0).len(), KEPT_MESSAGES);
        let last = room.since(room.latest_id() - 1);
        assert_eq!(last.len(), 1);
        assert_eq!(last[0].text, format!("m{}", KEPT_MESSAGES + 4));
        assert_eq!(room.recent(2).len(), 2);
    }

    #[test]
    fn empty_nick_becomes_guest_and_observer_sees_messages() {
        let seen = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&seen);
        let room = ChatRoom::new(Some(Box::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        })));
        let message = room.post("\t", "hi").unwrap();
        assert_eq!(message.nick, "guest");
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn waiting_returns_on_new_message() {
        let room = Arc::new(ChatRoom::new(None));
        let poster = Arc::clone(&room);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            poster.post("a", "hello");
        });
        let started = std::time::Instant::now();
        room.wait_for_newer(0, Duration::from_secs(5)).await;
        assert!(started.elapsed() < Duration::from_secs(4));
        assert_eq!(room.since(0).len(), 1);
    }

    #[test]
    fn tracks_participants_by_session() {
        let room = ChatRoom::new(None);
        let alice = room.touch("secret-a", "alice", false);
        let bob = room.touch("secret-b", "bob", true);
        assert_eq!(room.touch("secret-a", "alice2", false), alice);
        assert_ne!(alice, bob);
        let names: Vec<String> = room.participants().into_iter().map(|p| p.nick).collect();
        assert_eq!(names, ["alice2", "bob"]);
        assert_eq!(room.session_id("secret-b"), Some(bob));
        assert_eq!(room.participant(bob).unwrap().nick, "bob");
    }
}

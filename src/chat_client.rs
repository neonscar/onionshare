use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use reqwest::Url;

use crate::chat_protocol::{ChatMessage, Presence};
use crate::client_auth::random_token;
use crate::keystore::KeyStore;
use crate::remote::RemoteClient;

const RETRY_DELAY: Duration = Duration::from_secs(5);

pub enum ChatEvent {
    Message(ChatMessage),
    Error(String),
    /// The host offers to exchange keys; answer with [`ChatClient::accept_keyshare`]
    KeyshareOffered,
    KeyshareDone(Result<(), String>),
}

type Report = Arc<dyn Fn(ChatEvent) + Send + Sync>;

/// Follows a share's chat in the background; stops when dropped.
pub struct ChatClient {
    client: RemoteClient,
    url: Url,
    keys: KeyStore,
    presence: Arc<Mutex<Presence>>,
    report: Report,
    stopped: Arc<AtomicBool>,
}

impl ChatClient {
    /// Starts listening at `url` (the share's `/.chat/`); `report` gets messages and errors.
    pub fn start(
        client: RemoteClient,
        url: Url,
        nick: &str,
        keys: KeyStore,
        report: impl Fn(ChatEvent) + Send + Sync + 'static,
    ) -> Self {
        let has_key = keys.knows_share(&share_host(&url)).unwrap_or_else(|error| {
            eprintln!("Cannot read the known shares: {error}");
            false
        });
        let chat = ChatClient {
            client,
            url,
            keys,
            presence: Arc::new(Mutex::new(Presence {
                session: random_token(),
                nick: nick.to_owned(),
                has_key,
            })),
            report: Arc::new(report),
            stopped: Arc::new(AtomicBool::new(false)),
        };
        let listener = chat.handle();
        thread::spawn(move || listener.listen());
        chat
    }

    /// The secret token this client polls with, so the host can tell itself apart.
    pub fn session(&self) -> String {
        self.presence().session
    }

    pub fn send(&self, nick: &str, text: &str) {
        lock(&self.presence).nick = nick.to_owned();
        let client = self.client.clone();
        let url = self.url.clone();
        let report = Arc::clone(&self.report);
        let (nick, text) = (nick.to_owned(), text.to_owned());
        thread::spawn(move || {
            if let Err(error) = client.chat_send(&url, &nick, &text) {
                report(ChatEvent::Error(format!("Message not sent: {error}")));
            }
        });
    }

    /// Creates our key pair if needed and hands the public key to the host.
    pub fn accept_keyshare(&self) {
        let chat = self.handle();
        thread::spawn(move || {
            let result = chat.exchange_keys().map_err(|error| error.to_string());
            if result.is_ok() {
                lock(&chat.presence).has_key = true;
            }
            (chat.report)(ChatEvent::KeyshareDone(result));
        });
    }

    fn exchange_keys(&self) -> anyhow::Result<()> {
        let key = self.keys.client_key_or_create()?;
        let session = self.presence().session;
        self.client
            .chat_keyshare(&self.url, &session, &key.authorized_client_line())
            .map_err(|error| anyhow::anyhow!("Keyshare failed: {error}"))?;
        self.keys.remember_share(&share_host(&self.url))
    }

    fn listen(self) {
        // Like IRC, a client sees only what is said after it joined
        let mut after = None;
        let mut offered = false;
        while !self.stopped.load(Ordering::Relaxed) {
            let presence = self.presence();
            match self.client.chat_poll(&self.url, after, Some(&presence)) {
                Ok(poll) => {
                    if self.stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    for message in poll.messages {
                        (self.report)(ChatEvent::Message(message));
                    }
                    // Reported once per offer, not on every poll while it stands
                    if poll.keyshare_offered && !offered {
                        (self.report)(ChatEvent::KeyshareOffered);
                    }
                    offered = poll.keyshare_offered;
                    after = Some(poll.latest);
                }
                Err(error) => {
                    (self.report)(ChatEvent::Error(format!("Chat: {error}")));
                    thread::sleep(RETRY_DELAY);
                }
            }
        }
    }

    fn presence(&self) -> Presence {
        lock(&self.presence).clone()
    }

    /// A second handle on the same chat, for background threads.
    fn handle(&self) -> ChatClient {
        ChatClient {
            client: self.client.clone(),
            url: self.url.clone(),
            keys: self.keys.clone(),
            presence: Arc::clone(&self.presence),
            report: Arc::clone(&self.report),
            stopped: Arc::clone(&self.stopped),
        }
    }
}

impl Drop for ChatClient {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

/// The share's host as stored in `known_shares`, e.g. `….onion`.
pub fn share_host(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_owned()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // Replacing a field cannot leave the presence half-changed after a panic
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::mpsc;

    use crate::chat_room::ChatRoom;
    use crate::keyshare::KeyshareDesk;
    use crate::server::{self, ServerState};

    const WAIT: Duration = Duration::from_secs(10);
    // Joining takes one request; a message sent earlier would count as history
    const JOIN_TIME: Duration = Duration::from_millis(500);

    struct TestShare {
        url: Url,
        room: Arc<ChatRoom>,
        desk: Arc<KeyshareDesk>,
        host_keys: KeyStore,
        _dirs: tempfile::TempDir,
        _runtime: tokio::runtime::Runtime,
    }

    fn start_share() -> TestShare {
        let dirs = tempfile::tempdir().unwrap();
        let shared = dirs.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let room = Arc::new(ChatRoom::new(None));
        let host_keys = KeyStore::at(dirs.path().join("host-keys"));
        let desk = Arc::new(KeyshareDesk::new(host_keys.clone(), Arc::clone(&room)));
        let state = ServerState {
            root: Arc::new(shared.canonicalize().unwrap()),
            upload: false,
            chat: Some(Arc::clone(&room)),
            password: None,
            keyshare: Some(Arc::clone(&desk)),
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.spawn(server::serve(listener, state, std::future::pending()));
        TestShare {
            url: Url::parse(&format!("http://{address}/.chat/")).unwrap(),
            room,
            desk,
            host_keys,
            _dirs: dirs,
            _runtime: runtime,
        }
    }

    fn guest_keys(share: &TestShare, name: &str) -> KeyStore {
        KeyStore::at(share._dirs.path().join(name))
    }

    #[test]
    fn clients_see_each_others_messages_after_joining() {
        let share = start_share();
        share.room.post("early", "before anyone joined");
        let (sender, events) = mpsc::channel();
        let alice = ChatClient::start(
            RemoteClient::new(None).unwrap(),
            share.url.clone(),
            "alice",
            guest_keys(&share, "alice"),
            move |event| {
                if let ChatEvent::Message(message) = event {
                    sender.send(message).unwrap();
                }
            },
        );
        let bob = ChatClient::start(
            RemoteClient::new(None).unwrap(),
            share.url.clone(),
            "bob",
            guest_keys(&share, "bob"),
            |_| {},
        );
        std::thread::sleep(JOIN_TIME);
        bob.send("bob", "hi alice");

        let message = events.recv_timeout(WAIT).unwrap();
        assert_eq!(
            (message.nick.as_str(), message.text.as_str()),
            ("bob", "hi alice")
        );
        // Both clients join at the same moment from their own threads, so which one the
        // server sees first is up to the scheduler; the order itself is tested in chat_room
        let mut names: Vec<String> = share
            .room
            .participants()
            .into_iter()
            .map(|p| p.nick)
            .collect();
        names.sort();
        assert_eq!(names, ["alice", "bob"]);
        drop(alice);
    }

    #[test]
    fn guests_exchange_keys_after_the_hosts_offer() {
        let share = start_share();
        let keys = guest_keys(&share, "guest");
        let (sender, events) = mpsc::channel();
        let guest = ChatClient::start(
            RemoteClient::new(None).unwrap(),
            share.url.clone(),
            "bob",
            keys.clone(),
            move |event| {
                // Messages and errors are not part of this test
                let _ = sender.send(event);
            },
        );
        std::thread::sleep(JOIN_TIME);
        let bob = share.room.session_id(&guest.session()).unwrap();
        assert!(!share.room.participant(bob).unwrap().has_key);
        share.desk.offer(bob);
        // The offer must end the waiting poll instead of waiting for the next message
        assert!(matches!(
            events.recv_timeout(WAIT).unwrap(),
            ChatEvent::KeyshareOffered
        ));

        guest.accept_keyshare();
        match events.recv_timeout(WAIT).unwrap() {
            ChatEvent::KeyshareDone(result) => result.unwrap(),
            _ => panic!("expected the keyshare result"),
        }
        let guest_key = keys.client_key().unwrap().unwrap();
        let stored = share.host_keys.guests().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].1, guest_key.authorized_client_line());
        assert!(keys.knows_share(&share_host(&share.url)).unwrap());
        assert!(share.desk.is_shared(bob));
    }
}

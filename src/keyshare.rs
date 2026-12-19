use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};

use crate::chat_room::ChatRoom;
use crate::keystore::KeyStore;

/// The host's side of keyshares: which guests were offered one and which took it.
///
/// A guest can only hand in a key after the host offered it, so strangers cannot
/// fill `.keys` with keys of their own.
pub struct KeyshareDesk {
    keys: KeyStore,
    room: Arc<ChatRoom>,
    offered: Mutex<HashSet<u64>>,
    shared: Mutex<HashSet<u64>>,
}

impl KeyshareDesk {
    pub fn new(keys: KeyStore, room: Arc<ChatRoom>) -> Self {
        KeyshareDesk {
            keys,
            room,
            offered: Mutex::new(HashSet::new()),
            shared: Mutex::new(HashSet::new()),
        }
    }

    pub fn offer(&self, participant_id: u64) {
        lock(&self.offered).insert(participant_id);
        // The guest's waiting poll returns at once and carries the offer
        self.room.nudge();
    }

    pub fn is_offered(&self, participant_id: u64) -> bool {
        lock(&self.offered).contains(&participant_id)
    }

    pub fn is_shared(&self, participant_id: u64) -> bool {
        lock(&self.shared).contains(&participant_id)
    }

    /// Stores the public key of the guest polling with `session`.
    pub fn accept(&self, session: &str, public_line: &str) -> Result<()> {
        let Some(participant) = self
            .room
            .session_id(session)
            .and_then(|id| self.room.participant(id))
        else {
            bail!("Unknown chat session");
        };
        if !lock(&self.offered).contains(&participant.id) {
            bail!("No keyshare was offered to you");
        }
        let file = self.keys.add_guest(&participant.nick, public_line)?;
        lock(&self.offered).remove(&participant.id);
        lock(&self.shared).insert(participant.id);
        eprintln!("Keyshare: stored the key of {} as {file}", participant.nick);
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // Inserting into a set cannot leave it half-changed after a panic
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_auth::ClientAuthKey;

    #[test]
    fn accepts_keys_only_after_an_offer_and_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let keys = KeyStore::at(dir.path().join(".keys"));
        let room = Arc::new(ChatRoom::new(None));
        let desk = KeyshareDesk::new(keys.clone(), Arc::clone(&room));
        let line = ClientAuthKey::generate().authorized_client_line();
        let bob = room.touch("bobsecret", "bob", false);
        room.touch("evesecret", "eve", false);

        assert!(desk.accept("bobsecret", &line).is_err());
        desk.offer(bob);
        assert!(desk.is_offered(bob));
        assert!(desk.accept("evesecret", &line).is_err());
        assert!(desk.accept("unknown", &line).is_err());
        desk.accept("bobsecret", &line).unwrap();
        assert!(desk.is_shared(bob) && !desk.is_offered(bob));
        assert!(desk.accept("bobsecret", &line).is_err());
        assert_eq!(keys.guests().unwrap().len(), 1);
    }
}

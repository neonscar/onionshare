use anyhow::{Result, bail};
use x25519_dalek::{PublicKey, StaticSecret};

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const BASE32_BITS: u32 = 5;
const BYTE_BITS: u32 = 8;
const KEY_LENGTH: usize = 32;
const KEY_BASE32_CHARS: usize = 52;
const AUTH_PREFIX: &str = "descriptor:x25519:";

/// An x25519 key pair for Tor v3 onion service client authorization.
pub struct ClientAuthKey {
    secret: StaticSecret,
}

impl ClientAuthKey {
    pub fn generate() -> Self {
        ClientAuthKey {
            secret: StaticSecret::random(),
        }
    }

    /// Reads a private key in the base32 form Tor Browser and OnionShare show.
    pub fn from_base32(text: &str) -> Result<Self> {
        let bytes = base32_decode(text.trim())?;
        let Ok(bytes) = <[u8; KEY_LENGTH]>::try_from(bytes) else {
            bail!("The key must be 52 base32 characters long");
        };
        Ok(ClientAuthKey {
            secret: StaticSecret::from(bytes),
        })
    }

    pub fn private_base32(&self) -> String {
        base32_encode(&self.secret.to_bytes())
    }

    /// Content of a file in the service's `authorized_clients` directory.
    pub fn authorized_client_line(&self) -> String {
        let public = PublicKey::from(&self.secret);
        format!("{AUTH_PREFIX}{}", base32_encode(public.as_bytes()))
    }

    /// Content of a `.auth_private` file in tor's `ClientOnionAuthDir`.
    pub fn private_auth_line(&self, onion_host: &str) -> String {
        // Subdomains like www.<address>.onion share the key of <address>
        let address = onion_host
            .trim_end_matches(".onion")
            .rsplit('.')
            .next()
            .unwrap_or_default();
        format!("{address}:descriptor:x25519:{}", self.private_base32())
    }
}

/// Checks a public key line received from a guest, so only valid keys reach tor.
pub fn validate_authorized_client_line(line: &str) -> Result<String> {
    let line = line.trim();
    let Some(encoded) = line.strip_prefix(AUTH_PREFIX) else {
        bail!("Not a client auth public key");
    };
    if base32_decode(encoded)?.len() != KEY_LENGTH || encoded.len() != KEY_BASE32_CHARS {
        bail!("The public key must be 52 base32 characters long");
    }
    Ok(line.to_owned())
}

/// A random token, for example to tell chat sessions apart.
pub fn random_token() -> String {
    base32_encode(&StaticSecret::random().to_bytes())
}

fn base32_encode(bytes: &[u8]) -> String {
    let mut output = String::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for &byte in bytes {
        buffer = (buffer << BYTE_BITS) | u32::from(byte);
        bits += BYTE_BITS;
        while bits >= BASE32_BITS {
            bits -= BASE32_BITS;
            output.push(BASE32_ALPHABET[((buffer >> bits) & 0x1f) as usize] as char);
        }
        buffer &= (1 << bits) - 1;
    }
    if bits > 0 {
        output.push(BASE32_ALPHABET[((buffer << (BASE32_BITS - bits)) & 0x1f) as usize] as char);
    }
    output
}

fn base32_decode(text: &str) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for character in text.trim_end_matches('=').bytes() {
        let upper = character.to_ascii_uppercase();
        let Some(value) = BASE32_ALPHABET.iter().position(|&symbol| symbol == upper) else {
            bail!("Invalid base32 character: {}", character as char);
        };
        buffer = (buffer << BASE32_BITS) | value as u32;
        bits += BASE32_BITS;
        if bits >= BYTE_BITS {
            bits -= BYTE_BITS;
            output.push((buffer >> bits) as u8);
        }
        buffer &= (1 << bits) - 1;
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base32_matches_rfc_4648_vectors() {
        assert_eq!(base32_encode(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32_decode("MZXW6YTBOI").unwrap(), b"foobar");
        assert_eq!(base32_decode("mzxw6ytboi======").unwrap(), b"foobar");
    }

    #[test]
    fn private_key_round_trips_with_52_characters() {
        let key = ClientAuthKey::generate();
        let text = key.private_base32();
        assert_eq!(text.len(), 52);
        let parsed = ClientAuthKey::from_base32(&text).unwrap();
        assert_eq!(
            parsed.authorized_client_line(),
            key.authorized_client_line()
        );
    }

    #[test]
    fn rejects_wrong_length_and_characters() {
        assert!(ClientAuthKey::from_base32("ABC").is_err());
        assert!(ClientAuthKey::from_base32(&"1".repeat(52)).is_err());
    }

    #[test]
    fn auth_lines_have_tor_format() {
        let key = ClientAuthKey::generate();
        assert!(
            key.authorized_client_line()
                .starts_with("descriptor:x25519:")
        );
        let line = key.private_auth_line("www.abc.onion");
        assert!(line.starts_with("abc:descriptor:x25519:"));
    }

    #[test]
    fn validates_received_public_keys() {
        let key = ClientAuthKey::generate();
        let line = key.authorized_client_line();
        assert_eq!(validate_authorized_client_line(&line).unwrap(), line);
        assert!(validate_authorized_client_line("descriptor:x25519:ABC").is_err());
        assert!(validate_authorized_client_line("evil\nHiddenServiceDir /").is_err());
        assert_ne!(random_token(), random_token());
    }
}

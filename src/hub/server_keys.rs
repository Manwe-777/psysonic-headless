use sha2::{Digest, Sha256};

/// The salt prefix and work factor the hub fixes for server keys (docs/PROTOCOL.md, "Server keys").
const SALT_PREFIX: &str = "psysonic-hub-server-key:";
const ITERATIONS: u32 = 100_000;
use url::Url;

/// The address as Psysonic normalises it before hashing: scheme, lower-case host (with a non-default
/// port), and the path without trailing slashes.
fn normalize_url(raw: &str) -> String {
    match Url::parse(raw.trim()) {
        Ok(u) => {
            let host = u.host_str().unwrap_or_default().to_lowercase();
            let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
            format!("{}://{host}{port}{}", u.scheme(), u.path().trim_end_matches('/'))
        }
        Err(_) => raw.trim().to_lowercase().trim_end_matches('/').to_string(),
    }
}

/// The opaque "music server + account" identifier Psysonic sends to the hub, so playback is only
/// handed between devices that would load the same queue. Only this key leaves the device.
/// PBKDF2-HMAC-SHA256 salted with the hub token, so two hubs never see the same key.
/// Subsonic servers match user names without regard to case, so "Name" and "name" are one account.
pub fn server_key(server_url: &str, user: &str, token: &str) -> String {
    let secret = format!("{}\n{}", normalize_url(server_url), user.trim().to_lowercase());
    let salt = format!("{SALT_PREFIX}{}", token.trim());
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(secret.as_bytes(), salt.as_bytes(), ITERATIONS, &mut out);
    out.iter().map(|b| format!("{b:02x}")).collect()
}

/// A hash of an address and a name, the name kept as typed. Used where only a stable identifier is
/// needed (the device id, the cache folder), so those stay the same as before the hub key ignored case.
pub fn address_hash(url: &str, name: &str) -> String {
    let digest = Sha256::digest(format!("{}\n{}", normalize_url(url), name.trim()));
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

    // The hub's documented test vector (docs/PROTOCOL.md, test/server-keys.test.ts).
    #[test]
    fn matches_the_hubs_test_vector_so_handoffs_with_the_apps_are_allowed() {
        assert_eq!(
            server_key("https://Music.Example.com:4533/navidrome/", " Alice ", TOKEN),
            "aeb898a40daab0329dcebcc2a3d0fbb27614e59b05750dc805232be20a5ae3d7"
        );
    }
    #[test]
    fn the_same_server_written_differently_gives_the_same_key() {
        assert_eq!(
            server_key("https://music.example.com:4533/navidrome", "alice", TOKEN),
            server_key("https://Music.Example.com:4533/navidrome/", "Alice", TOKEN)
        );
    }
    #[test]
    fn another_hub_gives_another_key() {
        assert_ne!(
            server_key("https://music.example.com", "me", TOKEN),
            server_key("https://music.example.com", "me", &format!("{TOKEN}x"))
        );
    }

    // The device id and the cache folder come from this hash, so it must not change for existing
    // players (a new device id makes the hub see a new device).
    #[test]
    fn the_address_hash_keeps_the_name_as_typed() {
        assert_eq!(
            address_hash("http://192.168.1.5:4533", " Alice "),
            "62a1d888a2d484aa9a4a4e31a0668b88e155c52172ad6dd551f7a5b4db0dd73c"
        );
    }
}

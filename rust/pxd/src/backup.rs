//! Configuration backup and restore.
//!
//! A backup is one JSON file. The settings (outlets, groups, sensors, MQTT, the controller), the network
//! settings and the SSH setting with its public keys are in it as they are, readable. The accounts (users
//! with their password hashes and sign-in methods, API tokens), the HTTPS certificate with its key and the
//! MQTT and email passwords go in only with a passphrase, sealed: Argon2id makes a key from the passphrase and a
//! random salt, and ChaCha20-Poly1305 encrypts them. History, energy totals and the outlets' states stay
//! out: they're measurements of this PDU, not its settings.
use crate::config::Config;
use crate::net::NetSettings;
use argon2::{Algorithm, Argon2, Params, Version};
use base64ct::{Base64, Encoding};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FORMAT: &str = "neopdu-backup";
pub const VERSION: u32 = 1;
pub const MIN_PASSPHRASE: usize = 8;
const MAX_PASSPHRASE: usize = 256;
/// Argon2id for the passphrase: 4 MiB, 3 passes (about 2.5 s on the PDU's 200 MHz CPU, once per backup
/// or restore).
const KDF_M_KIB: u32 = 4096;
const KDF_T: u32 = 3;
/// The most a file may ask for: it's opened on a PDU with 27 MB of memory.
const KDF_M_MAX: u32 = 16384;
const KDF_T_MAX: u32 = 10;
/// Bound to the sealed part, so it can't be passed off as something else.
const AAD: &[u8] = b"NeoPDU backup 1";
/// The largest backup taken (bytes).
pub const MAX_SIZE: usize = 512 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Backup {
    /// Always `neopdu-backup`.
    pub format: String,
    pub version: u32,
    /// When it was made (Unix seconds).
    pub created: u64,
    /// The PDU it came from.
    pub hostname: String,
    pub firmware: String,
    pub outlets: u8,
    pub settings: Config,
    pub network: NetSettings,
    pub ssh: SshPart,
    /// Accounts, certificate and MQTT password; absent in a backup made without a passphrase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets: Option<Sealed>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SshPart {
    /// The saved setting (on at every start, or off).
    pub enabled: bool,
    /// `authorized_keys` lines.
    pub keys: Vec<String>,
    /// The serial console's mode (off, password, open); its password is sealed (`Secret::console_password`).
    /// Absent in a backup from before 0.2.0: the console is left as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console: Option<String>,
}

/// The sealed part: how its key is made, and the ciphertext (base64).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sealed {
    pub kdf: String,
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
    pub salt: String,
    pub cipher: String,
    pub nonce: String,
    pub data: String,
}

/// What's sealed.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Secret {
    /// The user database as `auth.rs` stores it.
    pub accounts: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mqtt_password: Option<String>,
    /// The email server's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smtp_password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<Pem>,
    /// The serial console password's hash (Argon2id), if one is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console_password: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pem {
    /// The chain, leaf first.
    pub cert: String,
    pub key: String,
}

pub fn check_passphrase(p: &str) -> Result<(), String> {
    if p.chars().count() < MIN_PASSPHRASE || p.len() > MAX_PASSPHRASE {
        return Err(format!(
            "passphrases: {MIN_PASSPHRASE} to {MAX_PASSPHRASE} characters"
        ));
    }
    Ok(())
}

fn key(pass: &str, salt: &[u8], m_kib: u32, t: u32) -> Result<[u8; 32], String> {
    let params = Params::new(m_kib, t, 1, Some(32)).map_err(|e| e.to_string())?;
    let a = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut k = [0u8; 32];
    crate::auth::hashing(|| a.hash_password_into(pass.as_bytes(), salt, &mut k))
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    Ok(k)
}

pub fn seal(secret: &Secret, pass: &str) -> Result<Sealed, String> {
    check_passphrase(pass)?;
    let salt = crate::auth::random_bytes(16);
    let nonce = crate::auth::random_bytes(12);
    let k = key(pass, &salt, KDF_M_KIB, KDF_T)?;
    let plain = serde_json::to_vec(secret).map_err(|e| e.to_string())?;
    let data = ChaCha20Poly1305::new(Key::from_slice(&k))
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plain,
                aad: AAD,
            },
        )
        .map_err(|_| "encryption failed".to_string())?;
    Ok(Sealed {
        kdf: "argon2id".into(),
        m_kib: KDF_M_KIB,
        t: KDF_T,
        p: 1,
        salt: Base64::encode_string(&salt),
        cipher: "chacha20-poly1305".into(),
        nonce: Base64::encode_string(&nonce),
        data: Base64::encode_string(&data),
    })
}

pub fn unseal(s: &Sealed, pass: &str) -> Result<Secret, String> {
    if s.kdf != "argon2id" || s.cipher != "chacha20-poly1305" || s.p != 1 {
        return Err("its accounts are sealed in a way this NeoPDU doesn't know".into());
    }
    if !(8..=KDF_M_MAX).contains(&s.m_kib) || !(1..=KDF_T_MAX).contains(&s.t) {
        return Err("its sealed part asks for more work than this PDU allows".into());
    }
    let bad = |_| "its sealed part is damaged".to_string();
    let salt = Base64::decode_vec(&s.salt).map_err(bad)?;
    let nonce = Base64::decode_vec(&s.nonce).map_err(bad)?;
    let data = Base64::decode_vec(&s.data).map_err(bad)?;
    if !(8..=64).contains(&salt.len()) || nonce.len() != 12 {
        return Err("its sealed part is damaged".into());
    }
    let k = key(pass, &salt, s.m_kib, s.t)?;
    let plain = ChaCha20Poly1305::new(Key::from_slice(&k))
        .decrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &data,
                aad: AAD,
            },
        )
        .map_err(|_| "wrong passphrase (or the file was changed)".to_string())?;
    serde_json::from_slice(&plain).map_err(|e| format!("its sealed part: {e}"))
}

/// A backup from its JSON, with the format and version checked first (so a wrong file gets a
/// plain answer, not a list of missing fields).
pub fn from_value(v: Value) -> Result<Backup, String> {
    if v.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err("that isn't a NeoPDU backup".into());
    }
    match v.get("version").and_then(Value::as_u64) {
        Some(n) if n > u64::from(VERSION) => {
            return Err(format!(
                "it was made by a newer NeoPDU (backup format {n}): update this one first"
            ));
        }
        Some(_) => {}
        None => return Err("a damaged backup: no version".into()),
    }
    serde_json::from_value(v).map_err(|e| format!("a damaged backup: {e}"))
}

/// `YYYYMMDD-HHMM` (UTC) for a file name.
pub fn stamp(unix: u64) -> String {
    let (y, mo, d, h, mi, ..) = crate::civil(unix);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}")
}

/// What differs between two JSON values, as "where: old -> new" lines. Objects are compared key by
/// key; lists of objects with an `id` by id; the outlets by number; anything else as a whole.
pub fn diff(old: &Value, new: &Value) -> Vec<String> {
    let mut out = Vec::new();
    walk("", old, new, &mut out);
    out
}

fn join(path: &str, k: &str) -> String {
    if path.is_empty() {
        k.to_string()
    } else {
        format!("{path}.{k}")
    }
}

fn short(v: &Value) -> String {
    let s = match v {
        Value::Null => "none".to_string(),
        other => other.to_string(),
    };
    if s.chars().count() > 60 {
        format!("{}…", s.chars().take(59).collect::<String>())
    } else {
        s
    }
}

fn id_of(v: &Value) -> Option<&str> {
    v.get("id").and_then(Value::as_str)
}

fn walk(path: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let mut keys: Vec<&String> = x.keys().chain(y.keys()).collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                let (p, q) = (
                    x.get(k).unwrap_or(&Value::Null),
                    y.get(k).unwrap_or(&Value::Null),
                );
                walk(&join(path, k), p, q, out);
            }
        }
        (Value::Array(x), Value::Array(y)) if path == "outlets" && x.len() == y.len() => {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                walk(&format!("outlet {}", i + 1), p, q, out);
            }
        }
        (Value::Array(x), Value::Array(y))
            if !(x.is_empty() && y.is_empty()) && x.iter().chain(y).all(|v| id_of(v).is_some()) =>
        {
            for p in x {
                let id = id_of(p).unwrap_or_default();
                match y.iter().find(|q| id_of(q) == Some(id)) {
                    Some(q) => walk(&format!("{path} {id}"), p, q, out),
                    None => out.push(format!("{path} {id}: removed")),
                }
            }
            for q in y {
                let id = id_of(q).unwrap_or_default();
                if !x.iter().any(|p| id_of(p) == Some(id)) {
                    out.push(format!("{path} {id}: added"));
                }
            }
        }
        _ if a != b => out.push(format!("{path}: {} -> {}", short(a), short(b))),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sealed_part_opens_only_with_its_passphrase() {
        let s = Secret {
            accounts: json!({"users": [{"name": "a"}], "tokens": []}),
            mqtt_password: Some("pw".into()),
            smtp_password: None,
            certificate: None,
            console_password: Some("$argon2id$v=19$m=1536,t=2,p=1$c2FsdHNhbHQ$aGFzaA".into()),
        };
        assert!(seal(&s, "short").is_err());
        let sealed = seal(&s, "correct horse").unwrap();
        assert_ne!(sealed.data, "");
        let back = unseal(&sealed, "correct horse").unwrap();
        assert_eq!(back.accounts, s.accounts);
        assert_eq!(back.mqtt_password.as_deref(), Some("pw"));
        assert_eq!(back.console_password, s.console_password);
        assert!(
            unseal(&sealed, "wrong horse!")
                .unwrap_err()
                .contains("wrong passphrase")
        );
        // A changed byte is caught.
        let mut bad = sealed.clone();
        let mut d = Base64::decode_vec(&bad.data).unwrap();
        d[0] ^= 1;
        bad.data = Base64::encode_string(&d);
        assert!(unseal(&bad, "correct horse").is_err());
        // A file can't ask for a huge key computation.
        let mut big = sealed;
        big.m_kib = 1 << 20;
        assert!(
            unseal(&big, "correct horse")
                .unwrap_err()
                .contains("more work")
        );
    }

    #[test]
    fn file_name_stamps() {
        assert_eq!(stamp(0), "19700101-0000");
        assert_eq!(stamp(1_796_651_072), "20261207-1344");
        assert_eq!(stamp(951_782_400), "20000229-0000");
    }

    #[test]
    fn wrong_files_get_plain_answers() {
        assert!(
            from_value(json!({"a": 1}))
                .unwrap_err()
                .contains("isn't a NeoPDU backup")
        );
        assert!(
            from_value(json!({"format": FORMAT, "version": 99}))
                .unwrap_err()
                .contains("newer NeoPDU")
        );
        assert!(
            from_value(json!({"format": FORMAT, "version": 1}))
                .unwrap_err()
                .contains("damaged")
        );
    }

    #[test]
    fn differences_read_well() {
        let a = json!({
            "outlets": [{"name": "A"}, {"name": "B"}],
            "groups": [{"id": "desk", "name": "Desk"}, {"id": "old", "name": "Old"}],
            "mqtt": {"host": "x", "port": 1883},
            "sequence_order": [1, 2],
        });
        let b = json!({
            "outlets": [{"name": "A"}, {"name": "Monitors"}],
            "groups": [{"id": "desk", "name": "Desk 2"}, {"id": "new", "name": "New"}],
            "mqtt": {"host": "x", "port": 8883},
            "sequence_order": [2, 1],
        });
        assert_eq!(
            diff(&a, &b),
            [
                "groups desk.name: \"Desk\" -> \"Desk 2\"",
                "groups old: removed",
                "groups new: added",
                "mqtt.port: 1883 -> 8883",
                "outlet 2.name: \"B\" -> \"Monitors\"",
                "sequence_order: [1,2] -> [2,1]",
            ]
        );
        assert!(diff(&a, &a).is_empty());
    }
}

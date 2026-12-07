//! Two-step sign-in, the primitives: authenticator-app codes (TOTP, RFC 6238), one-time recovery
//! codes, and passkeys (WebAuthn: registration and assertion checks, with a small CBOR reader).
//! The sign-in flows that use them are in [`crate::auth`].
//!
//! Passkeys need the PDU opened by a DNS name (an IP address can't be a WebAuthn relying party) over
//! HTTPS with a certificate the browser trusts. Attestation isn't checked ("none"): any
//! authenticator the user chooses is accepted. Keys: ES256 (P-256), EdDSA (Ed25519), RS256.
use base64ct::{Base64UrlUnpadded, Encoding};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

pub fn b64url(b: &[u8]) -> String {
    Base64UrlUnpadded::encode_string(b)
}

pub fn b64url_decode(s: &str) -> Result<Vec<u8>, String> {
    Base64UrlUnpadded::decode_vec(s.trim_end_matches('=')).map_err(|_| "bad base64url".to_string())
}

// ---------------------------------------------------------------------------------------------
// Authenticator-app codes

pub const STEP: u64 = 30;
const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 base32 without padding, as authenticator apps take secrets.
pub fn base32(b: &[u8]) -> String {
    let (mut out, mut acc, mut bits) = (String::new(), 0u32, 0u32);
    for &x in b {
        acc = (acc << 8) | u32::from(x);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32[((acc >> bits) & 31) as usize] as char);
        }
        acc &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(B32[((acc << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// RFC 4226 HOTP, 6 digits.
pub fn hotp(key: &[u8], counter: u64) -> u32 {
    let mut m = Hmac::<sha1::Sha1>::new_from_slice(key).expect("HMAC takes any key length");
    m.update(&counter.to_be_bytes());
    let h = m.finalize().into_bytes();
    let o = (h[19] & 0x0f) as usize;
    u32::from_be_bytes([h[o] & 0x7f, h[o + 1], h[o + 2], h[o + 3]]) % 1_000_000
}

/// The time step `code` is right for, within one step either side of `now` (clock drift), if it's
/// later than `after` (each code works once).
pub fn totp_match(key: &[u8], code: &str, now: u64, after: u64) -> Option<u64> {
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let want: u32 = code.parse().ok()?;
    let t = now / STEP;
    let mut found = None;
    for s in [t.saturating_sub(1), t, t + 1] {
        if hotp(key, s) == want && s > after && found.is_none() {
            found = Some(s);
        }
    }
    found
}

fn uri_enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// The `otpauth://` URI apps scan from a QR code.
pub fn otpauth_uri(issuer: &str, account: &str, key: &[u8]) -> String {
    format!(
        "otpauth://totp/{}:{}?secret={}&issuer={}&algorithm=SHA1&digits=6&period=30",
        uri_enc(issuer),
        uri_enc(account),
        base32(key),
        uri_enc(issuer)
    )
}

// ---------------------------------------------------------------------------------------------
// Recovery codes: 10 of 50 random bits each, stored as SHA-256 (they're random, so no slow hash).

pub const RECOVERY_CODES: usize = 10;

fn recovery_norm(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn recovery_hash(code: &str) -> String {
    Sha256::digest(recovery_norm(code).as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// New codes (shown once, like `abcde-fghij`) and their hashes (kept).
pub fn new_recovery_codes() -> (Vec<String>, Vec<String>) {
    (0..RECOVERY_CODES)
        .map(|_| {
            let s = base32(&crate::auth::random_bytes(7))[..10].to_ascii_lowercase();
            let code = format!("{}-{}", &s[..5], &s[5..]);
            let h = recovery_hash(&code);
            (code, h)
        })
        .unzip()
}

// ---------------------------------------------------------------------------------------------
// CBOR (RFC 8949), the subset WebAuthn uses: definite lengths, no floats.

#[derive(Debug, Clone, PartialEq)]
pub enum Cbor {
    Int(i128),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Cbor>),
    Map(Vec<(Cbor, Cbor)>),
    Bool(bool),
    Null,
}

impl Cbor {
    pub fn get(&self, key: &Cbor) -> Option<&Cbor> {
        match self {
            Cbor::Map(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn int_key(&self, k: i128) -> Option<&Cbor> {
        self.get(&Cbor::Int(k))
    }
    pub fn text_key(&self, k: &str) -> Option<&Cbor> {
        self.get(&Cbor::Text(k.into()))
    }
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Cbor::Bytes(b) => Some(b),
            _ => None,
        }
    }
    pub fn int(&self) -> Option<i128> {
        match self {
            Cbor::Int(i) => Some(*i),
            _ => None,
        }
    }
}

/// One CBOR item from the start of `b`, and how many bytes it took.
pub fn cbor_decode(b: &[u8]) -> Result<(Cbor, usize), String> {
    cbor_at(b, 0, 0)
}

fn cbor_at(b: &[u8], at: usize, depth: u32) -> Result<(Cbor, usize), String> {
    const SHORT: &str = "cbor: truncated";
    if depth > 16 {
        return Err("cbor: nested too deep".into());
    }
    let ib = *b.get(at).ok_or(SHORT)?;
    let (major, info) = (ib >> 5, ib & 0x1f);
    let be = |n: usize| -> Result<u64, String> {
        let s = b.get(at + 1..at + 1 + n).ok_or(SHORT)?;
        Ok(s.iter().fold(0u64, |a, &x| (a << 8) | u64::from(x)))
    };
    let (arg, mut at) = match info {
        0..=23 => (u64::from(info), at + 1),
        24 => (be(1)?, at + 2),
        25 => (be(2)?, at + 3),
        26 => (be(4)?, at + 5),
        27 => (be(8)?, at + 9),
        _ => return Err("cbor: indefinite lengths aren't supported".into()),
    };
    let len = |a: u64, max: u64| -> Result<usize, String> {
        if a > max {
            return Err("cbor: too long".into());
        }
        Ok(a as usize)
    };
    let v = match major {
        0 => Cbor::Int(i128::from(arg)),
        1 => Cbor::Int(-1 - i128::from(arg)),
        2 | 3 => {
            let n = len(arg, 65536)?;
            let s = b.get(at..at + n).ok_or(SHORT)?;
            at += n;
            if major == 2 {
                Cbor::Bytes(s.to_vec())
            } else {
                Cbor::Text(String::from_utf8(s.to_vec()).map_err(|_| "cbor: bad utf-8")?)
            }
        }
        4 => {
            let n = len(arg, 256)?;
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                let (x, next) = cbor_at(b, at, depth + 1)?;
                v.push(x);
                at = next;
            }
            Cbor::Array(v)
        }
        5 => {
            let n = len(arg, 64)?;
            let mut m = Vec::with_capacity(n);
            for _ in 0..n {
                let (k, next) = cbor_at(b, at, depth + 1)?;
                let (v, next) = cbor_at(b, next, depth + 1)?;
                m.push((k, v));
                at = next;
            }
            Cbor::Map(m)
        }
        6 => return cbor_at(b, at, depth + 1), // a tag: the item it tags
        _ => match info {
            20 => Cbor::Bool(false),
            21 => Cbor::Bool(true),
            22 => Cbor::Null,
            _ => return Err("cbor: floats and other simple values aren't supported".into()),
        },
    };
    Ok((v, at))
}

// ---------------------------------------------------------------------------------------------
// WebAuthn

/// The COSE algorithms offered at registration: ES256, EdDSA, RS256.
pub const ALGS: [i64; 3] = [-7, -8, -257];
const UP: u8 = 0x01;
const UV: u8 = 0x04;
const AT: u8 = 0x40;

/// The relying party: the host name the PDU was opened by, and the page's origin.
#[derive(Debug, Clone)]
pub struct Rp {
    pub id: String,
    pub origin: String,
}

#[derive(serde::Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    typ: String,
    challenge: String,
    origin: String,
    #[serde(rename = "crossOrigin", default)]
    cross_origin: bool,
}

/// Check clientDataJSON's type and origin; its challenge, for the caller to check.
fn client_data(json: &[u8], typ: &str, rp: &Rp) -> Result<String, String> {
    let c: ClientData =
        serde_json::from_slice(json).map_err(|_| "clientDataJSON isn't valid".to_string())?;
    if c.typ != typ {
        return Err(format!("expected {typ}, got {}", c.typ));
    }
    if c.origin != rp.origin || c.cross_origin {
        return Err(format!("made for {}, not {}", c.origin, rp.origin));
    }
    Ok(c.challenge)
}

struct AuthData {
    rp_id_hash: [u8; 32],
    flags: u8,
    count: u32,
    /// Registration: the credential id and its COSE public key.
    cred: Option<(Vec<u8>, Vec<u8>)>,
}

fn auth_data(b: &[u8]) -> Result<AuthData, String> {
    const SHORT: &str = "authenticator data too short";
    if b.len() < 37 {
        return Err(SHORT.into());
    }
    let flags = b[32];
    let cred = if flags & AT != 0 {
        let rest = &b[37..];
        let n = usize::from(u16::from_be_bytes(
            rest.get(16..18).ok_or(SHORT)?.try_into().expect("2 bytes"),
        ));
        if n > 1023 {
            return Err("credential id too long".into());
        }
        let id = rest.get(18..18 + n).ok_or(SHORT)?.to_vec();
        let key_start = 18 + n;
        let (_, used) = cbor_decode(&rest[key_start..])?;
        Some((id, rest[key_start..key_start + used].to_vec()))
    } else {
        None
    };
    Ok(AuthData {
        rp_id_hash: b[..32].try_into().expect("32 bytes"),
        flags,
        count: u32::from_be_bytes(b[33..37].try_into().expect("4 bytes")),
        cred,
    })
}

enum PublicKey {
    P256(p256::ecdsa::VerifyingKey),
    Ed25519(ed25519_dalek::VerifyingKey),
    Rsa(rsa::RsaPublicKey),
}

fn cose_key(cose: &[u8]) -> Result<(i64, PublicKey), String> {
    let (k, _) = cbor_decode(cose)?;
    let int = |i| k.int_key(i).and_then(Cbor::int);
    let bytes = |i| k.int_key(i).and_then(Cbor::bytes);
    match (int(1), int(3)) {
        (Some(2), Some(-7)) if int(-1) == Some(1) => {
            let (x, y) = (bytes(-2).ok_or("no x")?, bytes(-3).ok_or("no y")?);
            if x.len() != 32 || y.len() != 32 {
                return Err("bad P-256 key".into());
            }
            let pt = [&[4u8][..], x, y].concat();
            let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(&pt)
                .map_err(|_| "bad P-256 key".to_string())?;
            Ok((-7, PublicKey::P256(vk)))
        }
        (Some(1), Some(-8)) if int(-1) == Some(6) => {
            let x: [u8; 32] = bytes(-2)
                .and_then(|x| x.try_into().ok())
                .ok_or("bad Ed25519 key")?;
            let vk = ed25519_dalek::VerifyingKey::from_bytes(&x)
                .map_err(|_| "bad Ed25519 key".to_string())?;
            Ok((-8, PublicKey::Ed25519(vk)))
        }
        (Some(3), Some(-257)) => {
            let (n, e) = (bytes(-1).ok_or("no n")?, bytes(-2).ok_or("no e")?);
            let pk = rsa::RsaPublicKey::new(
                rsa::BigUint::from_bytes_be(n),
                rsa::BigUint::from_bytes_be(e),
            )
            .map_err(|e| format!("bad RSA key: {e}"))?;
            use rsa::traits::PublicKeyParts;
            if pk.n().bits() < 2048 {
                return Err("RSA keys under 2048 bits aren't accepted".into());
            }
            Ok((-257, PublicKey::Rsa(pk)))
        }
        _ => Err("this passkey's key type isn't supported (ES256, EdDSA or RS256)".into()),
    }
}

fn verify(cose: &[u8], msg: &[u8], sig: &[u8]) -> Result<(), String> {
    use p256::ecdsa::signature::Verifier;
    let bad = |_| "the signature doesn't verify".to_string();
    match cose_key(cose)?.1 {
        PublicKey::P256(k) => {
            let s = p256::ecdsa::Signature::from_der(sig).map_err(bad)?;
            k.verify(msg, &s).map_err(bad)
        }
        PublicKey::Ed25519(k) => {
            let s = ed25519_dalek::Signature::from_slice(sig).map_err(bad)?;
            k.verify_strict(msg, &s).map_err(bad)
        }
        PublicKey::Rsa(k) => {
            let v = rsa::pkcs1v15::VerifyingKey::<Sha256>::new(k);
            let s = rsa::pkcs1v15::Signature::try_from(sig).map_err(bad)?;
            v.verify(msg, &s).map_err(bad)
        }
    }
}

/// A credential from a registration that checked out.
#[derive(Debug)]
pub struct NewCredential {
    pub id: Vec<u8>,
    pub cose: Vec<u8>,
    pub alg: i64,
    pub count: u32,
}

/// Check a registration (`navigator.credentials.create`). Returns the challenge it answers, for
/// the caller to match against the one it issued.
pub fn register(
    client_data_json: &[u8],
    attestation_object: &[u8],
    rp: &Rp,
) -> Result<(String, NewCredential), String> {
    let challenge = client_data(client_data_json, "webauthn.create", rp)?;
    let (att, _) = cbor_decode(attestation_object)?;
    let ad = att
        .text_key("authData")
        .and_then(Cbor::bytes)
        .ok_or("attestation without authData")?;
    let a = auth_data(ad)?;
    if a.rp_id_hash[..] != Sha256::digest(rp.id.as_bytes())[..] {
        return Err("the passkey was made for another site".into());
    }
    if a.flags & UP == 0 {
        return Err("no user presence".into());
    }
    let (id, cose) = a.cred.ok_or("no credential in the attestation")?;
    let (alg, _) = cose_key(&cose)?;
    Ok((
        challenge,
        NewCredential {
            id,
            cose,
            alg,
            count: a.count,
        },
    ))
}

/// Check an assertion (`navigator.credentials.get`) against the stored COSE key. Returns the
/// challenge it answers and the authenticator's signature counter.
pub fn assert(
    cose: &[u8],
    client_data_json: &[u8],
    authenticator_data: &[u8],
    signature: &[u8],
    rp: &Rp,
    need_uv: bool,
) -> Result<(String, u32), String> {
    let challenge = client_data(client_data_json, "webauthn.get", rp)?;
    let a = auth_data(authenticator_data)?;
    if a.rp_id_hash[..] != Sha256::digest(rp.id.as_bytes())[..] {
        return Err("the passkey belongs to another site".into());
    }
    if a.flags & UP == 0 {
        return Err("no user presence".into());
    }
    if need_uv && a.flags & UV == 0 {
        return Err("the passkey didn't check who you are (PIN or biometrics)".into());
    }
    let mut msg = authenticator_data.to_vec();
    msg.extend_from_slice(&Sha256::digest(client_data_json));
    verify(cose, &msg, signature)?;
    Ok((challenge, a.count))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn rfc6238_vectors() {
        // RFC 6238 appendix B, SHA-1, last 6 of the 8 digits.
        let key = b"12345678901234567890";
        for (t, code) in [
            (59u64, 287082u32),
            (1111111109, 81804),
            (1234567890, 5924),
            (2000000000, 279037),
        ] {
            assert_eq!(hotp(key, t / STEP), code, "t={t}");
        }
        assert_eq!(totp_match(key, "287 082", 59, 0), Some(1));
        assert_eq!(
            totp_match(key, "287082", 59 + 30, 0),
            Some(1),
            "a step late"
        );
        assert_eq!(totp_match(key, "287082", 59 + 90, 0), None, "too late");
        assert_eq!(totp_match(key, "287082", 59, 1), None, "used once already");
        assert_eq!(totp_match(key, "28708", 59, 0), None);
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32(key), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert!(otpauth_uri("PDU desk", "alice", key).starts_with(
            "otpauth://totp/PDU%20desk:alice?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=PDU%20desk"
        ));
    }

    #[test]
    fn recovery_codes() {
        let (codes, hashes) = new_recovery_codes();
        assert_eq!(codes.len(), RECOVERY_CODES);
        assert!(
            codes
                .iter()
                .all(|c| c.len() == 11 && c.as_bytes()[5] == b'-')
        );
        assert_eq!(
            recovery_hash(&codes[0].to_uppercase().replace('-', " ")),
            hashes[0]
        );
    }

    /// Enough CBOR writing for test credentials.
    pub(crate) fn enc(v: &Cbor, out: &mut Vec<u8>) {
        let head = |out: &mut Vec<u8>, major: u8, n: u64| {
            if n < 24 {
                out.push(major << 5 | n as u8);
            } else if n < 256 {
                out.extend([major << 5 | 24, n as u8]);
            } else {
                out.push(major << 5 | 25);
                out.extend((n as u16).to_be_bytes());
            }
        };
        match v {
            Cbor::Int(i) if *i >= 0 => head(out, 0, *i as u64),
            Cbor::Int(i) => head(out, 1, (-1 - *i) as u64),
            Cbor::Bytes(b) => {
                head(out, 2, b.len() as u64);
                out.extend(b);
            }
            Cbor::Text(t) => {
                head(out, 3, t.len() as u64);
                out.extend(t.as_bytes());
            }
            Cbor::Array(a) => {
                head(out, 4, a.len() as u64);
                a.iter().for_each(|x| enc(x, out));
            }
            Cbor::Map(m) => {
                head(out, 5, m.len() as u64);
                for (k, x) in m {
                    enc(k, out);
                    enc(x, out);
                }
            }
            Cbor::Bool(b) => out.push(if *b { 0xf5 } else { 0xf4 }),
            Cbor::Null => out.push(0xf6),
        }
    }

    /// A software authenticator (P-256) for tests here and in `auth`.
    pub(crate) struct TestKey {
        pub sk: p256::ecdsa::SigningKey,
        pub id: Vec<u8>,
    }

    impl TestKey {
        pub fn new() -> Self {
            Self {
                sk: p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).unwrap(),
                id: vec![1, 2, 3, 4, 5, 6, 7, 8],
            }
        }
        pub fn cose(&self) -> Vec<u8> {
            let pt = self.sk.verifying_key().to_encoded_point(false);
            let m = Cbor::Map(vec![
                (Cbor::Int(1), Cbor::Int(2)),
                (Cbor::Int(3), Cbor::Int(-7)),
                (Cbor::Int(-1), Cbor::Int(1)),
                (Cbor::Int(-2), Cbor::Bytes(pt.x().unwrap().to_vec())),
                (Cbor::Int(-3), Cbor::Bytes(pt.y().unwrap().to_vec())),
            ]);
            let mut out = Vec::new();
            enc(&m, &mut out);
            out
        }
        pub fn client_data(typ: &str, challenge: &str, origin: &str) -> Vec<u8> {
            format!(r#"{{"type":"{typ}","challenge":"{challenge}","origin":"{origin}","crossOrigin":false}}"#)
                .into_bytes()
        }
        /// (clientDataJSON, attestationObject)
        pub fn create(&self, challenge: &str, rp: &Rp) -> (Vec<u8>, Vec<u8>) {
            let mut ad = Sha256::digest(rp.id.as_bytes()).to_vec();
            ad.push(UP | UV | AT);
            ad.extend(0u32.to_be_bytes());
            ad.extend([0u8; 16]);
            ad.extend((self.id.len() as u16).to_be_bytes());
            ad.extend(&self.id);
            ad.extend(self.cose());
            let att = Cbor::Map(vec![
                (Cbor::Text("fmt".into()), Cbor::Text("none".into())),
                (Cbor::Text("attStmt".into()), Cbor::Map(vec![])),
                (Cbor::Text("authData".into()), Cbor::Bytes(ad)),
            ]);
            let mut out = Vec::new();
            enc(&att, &mut out);
            (
                Self::client_data("webauthn.create", challenge, &rp.origin),
                out,
            )
        }
        /// (clientDataJSON, authenticatorData, signature)
        pub fn get(
            &self,
            challenge: &str,
            rp: &Rp,
            flags: u8,
            count: u32,
        ) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
            use p256::ecdsa::signature::Signer;
            let cd = Self::client_data("webauthn.get", challenge, &rp.origin);
            let mut ad = Sha256::digest(rp.id.as_bytes()).to_vec();
            ad.push(flags);
            ad.extend(count.to_be_bytes());
            let mut msg = ad.clone();
            msg.extend(Sha256::digest(&cd));
            let sig: p256::ecdsa::Signature = self.sk.sign(&msg);
            (cd, ad, sig.to_der().as_bytes().to_vec())
        }
    }

    pub(crate) fn rp() -> Rp {
        Rp {
            id: "pdu.example".into(),
            origin: "https://pdu.example".into(),
        }
    }

    #[test]
    fn passkey_register_and_assert() {
        let k = TestKey::new();
        let rp = rp();
        let (cd, att) = k.create("chal1", &rp);
        let (ch, c) = register(&cd, &att, &rp).unwrap();
        assert_eq!(
            (ch.as_str(), c.alg, c.id.as_slice()),
            ("chal1", -7, &k.id[..])
        );
        let other = Rp {
            id: "evil.example".into(),
            origin: "https://evil.example".into(),
        };
        assert!(register(&cd, &att, &other).is_err(), "origin");
        let phish = Rp {
            id: "pdu.example".into(),
            origin: "https://pdu.example.evil".into(),
        };
        assert!(register(&cd, &att, &phish).is_err(), "origin");

        let (cd, ad, sig) = k.get("chal2", &rp, UP | UV, 5);
        assert_eq!(
            assert(&c.cose, &cd, &ad, &sig, &rp, true).unwrap(),
            ("chal2".into(), 5)
        );
        let mut bad = sig.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        assert!(
            assert(&c.cose, &cd, &ad, &bad, &rp, false).is_err(),
            "signature"
        );
        let (cd, ad, sig) = k.get("chal3", &rp, UP, 6);
        assert!(assert(&c.cose, &cd, &ad, &sig, &rp, true).is_err(), "no UV");
        assert!(assert(&c.cose, &cd, &ad, &sig, &rp, false).is_ok());
        let (cd, ad, sig) = k.get("chal4", &other, UP, 7);
        assert!(assert(&c.cose, &cd, &ad, &sig, &rp, false).is_err(), "rp");
    }

    #[test]
    fn cbor_limits() {
        assert!(cbor_decode(&[0x9f]).is_err(), "indefinite");
        assert!(
            cbor_decode(&[0x5a, 0xff, 0xff, 0xff, 0xff]).is_err(),
            "huge"
        );
        assert!(cbor_decode(&[0x62, 0x61]).is_err(), "truncated");
        let deep = [0x81u8; 40];
        assert!(cbor_decode(&deep).is_err(), "deep");
        assert_eq!(
            cbor_decode(&[0x39, 0x01, 0x00]).unwrap(),
            (Cbor::Int(-257), 3)
        );
    }
}

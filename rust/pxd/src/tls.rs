//! HTTPS: rustls (TLS 1.2 and 1.3) with the pure-Rust RustCrypto provider (`ring` doesn't build for
//! ARMv4). A self-signed ECDSA P-256 certificate is made on first boot (key from the kernel's
//! random pool; signatures are deterministic, so no RNG crate is involved).
//!
//! Certificates can be installed through the API (`PUT /api/v1/settings/tls`, by an admin or a
//! `certificate` token, as an ACME client's deploy hook would): checked (the key must match the
//! certificate, which the provider can't check itself; not expired; P-256, P-384 or RSA 2048-4096),
//! then swapped in for new connections without a restart. The pair it replaced is kept
//! (`.prev`) and can be restored. At start, a pair that can't be loaded falls back to the previous
//! one, then to a new self-signed certificate: pxd never fails to start over a certificate.
//!
//! ChaCha20-Poly1305 is preferred over AES-GCM (this CPU has no AES instructions: ChaCha is about
//! 3.5 times faster in software).
use crate::auth::random_bytes;
use crate::http::{Handler, Wrap, serve_stream};
use p256::ecdsa::{DerSignature, SigningKey};
use p256::pkcs8::{EncodePrivateKey, LineEnding};
use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, RwLock};
use x509_cert::builder::{Builder, CertificateBuilder, Profile};
use x509_cert::der::EncodePem;
use x509_cert::ext::pkix::SubjectAltName;
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::name::Name;
use x509_cert::serial_number::SerialNumber;
use x509_cert::spki::SubjectPublicKeyInfoOwned;
use x509_cert::time::Validity;

/// Whether a certificate with these names is for this PDU: its hostname (a bare name, as pxd knows it) is a
/// name's first label, or the whole name, or a wildcard (`*.lab.example.com`) stands for it.
pub fn names_cover(names: &[String], hostname: &str) -> bool {
    names.iter().any(|n| {
        n.eq_ignore_ascii_case(hostname)
            || n.split_once('.')
                .is_some_and(|(first, _)| first == "*" || first.eq_ignore_ascii_case(hostname))
    })
}

/// Make a key and a self-signed certificate for `hostname` (10 years).
pub fn create(cert_path: &Path, key_path: &Path, hostname: &str) -> Result<(), String> {
    let key = loop {
        if let Ok(k) = SigningKey::from_slice(&random_bytes(32)) {
            break k;
        }
    };
    let spki =
        SubjectPublicKeyInfoOwned::from_key(*key.verifying_key()).map_err(|e| e.to_string())?;
    let name = Name::from_str(&format!("CN={hostname},O=pxd")).map_err(|e| e.to_string())?;
    let mut serial = random_bytes(16);
    serial[0] &= 0x7f;
    let serial = SerialNumber::new(&serial).map_err(|e| e.to_string())?;
    let validity = Validity::from_now(std::time::Duration::from_secs(10 * 365 * 86400))
        .map_err(|e| e.to_string())?;
    let profile = Profile::Leaf {
        issuer: name.clone(),
        enable_key_agreement: false,
        enable_key_encipherment: false,
    };
    let mut b = CertificateBuilder::new(profile, serial, validity, name, spki, &key)
        .map_err(|e| e.to_string())?;
    let dns = x509_cert::der::asn1::Ia5String::new(hostname).map_err(|e| e.to_string())?;
    b.add_extension(&SubjectAltName(vec![GeneralName::DnsName(dns)]))
        .map_err(|e| e.to_string())?;
    let cert = b.build::<DerSignature>().map_err(|e| e.to_string())?;
    let cert_pem = cert.to_pem(LineEnding::LF).map_err(|e| e.to_string())?;
    let key_pem = key
        .to_pkcs8_pem(LineEnding::LF)
        .map_err(|e| e.to_string())?;
    crate::config::write_atomic(key_path, key_pem.as_bytes())?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(key_path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    crate::config::write_atomic(cert_path, cert_pem.as_bytes())
}

const MAX_CHAIN: usize = 8;

/// What the API shows about a certificate.
#[derive(Debug, Clone, Serialize)]
pub struct CertInfo {
    pub subject: String,
    pub issuer: String,
    /// DNS names and IP addresses it's for.
    pub names: Vec<String>,
    pub not_before: u64,
    pub not_after: u64,
    /// "ECDSA P-256", "ECDSA P-384" or "RSA 2048".
    pub key: String,
    /// SHA-256 of the certificate, as browsers show it.
    pub sha256: String,
    pub self_signed: bool,
    /// Certificates sent: the leaf and its intermediates.
    pub chain: usize,
}

/// A certificate chain and key, checked.
struct Pair {
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    info: CertInfo,
}

impl std::fmt::Debug for Pair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pair")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

fn oid(s: &str) -> x509_cert::der::asn1::ObjectIdentifier {
    x509_cert::der::asn1::ObjectIdentifier::new_unwrap(s)
}

/// Parse and check a PEM chain (leaf first) and key: they match, the key is a kind we serve, and
/// the certificate isn't expired. Warnings for what works but may surprise.
/// Check a pair as `Tls::install` would, without installing it.
pub fn inspect(cert_pem: &[u8], key_pem: &[u8]) -> Result<(CertInfo, Vec<String>), String> {
    check(cert_pem, key_pem, crate::unix_now()).map(|(p, w)| (p.info, w))
}

fn check(cert_pem: &[u8], key_pem: &[u8], now: u64) -> Result<(Pair, Vec<String>), String> {
    use p256::pkcs8::DecodePrivateKey as _;
    use x509_cert::der::{Decode, Encode};
    if key_pem.windows(9).any(|w| w == b"ENCRYPTED") {
        return Err("the private key is encrypted: install it decrypted (it's stored readable only by root)".into());
    }
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem)
        .collect::<Result<_, _>>()
        .map_err(|e| format!("certificate: {e}"))?;
    if certs.is_empty() {
        return Err("no certificate (PEM, -----BEGIN CERTIFICATE-----)".into());
    }
    if certs.len() > MAX_CHAIN {
        return Err(format!("at most {MAX_CHAIN} certificates in the chain"));
    }
    let key = PrivateKeyDer::from_pem_slice(key_pem).map_err(|_| {
        "no private key (PEM: PRIVATE KEY, EC PRIVATE KEY or RSA PRIVATE KEY)".to_string()
    })?;
    let parsed: Vec<x509_cert::Certificate> = certs
        .iter()
        .map(|c| x509_cert::Certificate::from_der(c.as_ref()))
        .collect::<Result<_, _>>()
        .map_err(|e| format!("certificate: {e}"))?;
    let leaf = &parsed[0].tbs_certificate;
    let spki = &leaf.subject_public_key_info;
    let bits = spki.subject_public_key.raw_bytes();
    let alg = spki.algorithm.oid;
    let curve = spki
        .algorithm
        .parameters
        .as_ref()
        .and_then(|p| p.decode_as::<x509_cert::der::asn1::ObjectIdentifier>().ok());
    let mismatch = || "the private key isn't the certificate's".to_string();
    let kind = if alg == oid("1.2.840.10045.2.1") && curve == Some(oid("1.2.840.10045.3.1.7")) {
        let k = match &key {
            PrivateKeyDer::Pkcs8(d) => {
                p256::SecretKey::from_pkcs8_der(d.secret_pkcs8_der()).map_err(|_| mismatch())?
            }
            PrivateKeyDer::Sec1(d) => {
                p256::SecretKey::from_sec1_der(d.secret_sec1_der()).map_err(|_| mismatch())?
            }
            _ => return Err(mismatch()),
        };
        use p256::elliptic_curve::sec1::ToEncodedPoint;
        if k.public_key().to_encoded_point(false).as_bytes() != bits {
            return Err(mismatch());
        }
        "ECDSA P-256".to_string()
    } else if alg == oid("1.2.840.10045.2.1") && curve == Some(oid("1.3.132.0.34")) {
        let k = match &key {
            PrivateKeyDer::Pkcs8(d) => {
                p384::SecretKey::from_pkcs8_der(d.secret_pkcs8_der()).map_err(|_| mismatch())?
            }
            PrivateKeyDer::Sec1(d) => {
                p384::SecretKey::from_sec1_der(d.secret_sec1_der()).map_err(|_| mismatch())?
            }
            _ => return Err(mismatch()),
        };
        use p384::elliptic_curve::sec1::ToEncodedPoint;
        if k.public_key().to_encoded_point(false).as_bytes() != bits {
            return Err(mismatch());
        }
        "ECDSA P-384".to_string()
    } else if alg == oid("1.2.840.113549.1.1.1") {
        use rsa::pkcs1::{DecodeRsaPrivateKey, DecodeRsaPublicKey};
        use rsa::pkcs8::DecodePrivateKey;
        use rsa::traits::PublicKeyParts;
        let k =
            match &key {
                PrivateKeyDer::Pkcs8(d) => rsa::RsaPrivateKey::from_pkcs8_der(d.secret_pkcs8_der())
                    .map_err(|_| mismatch())?,
                PrivateKeyDer::Pkcs1(d) => rsa::RsaPrivateKey::from_pkcs1_der(d.secret_pkcs1_der())
                    .map_err(|_| mismatch())?,
                _ => return Err(mismatch()),
            };
        let public = rsa::RsaPublicKey::from_pkcs1_der(bits).map_err(|_| mismatch())?;
        if k.to_public_key() != public {
            return Err(mismatch());
        }
        let size = public.n().bits();
        if !(2048..=4096).contains(&size) {
            return Err(format!("RSA keys of 2048-4096 bits (this one: {size})"));
        }
        format!("RSA {size}")
    } else {
        return Err("the certificate's key must be ECDSA P-256 or P-384, or RSA (browsers don't take Ed25519 certificates)".into());
    };
    let t = |v: &x509_cert::time::Time| v.to_unix_duration().as_secs();
    let (not_before, not_after) = (t(&leaf.validity.not_before), t(&leaf.validity.not_after));
    if not_after <= now {
        return Err(format!(
            "the certificate expired {} days ago",
            (now - not_after) / 86400
        ));
    }
    let mut names = Vec::new();
    for e in leaf.extensions.iter().flatten() {
        if e.extn_id == oid("2.5.29.17")
            && let Ok(san) = x509_cert::ext::pkix::SubjectAltName::from_der(e.extn_value.as_bytes())
        {
            for g in san.0 {
                match g {
                    GeneralName::DnsName(d) => names.push(d.to_string()),
                    GeneralName::IpAddress(ip) => match ip.as_bytes().len() {
                        4 => {
                            let b: [u8; 4] = ip.as_bytes().try_into().unwrap_or_default();
                            names.push(std::net::Ipv4Addr::from(b).to_string());
                        }
                        16 => {
                            let b: [u8; 16] = ip.as_bytes().try_into().unwrap_or_default();
                            names.push(std::net::Ipv6Addr::from(b).to_string());
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
    }
    let mut warnings = Vec::new();
    if not_before > now {
        warnings.push(
            "the certificate isn't valid yet by this PDU's clock (is the time right?)".into(),
        );
    } else if not_after - now < 30 * 86400 {
        warnings.push(format!(
            "the certificate expires in {} days",
            (not_after - now) / 86400
        ));
    }
    if kind.starts_with("RSA") {
        warnings.push(
            "RSA keys make each new connection several times slower on this CPU than ECDSA P-256"
                .into(),
        );
    }
    for w in parsed.windows(2) {
        if w[0].tbs_certificate.issuer != w[1].tbs_certificate.subject {
            warnings.push("the chain isn't in order (each certificate, then its issuer's)".into());
            break;
        }
    }
    let self_signed = leaf.issuer == leaf.subject;
    if parsed.len() == 1 && !self_signed {
        warnings.push(
            "no intermediate certificates: browsers may not trust it (install the full chain)"
                .into(),
        );
    }
    let der = parsed[0].to_der().unwrap_or_default();
    use sha2::Digest;
    let sha256 = sha2::Sha256::digest(&der)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    let info = CertInfo {
        subject: leaf.subject.to_string(),
        issuer: leaf.issuer.to_string(),
        names,
        not_before,
        not_after,
        key: kind,
        sha256,
        self_signed,
        chain: certs.len(),
    };
    Ok((Pair { certs, key, info }, warnings))
}

fn is_chacha(s: rustls::CipherSuite) -> bool {
    use rustls::CipherSuite as C;
    matches!(
        s,
        C::TLS13_CHACHA20_POLY1305_SHA256
            | C::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256
            | C::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256
    )
}

fn server_config(p: &Pair) -> Result<Arc<ServerConfig>, String> {
    let mut provider = rustls_rustcrypto::provider();
    provider
        .cipher_suites
        .sort_by_key(|s| !is_chacha(s.suite()));
    let mut cfg = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(p.certs.clone(), p.key.clone_key())
        .map_err(|e| e.to_string())?;
    cfg.ignore_client_order = true;
    Ok(Arc::new(cfg))
}

/// The certificate pxd serves, swapped in place when a new one is installed.
pub struct Tls {
    dir: PathBuf,
    hostname: String,
    current: RwLock<(Arc<ServerConfig>, CertInfo)>,
    /// Serialises installs.
    changing: std::sync::Mutex<()>,
}

impl Tls {
    fn files(&self, prev: bool) -> (PathBuf, PathBuf) {
        let x = if prev { ".prev" } else { "" };
        (
            self.dir.join(format!("tls-cert.pem{x}")),
            self.dir.join(format!("tls-key.pem{x}")),
        )
    }

    fn load(cert: &Path, key: &Path) -> Result<(Arc<ServerConfig>, CertInfo), String> {
        let c = std::fs::read(cert).map_err(|e| format!("{}: {e}", cert.display()))?;
        let k = std::fs::read(key).map_err(|e| format!("{}: {e}", key.display()))?;
        // Expired still loads at start (better than none); installing one is refused.
        let (pair, _) = check(&c, &k, 0)?;
        Ok((server_config(&pair)?, pair.info))
    }

    /// The certificate in `dir`: the installed pair, else the previous one, else a new self-signed
    /// one for `hostname`. Returns what happened, for the event log.
    pub fn open(dir: &Path, hostname: &str) -> Result<(Self, Vec<String>), String> {
        let mut t = Self {
            dir: dir.to_path_buf(),
            hostname: hostname.into(),
            current: RwLock::new((
                Arc::new(
                    ServerConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
                        .with_safe_default_protocol_versions()
                        .map_err(|e| e.to_string())?
                        .with_no_client_auth()
                        .with_cert_resolver(Arc::new(
                            rustls::server::ResolvesServerCertUsingSni::new(),
                        )),
                ),
                CertInfo {
                    subject: String::new(),
                    issuer: String::new(),
                    names: vec![],
                    not_before: 0,
                    not_after: 0,
                    key: String::new(),
                    sha256: String::new(),
                    self_signed: true,
                    chain: 0,
                },
            )),
            changing: std::sync::Mutex::new(()),
        };
        let mut notes = Vec::new();
        let (cp, kp) = t.files(false);
        let loaded = if cp.exists() || kp.exists() {
            match Self::load(&cp, &kp) {
                Ok(x) => Some(x),
                Err(e) => {
                    let stamp = crate::unix_now();
                    for f in [&cp, &kp] {
                        let mut n = f.file_name().unwrap_or_default().to_os_string();
                        n.push(format!(".unreadable-{stamp}"));
                        let _ = std::fs::rename(f, f.with_file_name(n));
                    }
                    let (pc, pk) = t.files(true);
                    match Self::load(&pc, &pk) {
                        Ok(x) => {
                            let _ = std::fs::copy(&pc, &cp);
                            let _ = std::fs::copy(&pk, &kp);
                            notes.push(format!("the HTTPS certificate couldn't be loaded ({e}): using the previous one"));
                            Some(x)
                        }
                        Err(_) => {
                            notes.push(format!("the HTTPS certificate couldn't be loaded ({e}): made a new self-signed one"));
                            None
                        }
                    }
                }
            }
        } else {
            None
        };
        let current = match loaded {
            Some(x) => x,
            None => {
                create(&cp, &kp, hostname)?;
                Self::load(&cp, &kp)?
            }
        };
        t.current = RwLock::new(current);
        Ok((t, notes))
    }

    /// For each new connection.
    pub fn config(&self) -> Arc<ServerConfig> {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
    }

    pub fn info(&self) -> CertInfo {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .clone()
    }

    /// The pair `install` would go back to.
    pub fn previous(&self) -> Option<CertInfo> {
        let (c, k) = self.files(true);
        let (c, k) = (std::fs::read(c).ok()?, std::fs::read(k).ok()?);
        check(&c, &k, 0).ok().map(|(p, _)| p.info)
    }

    pub fn hostname(&self) -> &str {
        &self.hostname
    }

    /// Install a new pair (checked), keeping the one in use as the previous; new connections get it
    /// at once. Returns its details and warnings.
    pub fn install(
        &self,
        cert_pem: &[u8],
        key_pem: &[u8],
    ) -> Result<(CertInfo, Vec<String>), String> {
        let (pair, mut warnings) = check(cert_pem, key_pem, crate::unix_now())?;
        let cfg = server_config(&pair)?;
        if !names_cover(&pair.info.names, &self.hostname) {
            warnings.push(format!(
                "it isn't for this PDU's hostname ({}): browsers will warn unless you use one of its names",
                self.hostname
            ));
        }
        let _g = self.changing.lock().unwrap_or_else(|e| e.into_inner());
        self.write(cert_pem, key_pem)?;
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = (cfg, pair.info.clone());
        Ok((pair.info, warnings))
    }

    /// The pair in use, as PEM (certificate chain, key): for a backup.
    pub fn pem(&self) -> Option<(String, String)> {
        let (c, k) = self.files(false);
        Some((
            std::fs::read_to_string(c).ok()?,
            std::fs::read_to_string(k).ok()?,
        ))
    }

    /// Back to the previous pair (which becomes the previous one in turn).
    pub fn restore_previous(&self) -> Result<CertInfo, String> {
        let _g = self.changing.lock().unwrap_or_else(|e| e.into_inner());
        let (pc, pk) = self.files(true);
        let (c, k) = (
            std::fs::read(&pc).map_err(|_| "no previous certificate".to_string())?,
            std::fs::read(&pk).map_err(|_| "no previous certificate".to_string())?,
        );
        let (pair, _) = check(&c, &k, 0)?;
        let cfg = server_config(&pair)?;
        self.write(&c, &k)?;
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = (cfg, pair.info.clone());
        Ok(pair.info)
    }

    /// A new self-signed certificate for this PDU's hostname.
    pub fn new_self_signed(&self) -> Result<CertInfo, String> {
        let tmp = self.dir.join("tls-new");
        let (tc, tk) = (tmp.with_extension("cert"), tmp.with_extension("key"));
        create(&tc, &tk, &self.hostname)?;
        let (c, k) = (
            std::fs::read(&tc).map_err(|e| e.to_string())?,
            std::fs::read(&tk).map_err(|e| e.to_string())?,
        );
        let _ = std::fs::remove_file(&tc);
        let _ = std::fs::remove_file(&tk);
        self.install(&c, &k).map(|(i, _)| i)
    }

    /// The pair in use becomes the previous; `cert`/`key` the current. A crash part way leaves a
    /// pair that `open` falls back from.
    fn write(&self, cert: &[u8], key: &[u8]) -> Result<(), String> {
        use crate::config::write_atomic;
        use std::os::unix::fs::PermissionsExt;
        let (cp, kp) = self.files(false);
        let (pc, pk) = self.files(true);
        let private = |p: &Path| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| e.to_string())
        };
        if let (Ok(c), Ok(k)) = (std::fs::read(&cp), std::fs::read(&kp)) {
            write_atomic(&pk, &k)?;
            private(&pk)?;
            write_atomic(&pc, &c)?;
        }
        write_atomic(&kp, key)?;
        private(&kp)?;
        write_atomic(&cp, cert)
    }
}

/// Serve each accepted connection over TLS, with the certificate in use when it arrives.
pub fn wrap(tls: Arc<Tls>) -> Wrap {
    Arc::new(move |tcp, peer, handler: &Handler| {
        let Ok(conn) = rustls::ServerConnection::new(tls.config()) else {
            return;
        };
        let sock = tcp.try_clone().ok();
        serve_stream(
            rustls::StreamOwned::new(conn, tcp),
            peer,
            true,
            handler,
            sock.as_ref(),
        );
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cover_the_hostname() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(names_cover(&n(&["*.lab.example.com"]), "rack-pdu-1"));
        assert!(names_cover(
            &n(&["Rack-PDU-1.lab.example.com"]),
            "rack-pdu-1"
        ));
        assert!(names_cover(&n(&["pdu"]), "pdu"));
        assert!(!names_cover(
            &n(&["other.lab.example.com", "pdu"]),
            "rack-pdu-1"
        ));
        assert!(!names_cover(&n(&[]), "rack-pdu-1"));
    }

    fn data(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pxd-tls-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn checks_keys_against_certificates() {
        let now = crate::unix_now();
        let (p, w) = check(&data("p384-cert.pem"), &data("p384-key.pem"), now).unwrap();
        assert_eq!(p.info.key, "ECDSA P-384");
        assert_eq!(p.info.names, ["pdu.example", "192.0.2.10"]);
        assert!(p.info.self_signed && w.is_empty(), "{w:?}");
        let (p, w) = check(&data("rsa-cert.pem"), &data("rsa-pkcs1-key.pem"), now).unwrap();
        assert_eq!(p.info.key, "RSA 2048");
        assert!(w.iter().any(|w| w.contains("slower")));
        assert!(
            check(&data("rsa-cert.pem"), &data("rsa-key.pem"), now).is_ok(),
            "PKCS#8 too"
        );
        let (p, _) = check(&data("sec1-cert.pem"), &data("sec1-key.pem"), now).unwrap();
        assert_eq!(p.info.key, "ECDSA P-256");
        assert!(
            check(&data("p384-cert.pem"), &data("sec1-key.pem"), now)
                .unwrap_err()
                .contains("isn't the certificate's")
        );
        assert!(
            check(&data("rsa-cert.pem"), &data("p384-key.pem"), now)
                .unwrap_err()
                .contains("isn't the certificate's")
        );
        assert!(
            check(&data("expired-cert.pem"), &data("expired-key.pem"), now)
                .unwrap_err()
                .contains("expired")
        );
        assert!(check(b"junk", &data("sec1-key.pem"), now).is_err());
        let enc =
            b"-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----\n";
        assert!(
            check(&data("sec1-cert.pem"), enc, now)
                .unwrap_err()
                .contains("encrypted")
        );
    }

    #[test]
    fn install_swap_restore_and_fall_back() {
        let d = dir("swap");
        let (t, notes) = Tls::open(&d, "desk").unwrap();
        assert!(notes.is_empty());
        let first = t.info();
        assert!(first.self_signed && first.key == "ECDSA P-256" && first.names == ["desk"]);
        assert!(t.previous().is_none());
        let cfg_before = t.config();
        let (info, w) = t
            .install(&data("p384-cert.pem"), &data("p384-key.pem"))
            .unwrap();
        assert_eq!(info.key, "ECDSA P-384");
        assert!(w.iter().any(|w| w.contains("hostname")), "{w:?}");
        assert!(
            !Arc::ptr_eq(&cfg_before, &t.config()),
            "new connections get the new one"
        );
        assert_eq!(t.previous().unwrap().sha256, first.sha256);
        assert!(
            t.install(&data("p384-cert.pem"), &data("sec1-key.pem"))
                .is_err()
        );
        assert_eq!(
            t.info().key,
            "ECDSA P-384",
            "a refused install changes nothing"
        );
        assert_eq!(t.restore_previous().unwrap().sha256, first.sha256);
        assert_eq!(t.previous().unwrap().key, "ECDSA P-384");

        // A damaged pair at start: the previous one is used.
        std::fs::write(d.join("tls-key.pem"), b"damaged").unwrap();
        let (t2, notes) = Tls::open(&d, "desk").unwrap();
        assert!(notes[0].contains("previous"), "{notes:?}");
        assert_eq!(t2.info().key, "ECDSA P-384");
        // Both damaged: a new self-signed one.
        std::fs::write(d.join("tls-key.pem"), b"damaged").unwrap();
        std::fs::write(d.join("tls-key.pem.prev"), b"damaged").unwrap();
        let (t3, notes) = Tls::open(&d, "desk").unwrap();
        assert!(notes[0].contains("self-signed"), "{notes:?}");
        assert!(t3.info().self_signed && t3.info().key == "ECDSA P-256");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn chacha_first() {
        let d = dir("chacha");
        let (t, _) = Tls::open(&d, "pdu").unwrap();
        let cfg = t.config();
        assert!(cfg.ignore_client_order);
        assert!(is_chacha(cfg.crypto_provider().cipher_suites[0].suite()));
        let _ = std::fs::remove_dir_all(&d);
    }
}

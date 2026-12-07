//! Users, sessions and API tokens.
//!
//! - Passwords: Argon2id (1.5 MiB, t=2: about 0.65 s on the PDU), PHC strings, in `secrets.json`
//!   (mode 0600). Older hashes keep verifying: their parameters are in the string.
//! - Sessions: 256-bit random cookies; 30 min idle and 12 h absolute timeouts; in memory only.
//! - API tokens: `pxd_<id>_<secret>`; only a SHA-256 of the secret is stored; scoped by role and
//!   outlets.
//! - Failed logins: per address, 5 free, then a lock-out that doubles up to 15 min. An attempt
//!   counts as failed before its password is checked, so parallel attempts can't get past the count.
//! - One Argon2 hash at a time (each takes 1.5 MiB and most of the CPU for 0.65 s): others wait up to
//!   [`HASH_WAIT`], then get "busy".
//! - Two-step sign-in (optional, per user): an authenticator app (TOTP), passkeys, and 10 one-time
//!   recovery codes made with the first of those. A right password then gives a ticket (5 minutes,
//!   5 tries), and the session comes with the second step. Wrong codes lock that user's second step
//!   out like failed logins do an address. A passkey that checks who you are (PIN or biometrics)
//!   also signs in on its own, without the password. Changing these needs the password again.
use crate::mfa;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::hash::Hash;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

const SESSION_IDLE: Duration = Duration::from_secs(30 * 60);
const SESSION_MAX: Duration = Duration::from_secs(12 * 3600);
const FREE_FAILURES: u32 = 5;
const MIN_PASSWORD: usize = 8;
const MAX_PASSWORD: usize = 256;
/// How long a password check waits for another to finish.
const HASH_WAIT: Duration = Duration::from_secs(3);
/// From a right password to the second step.
const TICKET_TTL: Duration = Duration::from_secs(5 * 60);
const TICKET_TRIES: u32 = 5;
const MAX_TICKETS: usize = 256;
/// WebAuthn challenges: how long each is good for, and how many are kept.
const CHALLENGE_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_CHALLENGES: usize = 64;
/// From showing a new authenticator-app key to its first code.
const ENROL_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_PASSKEYS: usize = 10;
/// What the browser is given to wait for the authenticator (ms).
const WEBAUTHN_TIMEOUT_MS: u32 = 120_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Admin,
    Operator,
    Viewer,
    /// Tokens only: may install HTTPS certificates and nothing else (an ACME client's deploy hook).
    Certificate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub name: String,
    pub role: Role,
    /// Outlets an operator may switch; None = all.
    pub outlets: Option<Vec<u8>>,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub totp: Option<Totp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub passkeys: Vec<Passkey>,
    /// SHA-256 of each recovery code not yet used.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recovery: Vec<String>,
}

impl User {
    pub fn has_mfa(&self) -> bool {
        self.totp.is_some() || !self.passkeys.is_empty()
    }

    /// The second steps this user can sign in with.
    fn methods(&self) -> Vec<&'static str> {
        let mut m = Vec::new();
        if self.totp.is_some() {
            m.push("totp");
        }
        if !self.passkeys.is_empty() {
            m.push("passkey");
        }
        if !self.recovery.is_empty() {
            m.push("recovery");
        }
        m
    }
}

/// An authenticator app's shared key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Totp {
    /// base64url.
    pub key: String,
    /// The time step of the last code used: each code works once.
    #[serde(default)]
    pub last: u64,
    pub added: u64,
}

/// A passkey (WebAuthn credential).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Passkey {
    /// Credential ID, base64url.
    pub id: String,
    pub name: String,
    /// The host name it was made for (the WebAuthn relying party): it works only there.
    pub rp: String,
    /// COSE public key, base64url.
    pub cose: String,
    /// The authenticator's signature counter (0: it keeps none).
    #[serde(default)]
    pub count: u32,
    pub added: u64,
    #[serde(default)]
    pub used: Option<u64>,
}

/// A user as the API lists them.
#[derive(Debug, Clone, Serialize)]
pub struct UserInfo {
    pub name: String,
    pub role: Role,
    pub outlets: Option<Vec<u8>>,
    /// Two-step sign-in set up: "totp", "passkey".
    pub mfa: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PasskeyInfo {
    pub id: String,
    pub name: String,
    pub rp: String,
    pub added: u64,
    pub used: Option<u64>,
}

/// A user's two-step sign-in, as they see it.
#[derive(Debug, Clone, Serialize)]
pub struct MfaStatus {
    /// When the authenticator app was added, if it is.
    pub totp: Option<u64>,
    pub passkeys: Vec<PasskeyInfo>,
    pub recovery_left: usize,
}

/// After a right password.
#[derive(Debug)]
pub enum LoginStep {
    /// Signed in: the session token.
    Done(String, Principal),
    /// A second step is due: the ticket for it, and the methods this user has.
    SecondStep {
        ticket: String,
        methods: Vec<&'static str>,
    },
}

/// A completed sign-in.
#[derive(Debug)]
pub struct SignedIn {
    pub token: String,
    pub principal: Principal,
    /// "totp", "recovery" or "passkey".
    pub how: &'static str,
    /// Recovery codes left, when one was used.
    pub recovery_left: Option<usize>,
}

/// A passkey's answer (`navigator.credentials.get`), its binary parts base64url.
#[derive(Debug, Deserialize)]
pub struct Assertion {
    pub id: String,
    #[serde(rename = "clientDataJSON")]
    pub client_data_json: String,
    #[serde(rename = "authenticatorData")]
    pub authenticator_data: String,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Token {
    pub id: String,
    pub name: String,
    pub role: Role,
    pub outlets: Option<Vec<u8>>,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub hash: String,
    pub created: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Secrets {
    users: Vec<User>,
    tokens: Vec<Token>,
}

/// Who is asking, and what they may do.
#[derive(Debug, Clone)]
pub struct Principal {
    pub name: String,
    pub role: Role,
    pub outlets: Option<Vec<u8>>,
    /// Authenticated by a session cookie (CSRF rules apply) rather than a bearer token.
    pub cookie: bool,
}

impl Principal {
    pub fn is_admin(&self) -> bool {
        self.role == Role::Admin
    }

    pub fn can_switch(&self, n: u8) -> bool {
        match self.role {
            Role::Admin => true,
            Role::Operator => self.outlets.as_ref().is_none_or(|o| o.contains(&n)),
            Role::Viewer | Role::Certificate => false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum AuthError {
    Invalid,
    /// The second step took too long or too many tries: start again.
    Expired,
    /// Locked out for this many seconds.
    Locked(u64),
    Policy(String),
    /// Another password is being checked: try again.
    Busy,
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthError::Invalid => write!(f, "invalid credentials"),
            AuthError::Expired => write!(f, "the sign-in has expired: start again"),
            AuthError::Locked(s) => write!(f, "too many failures: try again in {s} s"),
            AuthError::Policy(m) => write!(f, "{m}"),
            AuthError::Busy => write!(f, "busy checking another password: try again"),
        }
    }
}

struct Session {
    user: String,
    created: Instant,
    seen: Instant,
}

/// A right password waiting for its second step.
struct Ticket {
    user: String,
    created: Instant,
    tries: u32,
}

#[derive(Debug, PartialEq, Eq)]
enum Purpose {
    /// A new passkey for this user, on this host.
    Register { user: String, rp: String },
    /// Signing in on this host: the second step for a user, or by passkey alone.
    Login { user: Option<String>, rp: String },
}

struct Challenge {
    purpose: Purpose,
    created: Instant,
}

/// Seconds left of a lock-out after `n` failures, the last at `last`.
fn lock_left(n: u32, last: Instant, now: Instant) -> Option<u64> {
    if n < FREE_FAILURES {
        return None;
    }
    let lock = Duration::from_secs((30u64 << (n - FREE_FAILURES).min(5)).min(900));
    let gone = now.duration_since(last);
    (gone < lock).then(|| (lock - gone).as_secs() + 1)
}

type Failures<K> = Mutex<HashMap<K, (u32, Instant)>>;

/// Refuse if `key` is locked out; else count this attempt as failed until it succeeds (so
/// parallel attempts can't get past the count).
fn begin_attempt<K: Eq + Hash + Clone>(map: &Failures<K>, key: &K) -> Result<(), AuthError> {
    let now = Instant::now();
    let mut f = map.lock().unwrap_or_else(|e| e.into_inner());
    if f.len() > 4096 {
        // Many keys (a scan): forget those not locked out.
        f.retain(|_, (n, _)| *n >= FREE_FAILURES);
    }
    if let Some(&(n, last)) = f.get(key)
        && let Some(left) = lock_left(n, last, now)
    {
        return Err(AuthError::Locked(left));
    }
    let e = f.entry(key.clone()).or_insert((0, now));
    *e = (e.0 + 1, now);
    Ok(())
}

fn attempt_ok<K: Eq + Hash>(map: &Failures<K>, key: &K) {
    map.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
}

pub struct Auth {
    path: Option<PathBuf>,
    secrets: RwLock<Secrets>,
    sessions: Mutex<HashMap<String, Session>>,
    /// Failed logins by address.
    failures: Failures<IpAddr>,
    /// Failed second steps by user.
    mfa_failures: Failures<String>,
    /// Second-step tickets by SHA-256.
    tickets: Mutex<HashMap<String, Ticket>>,
    /// WebAuthn challenges given out, by value.
    challenges: Mutex<HashMap<String, Challenge>>,
    /// Authenticator-app keys shown but not yet confirmed, by user.
    enrolling: Mutex<HashMap<String, (Vec<u8>, Instant)>>,
    /// Held from the setup check to the first admin's creation.
    setup_lock: Mutex<()>,
    /// Why the user database couldn't be read. Then nobody can log in, and setup stays closed (it
    /// would let anyone on the network make themselves admin): it is repaired over SSH.
    locked: Option<String>,
}

/// Random bytes from the kernel (`getrandom()`: blocks until the kernel's pool is ready, so a key
/// made early in the first boot is never weak).
pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("getrandom");
    b
}

/// Run one Argon2 computation, one at a time (a backup's key too: they share the memory).
pub(crate) fn hashing<T>(f: impl FnOnce() -> T) -> Result<T, AuthError> {
    static PERMIT: Mutex<()> = Mutex::new(());
    let end = Instant::now() + HASH_WAIT;
    loop {
        match PERMIT.try_lock() {
            Ok(_g) => return Ok(f()),
            Err(std::sync::TryLockError::Poisoned(e)) => {
                let _g = e.into_inner();
                return Ok(f());
            }
            Err(std::sync::TryLockError::WouldBlock) if Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(std::sync::TryLockError::WouldBlock) => return Err(AuthError::Busy),
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn sha256_hex(s: &str) -> String {
    hex(&Sha256::digest(s.as_bytes()))
}

fn eq_ct(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn argon() -> Argon2<'static> {
    Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(1536, 2, 1, None).expect("params"),
    )
}

pub fn hash_password(pw: &str) -> Result<String, AuthError> {
    let n = pw.chars().count();
    if n < MIN_PASSWORD || pw.len() > MAX_PASSWORD {
        return Err(AuthError::Policy(format!(
            "passwords: {MIN_PASSWORD} to {MAX_PASSWORD} characters"
        )));
    }
    let salt =
        SaltString::encode_b64(&random_bytes(16)).map_err(|e| AuthError::Policy(e.to_string()))?;
    hashing(|| {
        argon()
            .hash_password(pw.as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|e| AuthError::Policy(e.to_string()))
    })?
}

fn verify_password(pw: &str, phc: &str) -> Result<bool, AuthError> {
    if pw.len() > MAX_PASSWORD {
        return Ok(false);
    }
    hashing(|| {
        PasswordHash::new(phc).is_ok_and(|h| argon().verify_password(pw.as_bytes(), &h).is_ok())
    })
}

pub fn valid_name(n: &str) -> bool {
    (1..=32).contains(&n.len())
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

impl Auth {
    /// Load `path` (missing = no users yet: setup mode). `None` = in memory (tests).
    pub fn load(path: Option<PathBuf>) -> Result<Self, String> {
        let secrets = match &path {
            Some(p) if p.exists() => {
                let s = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
                serde_json::from_str(&s).map_err(|e| format!("{}: {e}", p.display()))?
            }
            _ => Secrets::default(),
        };
        Ok(Self {
            path,
            secrets: RwLock::new(secrets),
            sessions: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
            mfa_failures: Mutex::new(HashMap::new()),
            tickets: Mutex::new(HashMap::new()),
            challenges: Mutex::new(HashMap::new()),
            enrolling: Mutex::new(HashMap::new()),
            setup_lock: Mutex::new(()),
            locked: None,
        })
    }

    /// No users can be read (`why`): nothing is accepted until the file is repaired.
    pub fn locked(why: String) -> Self {
        Self {
            path: None,
            secrets: RwLock::new(Secrets::default()),
            sessions: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
            mfa_failures: Mutex::new(HashMap::new()),
            tickets: Mutex::new(HashMap::new()),
            challenges: Mutex::new(HashMap::new()),
            enrolling: Mutex::new(HashMap::new()),
            setup_lock: Mutex::new(()),
            locked: Some(why),
        }
    }

    /// Why logging in is impossible, if it is.
    pub fn lock_reason(&self) -> Option<&str> {
        self.locked.as_deref()
    }

    fn save(&self) -> Result<(), String> {
        let Some(p) = &self.path else { return Ok(()) };
        let data =
            serde_json::to_vec_pretty(&*self.secrets.read().unwrap_or_else(|e| e.into_inner()))
                .map_err(|e| e.to_string())?;
        crate::config::write_atomic(p, &data)?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())
    }

    pub fn needs_setup(&self) -> bool {
        self.locked.is_none()
            && self
                .secrets
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .users
                .is_empty()
    }

    fn principal(u: &User, cookie: bool) -> Principal {
        Principal {
            name: u.name.clone(),
            role: u.role,
            outlets: u.outlets.clone(),
            cookie,
        }
    }

    fn new_session(&self, user: &str) -> String {
        let token = hex(&random_bytes(32));
        let now = Instant::now();
        let mut s = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        s.retain(|_, v| {
            now.duration_since(v.seen) < SESSION_IDLE && now.duration_since(v.created) < SESSION_MAX
        });
        s.insert(
            sha256_hex(&token),
            Session {
                user: user.into(),
                created: now,
                seen: now,
            },
        );
        token
    }

    /// First boot only: create the first admin and log them in.
    pub fn setup(&self, name: &str, pw: &str) -> Result<(String, Principal), AuthError> {
        // Two setups at once must not both make an admin.
        let _g = self.setup_lock.lock().unwrap_or_else(|e| e.into_inner());
        if !self.needs_setup() {
            return Err(AuthError::Policy("already set up".into()));
        }
        self.add_user(name, Role::Admin, None, pw)?;
        let u = self.user(name).ok_or(AuthError::Invalid)?;
        Ok((self.new_session(name), Self::principal(&u, true)))
    }

    /// The password: a session, or a ticket for the second step.
    pub fn login(&self, name: &str, pw: &str, peer: IpAddr) -> Result<LoginStep, AuthError> {
        let u = self.check_password(name, pw, peer)?;
        if !u.has_mfa() {
            return Ok(LoginStep::Done(
                self.new_session(&u.name),
                Self::principal(&u, true),
            ));
        }
        let ticket = hex(&random_bytes(32));
        let now = Instant::now();
        let mut t = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        t.retain(|_, v| now.duration_since(v.created) < TICKET_TTL && v.tries < TICKET_TRIES);
        if t.len() >= MAX_TICKETS
            && let Some(k) = t
                .iter()
                .min_by_key(|(_, v)| v.created)
                .map(|(k, _)| k.clone())
        {
            t.remove(&k);
        }
        t.insert(
            sha256_hex(&ticket),
            Ticket {
                user: u.name.clone(),
                created: now,
                tries: 0,
            },
        );
        Ok(LoginStep::SecondStep {
            ticket,
            methods: u.methods(),
        })
    }

    /// The user a ticket is for, if it's still good (for the event log).
    pub fn ticket_name(&self, ticket: &str) -> Option<String> {
        self.ticket_user(ticket, false).ok()
    }

    /// The user a ticket is for; `try_it` counts a try.
    fn ticket_user(&self, ticket: &str, try_it: bool) -> Result<String, AuthError> {
        let now = Instant::now();
        let mut t = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        t.retain(|_, v| now.duration_since(v.created) < TICKET_TTL && v.tries < TICKET_TRIES);
        let v = t.get_mut(&sha256_hex(ticket)).ok_or(AuthError::Expired)?;
        if try_it {
            v.tries += 1;
        }
        Ok(v.user.clone())
    }

    fn signed_in(
        &self,
        ticket: Option<&str>,
        name: &str,
        how: &'static str,
        recovery_left: Option<usize>,
    ) -> Result<SignedIn, AuthError> {
        if let Some(t) = ticket {
            self.tickets
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&sha256_hex(t));
        }
        let u = self.user(name).ok_or(AuthError::Invalid)?;
        Ok(SignedIn {
            token: self.new_session(name),
            principal: Self::principal(&u, true),
            how,
            recovery_left,
        })
    }

    /// The second step by code: the authenticator app's, or a recovery code.
    pub fn login_code(&self, ticket: &str, code: &str) -> Result<SignedIn, AuthError> {
        let name = self.ticket_user(ticket, true)?;
        begin_attempt(&self.mfa_failures, &name)?;
        let now = crate::unix_now();
        let mut s = self.secrets.write().unwrap_or_else(|e| e.into_inner());
        let u = s
            .users
            .iter_mut()
            .find(|u| u.name == name)
            .ok_or(AuthError::Invalid)?;
        let mut how = None;
        if let Some(t) = &mut u.totp
            && let Ok(key) = mfa::b64url_decode(&t.key)
            && let Some(step) = mfa::totp_match(&key, code, now, t.last)
        {
            t.last = step;
            how = Some("totp");
        } else {
            let h = mfa::recovery_hash(code);
            if let Some(i) = u
                .recovery
                .iter()
                .position(|r| eq_ct(r.as_bytes(), h.as_bytes()))
            {
                u.recovery.remove(i);
                how = Some("recovery");
            }
        }
        let how = how.ok_or(AuthError::Invalid)?;
        let left = (how == "recovery").then_some(u.recovery.len());
        drop(s);
        // The code is spent once this is saved.
        self.save().map_err(AuthError::Policy)?;
        attempt_ok(&self.mfa_failures, &name);
        self.signed_in(Some(ticket), &name, how, left)
    }

    /// Options for `navigator.credentials.get`: for a ticket's user (the second step), or for
    /// whoever has a passkey here (signing in by passkey alone: it must check who you are).
    pub fn passkey_login_options(
        &self,
        ticket: Option<&str>,
        rp: &mfa::Rp,
    ) -> Result<Value, AuthError> {
        let (user, allow) = match ticket {
            Some(t) => {
                let name = self.ticket_user(t, false)?;
                let u = self.user(&name).ok_or(AuthError::Expired)?;
                let allow: Vec<Value> = u
                    .passkeys
                    .iter()
                    .filter(|p| p.rp == rp.id)
                    .map(|p| json!({ "type": "public-key", "id": p.id }))
                    .collect();
                if allow.is_empty() {
                    return Err(AuthError::Policy(format!(
                        "none of your passkeys is for {}: they work only at the address they were added at",
                        rp.id
                    )));
                }
                (Some(name), allow)
            }
            None => (None, vec![]),
        };
        let uv = if user.is_some() {
            "preferred"
        } else {
            "required"
        };
        let challenge = self.new_challenge(Purpose::Login {
            user,
            rp: rp.id.clone(),
        });
        Ok(json!({
            "challenge": challenge, "rpId": rp.id, "timeout": WEBAUTHN_TIMEOUT_MS,
            "userVerification": uv, "allowCredentials": allow,
        }))
    }

    /// Sign in with a passkey: the second step after a ticket, or alone (then failures count
    /// against `peer`, as passwords do).
    pub fn passkey_login(
        &self,
        ticket: Option<&str>,
        a: &Assertion,
        rp: &mfa::Rp,
        peer: IpAddr,
    ) -> Result<SignedIn, AuthError> {
        let ticket_user = ticket.map(|t| self.ticket_user(t, true)).transpose()?;
        match &ticket_user {
            Some(n) => begin_attempt(&self.mfa_failures, n)?,
            None => begin_attempt(&self.failures, &peer)?,
        }
        let decode = |s: &str| mfa::b64url_decode(s).map_err(|_| AuthError::Invalid);
        let (cd, ad, sig) = (
            decode(&a.client_data_json)?,
            decode(&a.authenticator_data)?,
            decode(&a.signature)?,
        );
        let (name, pk) = {
            let s = self.secrets.read().unwrap_or_else(|e| e.into_inner());
            s.users
                .iter()
                .filter(|u| ticket_user.as_ref().is_none_or(|n| &u.name == n))
                .find_map(|u| {
                    u.passkeys
                        .iter()
                        .find(|p| p.id == a.id && p.rp == rp.id)
                        .map(|p| (u.name.clone(), p.clone()))
                })
                .ok_or(AuthError::Invalid)?
        };
        let (challenge, count) = mfa::assert(
            &decode(&pk.cose)?,
            &cd,
            &ad,
            &sig,
            rp,
            ticket_user.is_none(),
        )
        .map_err(|_| AuthError::Invalid)?;
        self.take_challenge(
            &challenge,
            &Purpose::Login {
                user: ticket_user.clone(),
                rp: rp.id.clone(),
            },
        )?;
        // A counter that doesn't go up means a copied authenticator (0 and 0: it keeps none).
        if (count != 0 || pk.count != 0) && count <= pk.count {
            return Err(AuthError::Policy(
                "this passkey's counter went backwards, so it may have been copied: sign in another way and remove it".into(),
            ));
        }
        {
            let mut s = self.secrets.write().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = s
                .users
                .iter_mut()
                .find(|u| u.name == name)
                .and_then(|u| u.passkeys.iter_mut().find(|p| p.id == pk.id))
            {
                p.count = count;
                p.used = Some(crate::unix_now());
            }
        }
        self.save().map_err(AuthError::Policy)?;
        match &ticket_user {
            Some(n) => attempt_ok(&self.mfa_failures, n),
            None => attempt_ok(&self.failures, &peer),
        }
        self.signed_in(ticket, &name, "passkey", None)
    }

    fn new_challenge(&self, purpose: Purpose) -> String {
        let c = mfa::b64url(&random_bytes(32));
        let now = Instant::now();
        let mut m = self.challenges.lock().unwrap_or_else(|e| e.into_inner());
        m.retain(|_, v| now.duration_since(v.created) < CHALLENGE_TTL);
        if m.len() >= MAX_CHALLENGES
            && let Some(k) = m
                .iter()
                .min_by_key(|(_, v)| v.created)
                .map(|(k, _)| k.clone())
        {
            m.remove(&k);
        }
        m.insert(
            c.clone(),
            Challenge {
                purpose,
                created: now,
            },
        );
        c
    }

    /// Use up a challenge given out for `purpose`.
    fn take_challenge(&self, c: &str, purpose: &Purpose) -> Result<(), AuthError> {
        let now = Instant::now();
        let mut m = self.challenges.lock().unwrap_or_else(|e| e.into_inner());
        match m.remove(c) {
            Some(v) if &v.purpose == purpose && now.duration_since(v.created) < CHALLENGE_TTL => {
                Ok(())
            }
            _ => Err(AuthError::Invalid),
        }
    }

    /// Whether anyone has a passkey for `rp_id` (the login page offers signing in with one).
    pub fn any_passkey_for(&self, rp_id: &str) -> bool {
        self.secrets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .users
            .iter()
            .any(|u| u.passkeys.iter().any(|p| p.rp == rp_id))
    }

    pub fn mfa_status(&self, name: &str) -> Option<MfaStatus> {
        let u = self.user(name)?;
        Some(MfaStatus {
            totp: u.totp.as_ref().map(|t| t.added),
            passkeys: u
                .passkeys
                .iter()
                .map(|p| PasskeyInfo {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    rp: p.rp.clone(),
                    added: p.added,
                    used: p.used,
                })
                .collect(),
            recovery_left: u.recovery.len(),
        })
    }

    /// Change a user's two-step settings; `f` returns what to answer. New recovery codes are
    /// made when the first method is added (returned), and dropped with the last.
    fn change_mfa<T>(
        &self,
        name: &str,
        f: impl FnOnce(&mut User) -> Result<T, AuthError>,
    ) -> Result<(T, Option<Vec<String>>), AuthError> {
        let mut s = self.secrets.write().unwrap_or_else(|e| e.into_inner());
        let u = s
            .users
            .iter_mut()
            .find(|u| u.name == name)
            .ok_or(AuthError::Policy(format!("no user {name}")))?;
        let had = u.has_mfa();
        let out = f(u)?;
        let mut codes = None;
        if !had && u.has_mfa() {
            let (c, h) = mfa::new_recovery_codes();
            u.recovery = h;
            codes = Some(c);
        } else if !u.has_mfa() {
            u.recovery.clear();
        }
        drop(s);
        self.save().map_err(AuthError::Policy)?;
        Ok((out, codes))
    }

    /// A new authenticator-app key for `name` (base32 and its `otpauth://` URI), kept until a code
    /// from it confirms it.
    pub fn totp_begin(&self, name: &str, issuer: &str) -> Result<(String, String), AuthError> {
        let u = self
            .user(name)
            .ok_or(AuthError::Policy(format!("no user {name}")))?;
        if u.totp.is_some() {
            return Err(AuthError::Policy(
                "an authenticator app is set up already: remove it first".into(),
            ));
        }
        let key = random_bytes(20);
        let out = (mfa::base32(&key), mfa::otpauth_uri(issuer, name, &key));
        let now = Instant::now();
        let mut e = self.enrolling.lock().unwrap_or_else(|e| e.into_inner());
        e.retain(|_, (_, t)| now.duration_since(*t) < ENROL_TTL);
        e.insert(name.into(), (key, now));
        Ok(out)
    }

    /// A code from the new key: it's kept. Returns recovery codes if it's the first method.
    pub fn totp_confirm(&self, name: &str, code: &str) -> Result<Option<Vec<String>>, AuthError> {
        let now = Instant::now();
        let key = {
            let e = self.enrolling.lock().unwrap_or_else(|e| e.into_inner());
            match e.get(name) {
                Some((k, t)) if now.duration_since(*t) < ENROL_TTL => k.clone(),
                _ => {
                    return Err(AuthError::Policy(
                        "the setup has expired: start again".into(),
                    ));
                }
            }
        };
        let step = mfa::totp_match(&key, code, crate::unix_now(), 0).ok_or_else(|| {
            AuthError::Policy(
                "that code isn't right: check that the app has the new key, and the phone's clock"
                    .into(),
            )
        })?;
        let (_, codes) = self.change_mfa(name, |u| {
            u.totp = Some(Totp {
                key: mfa::b64url(&key),
                last: step,
                added: crate::unix_now(),
            });
            Ok(())
        })?;
        self.enrolling
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(name);
        Ok(codes)
    }

    pub fn totp_remove(&self, name: &str) -> Result<(), AuthError> {
        self.change_mfa(name, |u| {
            u.totp
                .take()
                .map(|_| ())
                .ok_or(AuthError::Policy("no authenticator app is set up".into()))
        })
        .map(|_| ())
    }

    /// Options for `navigator.credentials.create`: a new passkey for `name` on this host.
    pub fn passkey_register_options(&self, name: &str, rp: &mfa::Rp) -> Result<Value, AuthError> {
        let u = self
            .user(name)
            .ok_or(AuthError::Policy(format!("no user {name}")))?;
        if u.passkeys.len() >= MAX_PASSKEYS {
            return Err(AuthError::Policy(format!(
                "at most {MAX_PASSKEYS} passkeys: remove one first"
            )));
        }
        let exclude: Vec<Value> = u
            .passkeys
            .iter()
            .filter(|p| p.rp == rp.id)
            .map(|p| json!({ "type": "public-key", "id": p.id }))
            .collect();
        let handle = mfa::b64url(&Sha256::digest(format!("pxd-user:{name}").as_bytes())[..16]);
        let challenge = self.new_challenge(Purpose::Register {
            user: name.into(),
            rp: rp.id.clone(),
        });
        let params: Vec<Value> = mfa::ALGS
            .iter()
            .map(|a| json!({ "type": "public-key", "alg": a }))
            .collect();
        Ok(json!({
            "challenge": challenge,
            "rp": { "id": rp.id, "name": rp.id },
            "user": { "id": handle, "name": name, "displayName": name },
            "pubKeyCredParams": params,
            "timeout": WEBAUTHN_TIMEOUT_MS,
            "attestation": "none",
            "excludeCredentials": exclude,
            "authenticatorSelection": { "residentKey": "preferred", "userVerification": "preferred" },
        }))
    }

    /// Keep a new passkey (`navigator.credentials.create`'s answer, base64url). Returns it, and
    /// recovery codes if it's the first method.
    pub fn passkey_register(
        &self,
        name: &str,
        label: &str,
        client_data_json: &str,
        attestation_object: &str,
        rp: &mfa::Rp,
    ) -> Result<(PasskeyInfo, Option<Vec<String>>), AuthError> {
        let decode = |s: &str| {
            mfa::b64url_decode(s).map_err(|_| AuthError::Policy("bad passkey answer".into()))
        };
        let (challenge, c) =
            mfa::register(&decode(client_data_json)?, &decode(attestation_object)?, rp)
                .map_err(AuthError::Policy)?;
        self.take_challenge(
            &challenge,
            &Purpose::Register {
                user: name.into(),
                rp: rp.id.clone(),
            },
        )
        .map_err(|_| AuthError::Policy("the passkey request has expired: try again".into()))?;
        let label = label.trim();
        if label.chars().count() > 40 || label.chars().any(char::is_control) {
            return Err(AuthError::Policy(
                "passkey names: up to 40 characters".into(),
            ));
        }
        let id = mfa::b64url(&c.id);
        let taken = self
            .secrets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .users
            .iter()
            .any(|u| u.passkeys.iter().any(|p| p.id == id));
        if taken {
            return Err(AuthError::Policy("that passkey is added already".into()));
        }
        let now = crate::unix_now();
        let pk = Passkey {
            id,
            name: if label.is_empty() { "Passkey" } else { label }.into(),
            rp: rp.id.clone(),
            cose: mfa::b64url(&c.cose),
            count: c.count,
            added: now,
            used: None,
        };
        let info = PasskeyInfo {
            id: pk.id.clone(),
            name: pk.name.clone(),
            rp: pk.rp.clone(),
            added: now,
            used: None,
        };
        let ((), codes) = self.change_mfa(name, |u| {
            if u.passkeys.len() >= MAX_PASSKEYS {
                return Err(AuthError::Policy(format!(
                    "at most {MAX_PASSKEYS} passkeys"
                )));
            }
            u.passkeys.push(pk);
            Ok(())
        })?;
        Ok((info, codes))
    }

    /// Remove a passkey; returns its name.
    pub fn passkey_remove(&self, name: &str, id: &str) -> Result<String, AuthError> {
        self.change_mfa(name, |u| {
            let i = u
                .passkeys
                .iter()
                .position(|p| p.id == id)
                .ok_or(AuthError::Policy("no such passkey".into()))?;
            Ok(u.passkeys.remove(i).name)
        })
        .map(|(n, _)| n)
    }

    /// New recovery codes, replacing the old ones.
    pub fn new_recovery_codes(&self, name: &str) -> Result<Vec<String>, AuthError> {
        self.change_mfa(name, |u| {
            if !u.has_mfa() {
                return Err(AuthError::Policy(
                    "recovery codes come with an authenticator app or a passkey: set one up first"
                        .into(),
                ));
            }
            let (c, h) = mfa::new_recovery_codes();
            u.recovery = h;
            Ok(c)
        })
        .map(|(c, _)| c)
    }

    /// Turn two-step sign-in off for `name` (an admin, or `pxd --reset-mfa`): they sign in with
    /// the password alone, and their sessions end.
    pub fn reset_mfa(&self, name: &str) -> Result<(), AuthError> {
        self.change_mfa(name, |u| {
            u.totp = None;
            u.passkeys.clear();
            Ok(())
        })?;
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, v| v.user != name);
        Ok(())
    }

    /// A user's password, with the same lock-out as logging in (no session is made).
    pub fn check_password(&self, name: &str, pw: &str, peer: IpAddr) -> Result<User, AuthError> {
        begin_attempt(&self.failures, &peer)?;
        let user = self.user(name);
        // Verify even for unknown users, so timing doesn't reveal which names exist.
        let ok = match &user {
            Some(u) => verify_password(pw, &u.hash)?,
            None => {
                static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                let d = match DUMMY.get() {
                    Some(d) => d,
                    None => {
                        let h = hash_password(&hex(&random_bytes(16)))?;
                        DUMMY.get_or_init(|| h)
                    }
                };
                verify_password(pw, d)?;
                false
            }
        };
        match (ok, user) {
            (true, Some(u)) => {
                attempt_ok(&self.failures, &peer);
                Ok(u)
            }
            _ => Err(AuthError::Invalid),
        }
    }

    pub fn logout(&self, token: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&sha256_hex(token));
    }

    pub fn session(&self, token: &str) -> Option<Principal> {
        let now = Instant::now();
        let user = {
            let mut s = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let key = sha256_hex(token);
            let sess = s.get_mut(&key)?;
            if now.duration_since(sess.seen) >= SESSION_IDLE
                || now.duration_since(sess.created) >= SESSION_MAX
            {
                s.remove(&key);
                return None;
            }
            sess.seen = now;
            sess.user.clone()
        };
        self.user(&user).map(|u| Self::principal(&u, true))
    }

    /// Whether a session is still good (not logged out, expired, or its user removed), without
    /// counting as activity: an open event stream doesn't keep a session alive.
    pub fn session_valid(&self, token: &str) -> bool {
        let now = Instant::now();
        let user = {
            let s = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            match s.get(&sha256_hex(token)) {
                Some(v)
                    if now.duration_since(v.seen) < SESSION_IDLE
                        && now.duration_since(v.created) < SESSION_MAX =>
                {
                    v.user.clone()
                }
                _ => return false,
            }
        };
        self.user(&user).is_some()
    }

    /// `Authorization: Bearer pxd_<id>_<secret>`.
    pub fn bearer(&self, token: &str) -> Option<Principal> {
        let rest = token.strip_prefix("pxd_")?;
        let (id, secret) = rest.split_once('_')?;
        let s = self.secrets.read().unwrap_or_else(|e| e.into_inner());
        let t = s.tokens.iter().find(|t| t.id == id)?;
        eq_ct(sha256_hex(secret).as_bytes(), t.hash.as_bytes()).then(|| Principal {
            name: format!("token:{}", t.name),
            role: t.role,
            outlets: t.outlets.clone(),
            cookie: false,
        })
    }

    pub fn user(&self, name: &str) -> Option<User> {
        self.secrets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .users
            .iter()
            .find(|u| u.name == name)
            .cloned()
    }

    /// Users without their secrets.
    pub fn users(&self) -> Vec<UserInfo> {
        self.secrets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .users
            .iter()
            .map(|u| UserInfo {
                name: u.name.clone(),
                role: u.role,
                outlets: u.outlets.clone(),
                mfa: u
                    .methods()
                    .into_iter()
                    .filter(|m| *m != "recovery")
                    .collect(),
            })
            .collect()
    }

    pub fn add_user(
        &self,
        name: &str,
        role: Role,
        outlets: Option<Vec<u8>>,
        pw: &str,
    ) -> Result<(), AuthError> {
        if !valid_name(name) {
            return Err(AuthError::Policy("names: 1-32 of a-z A-Z 0-9 . _ -".into()));
        }
        let hash = hash_password(pw)?;
        let mut s = self.secrets.write().unwrap_or_else(|e| e.into_inner());
        if s.users.iter().any(|u| u.name == name) {
            return Err(AuthError::Policy(format!("user {name} exists")));
        }
        s.users.push(User {
            name: name.into(),
            role,
            outlets,
            hash,
            totp: None,
            passkeys: vec![],
            recovery: vec![],
        });
        drop(s);
        self.save().map_err(AuthError::Policy)
    }

    /// Change role/outlets and/or password. The last admin can't be demoted.
    pub fn update_user(
        &self,
        name: &str,
        role: Option<Role>,
        outlets: Option<Option<Vec<u8>>>,
        pw: Option<&str>,
    ) -> Result<(), AuthError> {
        let hash = pw.map(hash_password).transpose()?;
        let mut s = self.secrets.write().unwrap_or_else(|e| e.into_inner());
        let admins = s.users.iter().filter(|u| u.role == Role::Admin).count();
        let u = s
            .users
            .iter_mut()
            .find(|u| u.name == name)
            .ok_or(AuthError::Policy(format!("no user {name}")))?;
        if let Some(r) = role {
            if u.role == Role::Admin && r != Role::Admin && admins == 1 {
                return Err(AuthError::Policy("the last admin can't be demoted".into()));
            }
            u.role = r;
        }
        if let Some(o) = outlets {
            u.outlets = o;
        }
        if let Some(h) = hash {
            u.hash = h;
        }
        drop(s);
        // Changing a password or role ends that user's sessions.
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, v| v.user != name);
        self.save().map_err(AuthError::Policy)
    }

    pub fn delete_user(&self, name: &str) -> Result<(), AuthError> {
        let mut s = self.secrets.write().unwrap_or_else(|e| e.into_inner());
        let u = s
            .users
            .iter()
            .find(|u| u.name == name)
            .ok_or(AuthError::Policy(format!("no user {name}")))?;
        if u.role == Role::Admin && s.users.iter().filter(|u| u.role == Role::Admin).count() == 1 {
            return Err(AuthError::Policy("the last admin can't be deleted".into()));
        }
        s.users.retain(|u| u.name != name);
        drop(s);
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, v| v.user != name);
        self.save().map_err(AuthError::Policy)
    }

    /// The user database as it's stored (password hashes, sign-in methods, token hashes): for a backup.
    pub fn export(&self) -> Value {
        serde_json::to_value(&*self.secrets.read().unwrap_or_else(|e| e.into_inner()))
            .unwrap_or_default()
    }

    /// Check a user database from a backup: who's in it (name and role) and how many tokens.
    pub fn check_import(v: &Value, outlets: u8) -> Result<(Vec<(String, Role)>, usize), String> {
        let s: Secrets =
            serde_json::from_value(v.clone()).map_err(|e| format!("its accounts: {e}"))?;
        for (i, u) in s.users.iter().enumerate() {
            if !valid_name(&u.name) || s.users[..i].iter().any(|x| x.name == u.name) {
                return Err(format!(
                    "its accounts: a bad or repeated user name {:?}",
                    u.name
                ));
            }
            if u.role == Role::Certificate {
                return Err(format!("its accounts: {} has a token-only role", u.name));
            }
            if u.hash.is_empty() || PasswordHash::new(&u.hash).is_err() {
                return Err(format!(
                    "its accounts: {} has no usable password hash",
                    u.name
                ));
            }
            if u.passkeys.len() > MAX_PASSKEYS {
                return Err(format!("its accounts: {} has too many passkeys", u.name));
            }
        }
        if !s.users.iter().any(|u| u.role == Role::Admin) {
            return Err("its accounts have no admin: nobody could manage the PDU".into());
        }
        for (i, t) in s.tokens.iter().enumerate() {
            if t.id.is_empty() || s.tokens[..i].iter().any(|x| x.id == t.id) {
                return Err("its accounts: a token id is missing or repeated".into());
            }
        }
        let rights = s
            .users
            .iter()
            .filter_map(|u| u.outlets.as_ref())
            .chain(s.tokens.iter().filter_map(|t| t.outlets.as_ref()));
        if rights.flatten().any(|&o| !(1..=outlets).contains(&o)) {
            return Err(format!(
                "its accounts give rights to outlets this PDU hasn't (1-{outlets})"
            ));
        }
        Ok((
            s.users.iter().map(|u| (u.name.clone(), u.role)).collect(),
            s.tokens.len(),
        ))
    }

    /// Replace the user database with a backup's (checked with `check_import` first). Everyone is
    /// signed out: sessions, second steps and sign-ins under way all end.
    pub fn replace(&self, v: &Value) -> Result<(), String> {
        if self.locked.is_some() {
            return Err("the user database is locked".into());
        }
        let s: Secrets = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
        *self.secrets.write().unwrap_or_else(|e| e.into_inner()) = s;
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.tickets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.challenges
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.enrolling
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.save()
    }

    /// A new API token; the plaintext is returned once.
    pub fn create_token(
        &self,
        name: &str,
        role: Role,
        outlets: Option<Vec<u8>>,
    ) -> Result<(Token, String), AuthError> {
        if !valid_name(name) {
            return Err(AuthError::Policy("names: 1-32 of a-z A-Z 0-9 . _ -".into()));
        }
        let id = hex(&random_bytes(4));
        let secret = hex(&random_bytes(24));
        let t = Token {
            id: id.clone(),
            name: name.into(),
            role,
            outlets,
            hash: sha256_hex(&secret),
            created: crate::unix_now(),
        };
        self.secrets
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .tokens
            .push(t.clone());
        self.save().map_err(AuthError::Policy)?;
        Ok((
            Token {
                hash: String::new(),
                ..t
            },
            format!("pxd_{id}_{secret}"),
        ))
    }

    pub fn tokens(&self) -> Vec<Token> {
        self.secrets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .tokens
            .iter()
            .map(|t| Token {
                hash: String::new(),
                ..t.clone()
            })
            .collect()
    }

    pub fn delete_token(&self, id: &str) -> Result<(), AuthError> {
        let mut s = self.secrets.write().unwrap_or_else(|e| e.into_inner());
        let before = s.tokens.len();
        s.tokens.retain(|t| t.id != id);
        if s.tokens.len() == before {
            return Err(AuthError::Policy(format!("no token {id}")));
        }
        drop(s);
        self.save().map_err(AuthError::Policy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> IpAddr {
        "192.0.2.1".parse().unwrap()
    }

    #[test]
    fn setup_login_session_logout() {
        let a = Auth::load(None).unwrap();
        assert!(a.needs_setup());
        assert!(a.setup("admin", "short").is_err(), "password policy");
        let (tok, p) = a.setup("admin", "correct horse").unwrap();
        assert!(p.is_admin() && !a.needs_setup());
        assert!(a.setup("other", "correct horse").is_err(), "only once");
        assert_eq!(a.session(&tok).unwrap().name, "admin");
        assert_eq!(
            a.login("admin", "wrong password", peer()).unwrap_err(),
            AuthError::Invalid
        );
        let LoginStep::Done(tok2, _) = a.login("admin", "correct horse", peer()).unwrap() else {
            panic!("no second step set up")
        };
        a.logout(&tok2);
        assert!(a.session(&tok2).is_none() && a.session(&tok).is_some());
        assert!(
            !serde_json::to_string(&a.users())
                .unwrap()
                .contains("argon2"),
            "no hashes out"
        );
    }

    #[test]
    fn parallel_attempts_cannot_pass_the_lockout() {
        let a = std::sync::Arc::new(Auth::load(None).unwrap());
        a.setup("admin", "correct horse").unwrap();
        let results: Vec<AuthError> = (0..12)
            .map(|_| {
                let a = a.clone();
                std::thread::spawn(move || a.login("admin", "wrong password", peer()).unwrap_err())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect();
        let checked = results.iter().filter(|e| **e == AuthError::Invalid).count();
        assert_eq!(checked, FREE_FAILURES as usize, "{results:?}");
        assert!(
            results
                .iter()
                .all(|e| matches!(e, AuthError::Invalid | AuthError::Locked(_)))
        );
    }

    #[test]
    fn checking_a_password_makes_no_session() {
        let a = Auth::load(None).unwrap();
        a.setup("admin", "correct horse").unwrap();
        let before = a.sessions.lock().unwrap().len();
        assert!(a.check_password("admin", "correct horse", peer()).is_ok());
        assert_eq!(a.sessions.lock().unwrap().len(), before);
        assert!(a.setup("again", "correct horse").is_err());
    }

    #[test]
    fn lockout_after_failures() {
        let a = Auth::load(None).unwrap();
        a.setup("admin", "correct horse").unwrap();
        for _ in 0..FREE_FAILURES {
            assert_eq!(
                a.login("admin", "nope nope", peer()).unwrap_err(),
                AuthError::Invalid
            );
        }
        assert!(
            matches!(
                a.login("admin", "correct horse", peer()),
                Err(AuthError::Locked(_))
            ),
            "locked even with the right password"
        );
        assert!(
            a.login("admin", "correct horse", "192.0.2.2".parse().unwrap())
                .is_ok(),
            "per address"
        );
    }

    fn second_step(a: &Auth) -> (String, Vec<&'static str>) {
        match a.login("admin", "correct horse", peer()).unwrap() {
            LoginStep::SecondStep { ticket, methods } => (ticket, methods),
            LoginStep::Done(..) => panic!("no second step"),
        }
    }

    #[test]
    fn authenticator_app_and_recovery_codes() {
        let a = Auth::load(None).unwrap();
        a.setup("admin", "correct horse").unwrap();
        let (secret, uri) = a.totp_begin("admin", "desk").unwrap();
        assert!(uri.starts_with("otpauth://totp/desk:admin?secret=") && uri.contains(&secret));
        let key = a.enrolling.lock().unwrap()["admin"].0.clone();
        let code = |t: u64| format!("{:06}", mfa::hotp(&key, t / mfa::STEP));
        let now = crate::unix_now();
        assert!(a.totp_confirm("admin", "000000").is_err() || code(now) == "000000");
        let codes = a
            .totp_confirm("admin", &code(now))
            .unwrap()
            .expect("recovery codes");
        assert_eq!(codes.len(), mfa::RECOVERY_CODES);
        assert!(a.totp_begin("admin", "desk").is_err(), "one app");
        assert_eq!(a.users()[0].mfa, ["totp"]);

        // The password alone gives a ticket, not a session.
        let (t, methods) = second_step(&a);
        assert_eq!(methods, ["totp", "recovery"]);
        assert_eq!(
            a.login_code(&t, &code(now)).unwrap_err(),
            AuthError::Invalid,
            "the confirming code is spent"
        );
        let next = code(now + mfa::STEP);
        let ok = a.login_code(&t, &next).unwrap();
        assert_eq!((ok.how, ok.principal.name.as_str()), ("totp", "admin"));
        assert!(a.session(&ok.token).is_some());
        assert_eq!(
            a.login_code(&t, &next).unwrap_err(),
            AuthError::Expired,
            "one use"
        );
        let (t, _) = second_step(&a);
        assert_eq!(
            a.login_code(&t, &next).unwrap_err(),
            AuthError::Invalid,
            "replay"
        );

        // A recovery code works once, written any way.
        let ok = a
            .login_code(&t, &codes[3].to_uppercase().replace('-', " "))
            .unwrap();
        assert_eq!((ok.how, ok.recovery_left), ("recovery", Some(9)));
        let (t, _) = second_step(&a);
        assert_eq!(a.login_code(&t, &codes[3]).unwrap_err(), AuthError::Invalid);

        // Five tries per ticket; wrong codes lock the user's second step out.
        for _ in 0..4 {
            assert_eq!(a.login_code(&t, "12345x").unwrap_err(), AuthError::Invalid);
        }
        assert_eq!(a.login_code(&t, &codes[0]).unwrap_err(), AuthError::Expired);
        let (t, _) = second_step(&a);
        assert!(matches!(
            a.login_code(&t, &codes[0]).unwrap_err(),
            AuthError::Locked(_)
        ));

        // New codes replace the old; removing the last method drops them.
        let fresh = a.new_recovery_codes("admin").unwrap();
        assert_ne!(fresh[0], codes[0]);
        a.totp_remove("admin").unwrap();
        assert!(a.user("admin").unwrap().recovery.is_empty());
        assert!(matches!(
            a.login("admin", "correct horse", "192.0.2.9".parse().unwrap()),
            Ok(LoginStep::Done(..))
        ));
    }

    #[test]
    fn passkeys_second_step_and_alone() {
        use crate::mfa::tests::{TestKey, rp};
        let a = Auth::load(None).unwrap();
        a.setup("admin", "correct horse").unwrap();
        let k = TestKey::new();
        let rp = rp();
        let opts = a.passkey_register_options("admin", &rp).unwrap();
        let ch = opts["challenge"].as_str().unwrap();
        let (cd, att) = k.create(ch, &rp);
        let (info, codes) = a
            .passkey_register(
                "admin",
                "YubiKey",
                &mfa::b64url(&cd),
                &mfa::b64url(&att),
                &rp,
            )
            .unwrap();
        assert!(codes.is_some() && info.name == "YubiKey" && info.rp == "pdu.example");
        let (cd2, att2) = k.create(ch, &rp);
        assert!(
            a.passkey_register("admin", "", &mfa::b64url(&cd2), &mfa::b64url(&att2), &rp)
                .is_err(),
            "a challenge works once"
        );
        let answer = |ch: &str, flags: u8, count: u32| {
            let (cd, ad, sig) = k.get(ch, &rp, flags, count);
            Assertion {
                id: mfa::b64url(&k.id),
                client_data_json: mfa::b64url(&cd),
                authenticator_data: mfa::b64url(&ad),
                signature: mfa::b64url(&sig),
            }
        };

        // As the second step.
        let (t, methods) = second_step(&a);
        assert_eq!(methods, ["passkey", "recovery"]);
        let o = a.passkey_login_options(Some(&t), &rp).unwrap();
        assert_eq!(o["allowCredentials"][0]["id"], mfa::b64url(&k.id));
        let ch = o["challenge"].as_str().unwrap().to_string();
        let ok = a
            .passkey_login(Some(&t), &answer(&ch, 0x01, 1), &rp, peer())
            .unwrap();
        assert_eq!(ok.how, "passkey");
        assert!(a.mfa_status("admin").unwrap().passkeys[0].used.is_some());

        // Alone: it must check who you are, and its counter must go up.
        let o = a.passkey_login_options(None, &rp).unwrap();
        assert_eq!(o["userVerification"], "required");
        let ch = o["challenge"].as_str().unwrap().to_string();
        assert!(
            a.passkey_login(None, &answer(&ch, 0x01, 2), &rp, peer())
                .is_err(),
            "no UV"
        );
        let o = a.passkey_login_options(None, &rp).unwrap();
        let ch = o["challenge"].as_str().unwrap().to_string();
        assert!(matches!(
            a.passkey_login(None, &answer(&ch, 0x05, 1), &rp, peer()),
            Err(AuthError::Policy(m)) if m.contains("copied")
        ));
        let o = a.passkey_login_options(None, &rp).unwrap();
        let ch = o["challenge"].as_str().unwrap().to_string();
        let ok = a
            .passkey_login(None, &answer(&ch, 0x05, 3), &rp, peer())
            .unwrap();
        assert_eq!(ok.principal.name, "admin");
        assert!(
            a.passkey_login(None, &answer(&ch, 0x05, 4), &rp, peer())
                .is_err(),
            "the challenge is spent"
        );

        // Another host: the passkey isn't offered or accepted there.
        let other = mfa::Rp {
            id: "pdu.other".into(),
            origin: "https://pdu.other".into(),
        };
        assert!(!a.any_passkey_for("pdu.other") && a.any_passkey_for("pdu.example"));
        let (t, _) = second_step(&a);
        assert!(a.passkey_login_options(Some(&t), &other).is_err());

        // An admin's reset: password alone again, sessions ended.
        a.reset_mfa("admin").unwrap();
        assert!(a.session(&ok.token).is_none());
        let s = a.mfa_status("admin").unwrap();
        assert!(s.totp.is_none() && s.passkeys.is_empty() && s.recovery_left == 0);
    }

    #[test]
    fn tokens_and_permissions() {
        let a = Auth::load(None).unwrap();
        a.setup("admin", "correct horse").unwrap();
        let (t, secret) = a
            .create_token("homeassistant", Role::Operator, Some(vec![4, 5]))
            .unwrap();
        assert!(t.hash.is_empty());
        let p = a.bearer(&secret).unwrap();
        assert!(!p.cookie && p.can_switch(4) && !p.can_switch(1) && !p.is_admin());
        assert!(a.bearer(&secret.replace(&t.id, "00000000")).is_none());
        assert!(
            a.bearer(&format!("{}x", &secret[..secret.len() - 1]))
                .is_none()
        );
        a.delete_token(&t.id).unwrap();
        assert!(a.bearer(&secret).is_none());
    }

    #[test]
    fn last_admin_is_protected() {
        let a = Auth::load(None).unwrap();
        a.setup("admin", "correct horse").unwrap();
        assert!(a.delete_user("admin").is_err());
        assert!(
            a.update_user("admin", Some(Role::Viewer), None, None)
                .is_err()
        );
        a.add_user("viewer", Role::Viewer, None, "password123")
            .unwrap();
        assert!(
            a.add_user("viewer", Role::Viewer, None, "password123")
                .is_err()
        );
        assert!(
            a.add_user("bad name!", Role::Viewer, None, "password123")
                .is_err()
        );
        let v = a.user("viewer").unwrap();
        assert!(!Auth::principal(&v, true).can_switch(1));
    }
}

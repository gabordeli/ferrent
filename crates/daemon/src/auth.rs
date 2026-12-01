//! Users, roles and bearer-token authentication.
//!
//! The daemon owns the user list: the config declares users with a role, a
//! token (kept as a SHA-256 hash) and an optional argon2 password hash. The
//! token file's token is always an `admin`, so an install without an `[auth]`
//! section keeps working with nothing but the file it already has.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tonic::{Status, metadata::MetadataMap};

/// What an authenticated caller may do.
///
/// The ordering is the permission lattice (`Admin >= Operator >= Viewer`), so a
/// handler asks for the lowest role it needs and everything above it passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Operator,
    Admin,
}

impl Role {
    /// Every role, weakest first (the config validates against this list).
    pub const ALL: [Role; 3] = [Role::Viewer, Role::Operator, Role::Admin];

    /// The spelling the config and the CLI use.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Operator => "operator",
            Role::Admin => "admin",
        }
    }

    /// Whether this role may perform what `needed` guards.
    #[must_use]
    pub fn permits(self, needed: Role) -> bool {
        self >= needed
    }
}

impl fmt::Display for Role {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl std::str::FromStr for Role {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.trim() {
            "viewer" => Ok(Role::Viewer),
            "operator" => Ok(Role::Operator),
            "admin" => Ok(Role::Admin),
            other => Err(format!(
                "unknown role {other:?}; expected one of viewer, operator, admin"
            )),
        }
    }
}

/// A caller the daemon authenticated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Actor {
    pub name: String,
    pub role: Role,
}

impl Actor {
    #[must_use]
    pub fn new(name: impl Into<String>, role: Role) -> Self {
        Self {
            name: name.into(),
            role,
        }
    }
}

/// One configured user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: String,
    pub role: Role,
    /// Lower-case hex SHA-256 of the bearer token; empty means "no token".
    pub token_sha256: String,
    /// argon2id PHC string; empty means "no password login".
    pub password_hash: String,
}

impl User {
    /// A user whose bearer token is `token`.
    #[must_use]
    pub fn with_token(name: impl Into<String>, role: Role, token: &str) -> Self {
        Self {
            name: name.into(),
            role,
            token_sha256: hash_token(token),
            password_hash: String::new(),
        }
    }

    /// Checks `password` against the stored argon2 hash.
    #[must_use]
    pub fn verify_password(&self, password: &str) -> bool {
        if self.password_hash.is_empty() {
            return false;
        }
        let Ok(hash) = argon2::PasswordHash::new(&self.password_hash) else {
            return false;
        };
        use argon2::PasswordVerifier as _;
        argon2::Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .is_ok()
    }
}

/// A password login that is live until `expires`.
struct Session {
    actor: Actor,
    expires: Instant,
}

/// The users and the token lookup they feed.
#[derive(Debug, Default)]
struct Directory {
    users: Vec<User>,
    /// Token hash → actor. The hash is the key, so a leaked config file never
    /// holds a usable token.
    tokens: BTreeMap<String, Actor>,
}

impl Directory {
    fn build(users: Vec<User>, legacy_hash: &str) -> Self {
        let mut tokens = BTreeMap::new();
        tokens.insert(legacy_hash.to_owned(), Actor::new("admin", Role::Admin));
        for user in &users {
            if !user.token_sha256.is_empty() {
                tokens.insert(
                    user.token_sha256.clone(),
                    Actor::new(user.name.clone(), user.role),
                );
            }
        }
        Self { users, tokens }
    }
}

/// Token and session authentication for the RPC surface.
pub struct Auth {
    directory: RwLock<Directory>,
    sessions: Mutex<BTreeMap<String, Session>>,
    /// The token file's token, kept so a user reload keeps working.
    legacy_hash: String,
}

impl Auth {
    /// An install with only the token file: that token is the admin.
    #[must_use]
    pub fn new(token: impl Into<String>) -> Self {
        let legacy_hash = hash_token(&token.into());
        Self {
            directory: RwLock::new(Directory::build(Vec::new(), &legacy_hash)),
            sessions: Mutex::new(BTreeMap::new()),
            legacy_hash,
        }
    }

    /// Replaces the user list; live sessions keep their role until they expire.
    pub fn replace_users(&self, users: Vec<User>) {
        let directory = Directory::build(users, &self.legacy_hash);
        *self
            .directory
            .write()
            .expect("auth directory mutex poisoned") = directory;
    }

    /// A snapshot of the configured users, for the admin RPCs.
    #[must_use]
    pub fn users(&self) -> Vec<User> {
        self.directory
            .read()
            .expect("auth directory mutex poisoned")
            .users
            .clone()
    }

    /// Validates the `authorization: Bearer <token>` metadata.
    pub fn check(&self, metadata: &MetadataMap) -> Result<Actor, Status> {
        let provided = metadata
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let token = provided.strip_prefix("Bearer ").unwrap_or_default();
        self.principal(token)
            .ok_or_else(|| Status::unauthenticated("missing or invalid bearer token"))
    }

    /// Like [`check`](Self::check), but also requires `needed`.
    pub fn require(&self, metadata: &MetadataMap, needed: Role) -> Result<Actor, Status> {
        let actor = self.check(metadata)?;
        if actor.role.permits(needed) {
            Ok(actor)
        } else {
            Err(Status::permission_denied(format!(
                "{} is a {} and this needs {}",
                actor.name, actor.role, needed
            )))
        }
    }

    /// The gate every mutating handler uses: an operator or higher.
    pub fn check_write(&self, metadata: &MetadataMap) -> Result<Actor, Status> {
        self.require(metadata, Role::Operator)
    }

    /// Checks a user name and password, and issues a session token.
    ///
    /// The unknown-user path still runs argon2 against a dummy hash, so the
    /// reply time does not tell the two failures apart.
    pub fn login(
        &self,
        name: &str,
        password: &str,
        ttl: Duration,
    ) -> Result<(String, Actor), Status> {
        let user = self
            .directory
            .read()
            .expect("auth directory mutex poisoned")
            .users
            .iter()
            .find(|user| user.name == name)
            .cloned();
        let Some(user) = user else {
            let _ = User {
                name: String::new(),
                role: Role::Viewer,
                token_sha256: String::new(),
                password_hash: dummy_hash().to_owned(),
            }
            .verify_password(password);
            return Err(Status::unauthenticated("unknown user or password"));
        };
        if !user.verify_password(password) {
            return Err(Status::unauthenticated("unknown user or password"));
        }
        let token = random_token();
        let actor = Actor::new(user.name, user.role);
        self.sessions
            .lock()
            .expect("auth session mutex poisoned")
            .insert(
                hash_token(&token),
                Session {
                    actor: actor.clone(),
                    expires: Instant::now() + ttl,
                },
            );
        Ok((token, actor))
    }

    /// Drops a session token; unknown tokens are ignored.
    pub fn logout(&self, token: &str) {
        self.sessions
            .lock()
            .expect("auth session mutex poisoned")
            .remove(&hash_token(token));
    }

    /// Number of live sessions (the web status shows it).
    #[must_use]
    pub fn session_count(&self) -> usize {
        let now = Instant::now();
        let mut sessions = self.sessions.lock().expect("auth session mutex poisoned");
        sessions.retain(|_, session| session.expires > now);
        sessions.len()
    }

    fn principal(&self, token: &str) -> Option<Actor> {
        if token.is_empty() {
            return None;
        }
        let hash = hash_token(token);
        {
            let mut sessions = self.sessions.lock().expect("auth session mutex poisoned");
            match sessions.get(&hash) {
                Some(session) if session.expires > Instant::now() => {
                    return Some(session.actor.clone());
                }
                Some(_) => {
                    sessions.remove(&hash);
                }
                None => {}
            }
        }
        self.directory
            .read()
            .expect("auth directory mutex poisoned")
            .tokens
            .get(&hash)
            .cloned()
    }
}

/// A once-computed argon2 hash for the unknown-user login path.
fn dummy_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| hash_password("ferrent-dummy-password").expect("argon2 hash"))
}

/// Lower-case hex SHA-256 of a token.
///
/// A plain hash is enough because tokens are 32 random bytes; the hash only
/// keeps the usable secret out of the config file.
#[must_use]
pub fn hash_token(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A 32-byte random token, hex encoded.
#[must_use]
pub fn random_token() -> String {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).expect("system randomness");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Hashes a password with argon2id for the config file.
pub fn hash_password(password: &str) -> Result<String, String> {
    use argon2::password_hash::{PasswordHasher, SaltString};
    let mut salt = [0_u8; 16];
    getrandom::fill(&mut salt).map_err(|error| format!("cannot read randomness: {error}"))?;
    let salt =
        SaltString::encode_b64(&salt).map_err(|error| format!("cannot encode salt: {error}"))?;
    argon2::Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| format!("cannot hash the password: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tonic::metadata::MetadataValue;

    fn metadata(token: &str) -> MetadataMap {
        let mut map = MetadataMap::new();
        map.insert(
            "authorization",
            MetadataValue::try_from(format!("Bearer {token}")).expect("header"),
        );
        map
    }

    #[test]
    fn the_token_file_token_is_an_admin() {
        let auth = Auth::new("secret");
        let actor = auth.check(&metadata("secret")).expect("admin");
        assert_eq!(actor.name, "admin");
        assert_eq!(actor.role, Role::Admin);
        assert!(auth.check(&metadata("wrong")).is_err());
        assert!(auth.check(&MetadataMap::new()).is_err());
    }

    #[test]
    fn roles_are_ordered() {
        assert!(Role::Admin.permits(Role::Viewer));
        assert!(Role::Operator.permits(Role::Viewer));
        assert!(!Role::Viewer.permits(Role::Operator));
        assert_eq!("admin".parse::<Role>(), Ok(Role::Admin));
        assert!("root".parse::<Role>().is_err());
    }

    #[test]
    fn a_viewer_cannot_write_and_an_operator_cannot_administer() {
        let auth = Auth::new("root-token");
        auth.replace_users(vec![User::with_token(
            "phone",
            Role::Viewer,
            "viewer-token",
        )]);
        assert!(
            auth.require(&metadata("viewer-token"), Role::Viewer)
                .is_ok()
        );
        let denied = auth
            .require(&metadata("viewer-token"), Role::Operator)
            .expect_err("viewer is read-only");
        assert_eq!(denied.code(), tonic::Code::PermissionDenied);
        assert!(auth.users().iter().any(|user| user.name == "phone"));
        // The token file's token stays the admin, users or not.
        assert!(auth.require(&metadata("root-token"), Role::Admin).is_ok());
    }

    #[test]
    fn a_password_login_issues_a_session_that_expires() {
        let auth = Auth::new("root-token");
        let hash = hash_password("hunter2").expect("hash");
        auth.replace_users(vec![User {
            name: "gabor".to_owned(),
            role: Role::Operator,
            token_sha256: String::new(),
            password_hash: hash,
        }]);
        let (token, actor) = auth
            .login("gabor", "hunter2", Duration::from_secs(60))
            .expect("login");
        assert_eq!(actor.role, Role::Operator);
        assert_eq!(
            auth.check(&metadata(&token)).expect("session").name,
            "gabor"
        );
        assert_eq!(auth.session_count(), 1);
        assert!(
            auth.login("gabor", "wrong", Duration::from_secs(60))
                .is_err()
        );
        assert!(
            auth.login("nobody", "hunter2", Duration::from_secs(60))
                .is_err()
        );
        auth.logout(&token);
        assert!(auth.check(&metadata(&token)).is_err());
        assert_eq!(auth.session_count(), 0);
    }

    #[test]
    fn a_user_without_a_password_cannot_log_in() {
        let auth = Auth::new("root-token");
        auth.replace_users(vec![User::with_token("phone", Role::Viewer, "phone-token")]);
        assert!(
            auth.login("phone", "", Duration::from_secs(60)).is_err(),
            "empty hash must not accept an empty password"
        );
    }

    #[test]
    fn tokens_are_random_and_hash_to_a_stable_value() {
        assert_ne!(random_token(), random_token());
        assert_eq!(hash_token("abc"), hash_token("abc"));
        assert_eq!(hash_token("abc").len(), 64);
    }
}

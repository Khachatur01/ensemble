//! People in the hub's core: each account's profile (display name and what
//! they do) and its links to outside accounts (Telegram, Google, Microsoft,
//! GitHub, email, …).
//!
//! Every person is an account in [`crate::users`], signing in with the hub's
//! own name and password. An outside account `(platform, external_id)` belongs
//! to at most one person on the hub. A link is either **verified** (proved by
//! a single-use challenge through a connector, or confirmed by the person or
//! an admin) or **suggested** (unverified until confirmed). Only verified links
//! are trusted for inbound connector commands and outbound notices.

use crate::accounts::HubContext;
use crate::users::Status as UserStatus;
use ensemble_core::time::utc;
use ensemble_ops::{Access, Caller, Code, Error, Field, Kind, Operation, Spec, operation};
use ensemble_store::{self as store, Value as Sql};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long a single-use account linking code stays valid.
pub const LINK_CODE_MINUTES: u64 = 15;

/// Common outside platforms offered as suggestions in UI forms.
pub const KNOWN_PLATFORMS: &[&str] = &[
    "telegram",
    "google",
    "microsoft",
    "github",
    "gitlab",
    "email",
    "tracker",
];

/// Whether a link to an outside account has been proved or is only a suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IdentityStatus {
    Verified,
    Suggested,
}

impl IdentityStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            IdentityStatus::Verified => "verified",
            IdentityStatus::Suggested => "suggested",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "suggested" => IdentityStatus::Suggested,
            _ => IdentityStatus::Verified,
        }
    }
}

/// Optional profile details kept for an account in the hub's core.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub display_name: Option<String>,
    pub about: Option<String>,
}

/// One link between a hub account and an outside platform account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub platform: String,
    pub external_id: String,
    pub user: String,
    pub handle: Option<String>,
    pub status: IdentityStatus,
    pub verified_at: Option<String>,
    pub verified_by: Option<String>,
    pub created_at: String,
}

/// A newly generated single-use linking code (shown once; only its SHA-256 is kept).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeIssued {
    pub code: String,
    pub platform: String,
    pub connector: Option<String>,
    pub expires: String,
}

/// Errors from [`People`] operations, mapped cleanly to [`ensemble_ops::Error`].
#[derive(Debug)]
pub enum PeopleError {
    NotFound(String),
    Conflict(String),
    Invalid(String),
    Unauthorized(String),
    Io(String),
}

impl fmt::Display for PeopleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PeopleError::NotFound(m)
            | PeopleError::Conflict(m)
            | PeopleError::Invalid(m)
            | PeopleError::Unauthorized(m)
            | PeopleError::Io(m) => f.write_str(m),
        }
    }
}

impl From<PeopleError> for Error {
    fn from(e: PeopleError) -> Error {
        let code = match e {
            PeopleError::NotFound(_) => Code::NotFound,
            PeopleError::Conflict(_) => Code::Conflict,
            PeopleError::Invalid(_) => Code::Invalid,
            PeopleError::Unauthorized(_) => Code::Unauthorized,
            PeopleError::Io(_) => Code::Failed,
        };
        Error::new(code, e.to_string())
    }
}

/// Access to the hub core's `people_*` tables in `<hub>/core/database.db`.
#[derive(Debug, Clone)]
pub struct People {
    core_dir: PathBuf,
}

impl People {
    pub fn new(core_dir: &Path) -> Self {
        People {
            core_dir: core_dir.to_path_buf(),
        }
    }

    /// Profile for `user`, defaulting to empty fields when none was set.
    pub fn profile(&self, user: &str) -> Result<Profile, PeopleError> {
        let user = user.to_string();
        let rows = crate::kept::core(&self.core_dir, async |c| {
            store::rows(
                c,
                "SELECT display_name, about FROM people_profiles WHERE user = ?1",
                vec![Sql::Text(user)],
            )
            .await
        })
        .map_err(PeopleError::Io)?;
        Ok(match rows.first() {
            Some(r) => Profile {
                display_name: store::text(&r[0]),
                about: store::text(&r[1]),
            },
            None => Profile::default(),
        })
    }

    /// Every saved profile, keyed by account name.
    pub fn all_profiles(&self) -> Result<BTreeMap<String, Profile>, PeopleError> {
        let rows = crate::kept::core(&self.core_dir, async |c| {
            store::rows(
                c,
                "SELECT user, display_name, about FROM people_profiles",
                vec![],
            )
            .await
        })
        .map_err(PeopleError::Io)?;
        let mut out = BTreeMap::new();
        for r in rows {
            let Some(user) = store::text(&r[0]) else {
                continue;
            };
            out.insert(
                user,
                Profile {
                    display_name: store::text(&r[1]),
                    about: store::text(&r[2]),
                },
            );
        }
        Ok(out)
    }

    /// Set `display_name` and/or `about` for `user`. `Some("")` clears a field;
    /// `None` keeps its existing value.
    pub fn set_profile(
        &self,
        user: &str,
        display_name: Option<&str>,
        about: Option<&str>,
    ) -> Result<Profile, PeopleError> {
        let mut current = self.profile(user)?;
        if let Some(dn) = display_name {
            let dn = dn.trim();
            if dn.chars().count() > 120 {
                return Err(PeopleError::Invalid(
                    "display_name must be at most 120 characters".into(),
                ));
            }
            current.display_name = (!dn.is_empty()).then(|| dn.to_string());
        }
        if let Some(ab) = about {
            let ab = ab.trim();
            if ab.chars().count() > 1000 {
                return Err(PeopleError::Invalid(
                    "about must be at most 1000 characters".into(),
                ));
            }
            current.about = (!ab.is_empty()).then(|| ab.to_string());
        }
        let u = user.to_string();
        let dn = current
            .display_name
            .as_deref()
            .map_or(Sql::Null, |s| Sql::Text(s.to_string()));
        let ab = current
            .about
            .as_deref()
            .map_or(Sql::Null, |s| Sql::Text(s.to_string()));
        crate::kept::core(&self.core_dir, async |c| {
            if current.display_name.is_none() && current.about.is_none() {
                store::transaction(
                    c,
                    vec![("DELETE FROM people_profiles WHERE user = ?1", vec![Sql::Text(u)])],
                )
                .await
            } else {
                store::transaction(
                    c,
                    vec![(
                        "INSERT INTO people_profiles (user, display_name, about) VALUES (?1, ?2, ?3)
                         ON CONFLICT(user) DO UPDATE SET display_name = excluded.display_name, about = excluded.about",
                        vec![Sql::Text(u), dn, ab],
                    )],
                )
                .await
            }
        })
        .map_err(PeopleError::Io)?;
        Ok(current)
    }

    /// All external identities linked to `user` (verified and suggested).
    pub fn identities(&self, user: &str) -> Result<Vec<Identity>, PeopleError> {
        let u = user.to_string();
        let rows = crate::kept::core(&self.core_dir, async |c| {
            store::rows(
                c,
                "SELECT platform, external_id, user, handle, status, verified_at, verified_by, created_at
                 FROM people_identities WHERE user = ?1 ORDER BY platform, external_id",
                vec![Sql::Text(u)],
            )
            .await
        })
        .map_err(PeopleError::Io)?;
        Ok(rows.iter().filter_map(|r| row_to_identity(r)).collect())
    }

    /// Only verified external identities linked to `user`.
    pub fn verified_identities(&self, user: &str) -> Result<Vec<Identity>, PeopleError> {
        Ok(self
            .identities(user)?
            .into_iter()
            .filter(|i| i.status == IdentityStatus::Verified)
            .collect())
    }

    /// Every identity in the database, grouped by user.
    pub fn all_identities(&self) -> Result<BTreeMap<String, Vec<Identity>>, PeopleError> {
        let rows = crate::kept::core(&self.core_dir, async |c| {
            store::rows(
                c,
                "SELECT platform, external_id, user, handle, status, verified_at, verified_by, created_at
                 FROM people_identities ORDER BY platform, external_id",
                vec![],
            )
            .await
        })
        .map_err(PeopleError::Io)?;
        let mut out: BTreeMap<String, Vec<Identity>> = BTreeMap::new();
        for id in rows.iter().filter_map(|r| row_to_identity(r)) {
            out.entry(id.user.clone()).or_default().push(id);
        }
        Ok(out)
    }

    /// Look up the hub account that holds a **verified** link to `(platform, external_id)`.
    pub fn find_verified(
        &self,
        platform: &str,
        external_id: &str,
    ) -> Result<Option<Identity>, PeopleError> {
        let Some(id) = self.find_any(platform, external_id)? else {
            return Ok(None);
        };
        Ok((id.status == IdentityStatus::Verified).then_some(id))
    }

    /// Look up any identity (verified or suggested) for `(platform, external_id)`.
    pub fn find_any(
        &self,
        platform: &str,
        external_id: &str,
    ) -> Result<Option<Identity>, PeopleError> {
        let platform = normalize_platform(platform)?;
        let external_id = normalize_external_id(&platform, external_id)?;
        let rows = crate::kept::core(&self.core_dir, async |c| {
            store::rows(
                c,
                "SELECT platform, external_id, user, handle, status, verified_at, verified_by, created_at
                 FROM people_identities WHERE platform = ?1 AND external_id = ?2",
                vec![Sql::Text(platform), Sql::Text(external_id)],
            )
            .await
        })
        .map_err(PeopleError::Io)?;
        Ok(rows.first().and_then(|r| row_to_identity(r)))
    }

    /// Add or update an identity for `user`. Fails with `Conflict` if
    /// `(platform, external_id)` is already linked to another user.
    pub fn add_identity(
        &self,
        user: &str,
        platform: &str,
        external_id: &str,
        handle: Option<&str>,
        status: IdentityStatus,
        by: &str,
    ) -> Result<Identity, PeopleError> {
        let platform = normalize_platform(platform)?;
        let external_id = normalize_external_id(&platform, external_id)?;
        let handle = normalize_handle(handle)?;
        if let Some(existing) = self.find_any(&platform, &external_id)?
            && existing.user != user
        {
            return Err(PeopleError::Conflict(format!(
                "{platform}:{external_id} is already linked to {}",
                existing.user
            )));
        }
        let now = utc(SystemTime::now());
        let (verified_at, verified_by) = match status {
            IdentityStatus::Verified => (Some(now.clone()), Some(by.to_string())),
            IdentityStatus::Suggested => (None, None),
        };
        let identity = Identity {
            platform: platform.clone(),
            external_id: external_id.clone(),
            user: user.to_string(),
            handle: handle.clone(),
            status,
            verified_at: verified_at.clone(),
            verified_by: verified_by.clone(),
            created_at: now.clone(),
        };
        crate::kept::core(&self.core_dir, async |c| {
            store::transaction(
                c,
                vec![(
                    "INSERT INTO people_identities
                        (platform, external_id, user, handle, status, verified_at, verified_by, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(platform, external_id) DO UPDATE SET
                        handle = COALESCE(excluded.handle, people_identities.handle),
                        status = excluded.status,
                        verified_at = excluded.verified_at,
                        verified_by = excluded.verified_by",
                    vec![
                        Sql::Text(platform),
                        Sql::Text(external_id),
                        Sql::Text(user.to_string()),
                        opt_sql(handle),
                        Sql::Text(status.as_str().to_string()),
                        opt_sql(verified_at),
                        opt_sql(verified_by),
                        Sql::Text(now),
                    ],
                )],
            )
            .await
        })
        .map_err(PeopleError::Io)?;
        Ok(identity)
    }

    /// Record an unverified suggestion for `user`. Never overwrites a verified
    /// identity and never steals an identity already linked to another user.
    pub fn suggest_identity(
        &self,
        user: &str,
        platform: &str,
        external_id: &str,
        handle: Option<&str>,
    ) -> Result<Identity, PeopleError> {
        let platform = normalize_platform(platform)?;
        let external_id = normalize_external_id(&platform, external_id)?;
        if let Some(existing) = self.find_any(&platform, &external_id)? {
            if existing.user != user {
                return Err(PeopleError::Conflict(format!(
                    "{platform}:{external_id} is already linked to {}",
                    existing.user
                )));
            }
            if existing.status == IdentityStatus::Verified {
                return Ok(existing);
            }
        }
        self.add_identity(
            user,
            &platform,
            &external_id,
            handle,
            IdentityStatus::Suggested,
            "suggested",
        )
    }

    /// Confirm a `suggested` identity belonging to `user`, marking it `verified`.
    pub fn confirm_identity(
        &self,
        user: &str,
        platform: &str,
        external_id: &str,
        by: &str,
    ) -> Result<Identity, PeopleError> {
        let platform = normalize_platform(platform)?;
        let external_id = normalize_external_id(&platform, external_id)?;
        let Some(existing) = self.find_any(&platform, &external_id)? else {
            return Err(PeopleError::NotFound(format!(
                "no linked identity {platform}:{external_id}"
            )));
        };
        if existing.user != user {
            return Err(PeopleError::NotFound(format!(
                "{user} has no linked identity {platform}:{external_id}"
            )));
        }
        if existing.status == IdentityStatus::Verified {
            return Ok(existing);
        }
        self.add_identity(
            user,
            &platform,
            &external_id,
            existing.handle.as_deref(),
            IdentityStatus::Verified,
            by,
        )
    }

    /// Remove a linked identity from `user`.
    pub fn remove_identity(
        &self,
        user: &str,
        platform: &str,
        external_id: &str,
    ) -> Result<(), PeopleError> {
        let platform = normalize_platform(platform)?;
        let external_id = normalize_external_id(&platform, external_id)?;
        let Some(existing) = self.find_any(&platform, &external_id)? else {
            return Err(PeopleError::NotFound(format!(
                "no linked identity {platform}:{external_id}"
            )));
        };
        if existing.user != user {
            return Err(PeopleError::NotFound(format!(
                "{user} has no linked identity {platform}:{external_id}"
            )));
        }
        crate::kept::core(&self.core_dir, async |c| {
            store::transaction(
                c,
                vec![(
                    "DELETE FROM people_identities WHERE platform = ?1 AND external_id = ?2 AND user = ?3",
                    vec![
                        Sql::Text(platform),
                        Sql::Text(external_id),
                        Sql::Text(user.to_string()),
                    ],
                )],
            )
            .await
        })
        .map_err(PeopleError::Io)?;
        Ok(())
    }

    /// Issue a single-use, time-limited verification code for `user` to prove
    /// ownership of an outside account on `platform` (optionally scoped to
    /// `connector`). Only its SHA-256 hash is kept.
    pub fn issue_challenge(
        &self,
        user: &str,
        platform: &str,
        connector: Option<&str>,
    ) -> Result<ChallengeIssued, PeopleError> {
        let platform = normalize_platform(platform)?;
        let connector = connector
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut raw = [0u8; 12];
        SystemRandom::new()
            .fill(&mut raw)
            .map_err(|_| PeopleError::Io("the system gave no random bytes".into()))?;
        let code = format!("ens_link_{}", hex(&raw));
        let sha = sha256_hex(&code);
        let now = SystemTime::now();
        let made = utc(now);
        let expires = utc(now + Duration::from_secs(LINK_CODE_MINUTES * 60));
        let now_str = made.clone();
        crate::kept::core(&self.core_dir, async |c| {
            store::transaction(
                c,
                vec![
                    (
                        "DELETE FROM people_challenges WHERE expires <= ?1",
                        vec![Sql::Text(now_str)],
                    ),
                    (
                        "INSERT INTO people_challenges (sha256, user, platform, connector, expires, made)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        vec![
                            Sql::Text(sha),
                            Sql::Text(user.to_string()),
                            Sql::Text(platform.clone()),
                            opt_sql(connector.clone()),
                            Sql::Text(expires.clone()),
                            Sql::Text(made),
                        ],
                    ),
                ],
            )
            .await
        })
        .map_err(PeopleError::Io)?;
        Ok(ChallengeIssued {
            code,
            platform,
            connector,
            expires,
        })
    }

    /// Consume a linking code sent through `connector` on `platform` and bind
    /// `(platform, external_id)` as a `verified` identity of the issuing user.
    pub fn complete_challenge(
        &self,
        code: &str,
        platform: &str,
        connector: &str,
        external_id: &str,
        handle: Option<&str>,
    ) -> Result<Identity, PeopleError> {
        let platform = normalize_platform(platform)?;
        let external_id = normalize_external_id(&platform, external_id)?;
        let handle = normalize_handle(handle)?;
        let code = code.trim();
        if code.is_empty() {
            return Err(PeopleError::Unauthorized("missing linking code".into()));
        }
        let sha = sha256_hex(code);
        let now = utc(SystemTime::now());
        let found = crate::kept::core(&self.core_dir, async |c| {
            store::rows(
                c,
                "SELECT user, platform, connector, expires FROM people_challenges WHERE sha256 = ?1",
                vec![Sql::Text(sha.clone())],
            )
            .await
        })
        .map_err(PeopleError::Io)?;
        let Some(row) = found.first() else {
            return Err(PeopleError::Unauthorized(
                "that linking code is unknown or has already been used".into(),
            ));
        };
        let user = store::text(&row[0]).unwrap_or_default();
        let expected_platform = store::text(&row[1]).unwrap_or_default();
        let expected_connector = store::text(&row[2]);
        let expires = store::text(&row[3]).unwrap_or_default();
        if expires <= now {
            let _ = crate::kept::core(&self.core_dir, async |c| {
                store::transaction(
                    c,
                    vec![(
                        "DELETE FROM people_challenges WHERE sha256 = ?1",
                        vec![Sql::Text(sha.clone())],
                    )],
                )
                .await
            });
            return Err(PeopleError::Unauthorized(
                "that linking code has expired; make a new one in Ensemble".into(),
            ));
        }
        if expected_platform != platform {
            return Err(PeopleError::Invalid(format!(
                "that linking code is for '{expected_platform}', not '{platform}'"
            )));
        }
        if let Some(ref want) = expected_connector
            && want != connector
        {
            return Err(PeopleError::Invalid(format!(
                "that linking code is for connector '{want}', not '{connector}'"
            )));
        }
        if let Some(existing) = self.find_any(&platform, &external_id)?
            && existing.user != user
        {
            return Err(PeopleError::Conflict(format!(
                "{platform}:{external_id} is already linked to another account ({})",
                existing.user
            )));
        }
        let verified_by = format!("connector:{connector}");
        let identity = Identity {
            platform: platform.clone(),
            external_id: external_id.clone(),
            user: user.clone(),
            handle: handle.clone(),
            status: IdentityStatus::Verified,
            verified_at: Some(now.clone()),
            verified_by: Some(verified_by.clone()),
            created_at: now.clone(),
        };
        crate::kept::core(&self.core_dir, async |c| {
            store::transaction(
                c,
                vec![
                    (
                        "DELETE FROM people_challenges WHERE sha256 = ?1",
                        vec![Sql::Text(sha)],
                    ),
                    (
                        "INSERT INTO people_identities
                            (platform, external_id, user, handle, status, verified_at, verified_by, created_at)
                         VALUES (?1, ?2, ?3, ?4, 'verified', ?5, ?6, ?7)
                         ON CONFLICT(platform, external_id) DO UPDATE SET
                            handle = COALESCE(excluded.handle, people_identities.handle),
                            status = 'verified',
                            verified_at = excluded.verified_at,
                            verified_by = excluded.verified_by",
                        vec![
                            Sql::Text(platform),
                            Sql::Text(external_id),
                            Sql::Text(user),
                            opt_sql(handle),
                            Sql::Text(now.clone()),
                            Sql::Text(verified_by),
                            Sql::Text(now),
                        ],
                    ),
                ],
            )
            .await
        })
        .map_err(PeopleError::Io)?;
        Ok(identity)
    }

    /// Clean up profile, linked identities and pending challenges when an
    /// account is removed.
    pub fn remove_user(&self, user: &str) -> Result<(), PeopleError> {
        let u = user.to_string();
        crate::kept::core(&self.core_dir, async |c| {
            store::transaction(
                c,
                vec![
                    (
                        "DELETE FROM people_profiles WHERE user = ?1",
                        vec![Sql::Text(u.clone())],
                    ),
                    (
                        "DELETE FROM people_identities WHERE user = ?1",
                        vec![Sql::Text(u.clone())],
                    ),
                    (
                        "DELETE FROM people_challenges WHERE user = ?1",
                        vec![Sql::Text(u)],
                    ),
                ],
            )
            .await
        })
        .map_err(PeopleError::Io)?;
        Ok(())
    }
}

/// JSON representation of an [`Identity`].
pub fn identity_json(id: &Identity) -> Value {
    json!({
        "platform": id.platform,
        "external_id": id.external_id,
        "handle": id.handle,
        "status": id.status.as_str(),
        "verified_at": id.verified_at,
        "verified_by": id.verified_by,
        "created_at": id.created_at,
    })
}

fn row_to_identity(r: &[Sql]) -> Option<Identity> {
    Some(Identity {
        platform: store::text(&r[0])?,
        external_id: store::text(&r[1])?,
        user: store::text(&r[2])?,
        handle: store::text(&r[3]),
        status: IdentityStatus::parse(&store::text(&r[4])?),
        verified_at: store::text(&r[5]),
        verified_by: store::text(&r[6]),
        created_at: store::text(&r[7])?,
    })
}

fn opt_sql(s: Option<String>) -> Sql {
    s.map_or(Sql::Null, Sql::Text)
}

pub fn normalize_platform(platform: &str) -> Result<String, PeopleError> {
    let p = platform.trim().to_ascii_lowercase();
    let ok = !p.is_empty()
        && p.len() <= 32
        && p.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if ok {
        Ok(p)
    } else {
        Err(PeopleError::Invalid(format!(
            "platform '{platform}' must be lowercase letters, digits, '-' or '_' (such as telegram, google, microsoft)"
        )))
    }
}

fn normalize_external_id(platform: &str, external_id: &str) -> Result<String, PeopleError> {
    let id = external_id.trim();
    if id.is_empty() || id.chars().count() > 256 {
        return Err(PeopleError::Invalid(
            "external_id must not be empty and must be at most 256 characters".into(),
        ));
    }
    Ok(if platform == "email" {
        id.to_ascii_lowercase()
    } else {
        id.to_string()
    })
}

fn normalize_handle(handle: Option<&str>) -> Result<Option<String>, PeopleError> {
    let Some(h) = handle.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if h.chars().count() > 160 {
        return Err(PeopleError::Invalid(
            "handle must be at most 160 characters".into(),
        ));
    }
    Ok(Some(h.to_string()))
}

fn sha256_hex(s: &str) -> String {
    hex(digest(&SHA256, s.as_bytes()).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Hub operations for `people`
// ---------------------------------------------------------------------------

const ADMIN: Access = Access::Permission("admin");
const SIGNED: Access = Access::Signed;
const SESSION: Access = Access::Session;

const NAME: Field = Field::text("name", "The account's name, such as ana.")
    .required()
    .positional();
const DISPLAY_NAME: Field = Field::text(
    "display_name",
    "The person's full or preferred name. Send empty to clear.",
);
const ABOUT: Field = Field::text(
    "about",
    "What this person works on or looks after. Send empty to clear.",
);
const PLATFORM: Field = Field::text(
    "platform",
    "The outside platform: telegram, google, microsoft, github, email, …",
)
.required();
const EXTERNAL_ID: Field = Field::text(
    "external_id",
    "The stable account identifier on that platform (such as a Telegram user id or email).",
)
.required();
const HANDLE: Field = Field::text(
    "handle",
    "A human-readable handle or label on that platform, such as @ana.",
);
const LINK_CODE_FIELDS: &[Field] = &[
    PLATFORM,
    Field::text(
        "connector",
        "Optional connector name this code is scoped to.",
    ),
];
const ADD_IDENTITY_FIELDS: &[Field] = &[
    NAME,
    PLATFORM,
    EXTERNAL_ID,
    HANDLE,
    Field::new(
        "status",
        Kind::Choice(&["verified", "suggested"]),
        "verified (default) or suggested.",
    ),
];

#[derive(Deserialize)]
struct Nothing {}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
struct SetMyProfile {
    display_name: Option<String>,
    about: Option<String>,
}

#[derive(Deserialize)]
struct SetUserProfile {
    name: String,
    display_name: Option<String>,
    about: Option<String>,
}

#[derive(Deserialize)]
struct IssueLinkCode {
    platform: String,
    connector: Option<String>,
}

#[derive(Deserialize)]
struct IdentityKey {
    platform: String,
    external_id: String,
}

#[derive(Deserialize)]
struct UserIdentityKey {
    name: String,
    platform: String,
    external_id: String,
}

#[derive(Deserialize)]
struct AdminAddIdentity {
    name: String,
    platform: String,
    external_id: String,
    handle: Option<String>,
    status: Option<String>,
}

fn account_name(caller: &Caller) -> Result<&str, Error> {
    match caller {
        Caller::Account { name, .. } => Ok(name),
        _ => Err(Error::new(
            Code::Forbidden,
            "only a signed-in account may do this",
        )),
    }
}

fn is_admin(caller: &Caller) -> bool {
    match caller {
        Caller::Local => true,
        Caller::Account { permissions, .. } => permissions.iter().any(|p| p == "admin"),
        Caller::Anyone | Caller::Owner { .. } => false,
    }
}

fn verify_user_exists(c: &HubContext, name: &str) -> Result<(), Error> {
    let users = c.accounts()?.users()?;
    if users.get(name).is_none() {
        return Err(Error::not_found(format!("no user called {name}")));
    }
    Ok(())
}

/// Every operation of `people` in the hub's core.
pub(crate) fn operations() -> Vec<Operation<HubContext>> {
    vec![
        operation(
            Spec {
                name: "people.list",
                summary: "The hub's people directory: active accounts, profiles and verified outside accounts.",
                access: SIGNED,
                input: &[],
            },
            |c: &HubContext, _: &Caller, _: Nothing| {
                let users = c.accounts()?.users()?;
                let people = c.people();
                let profiles = people.all_profiles()?;
                let identities = people.all_identities()?;
                let list: Vec<Value> = users
                    .list()
                    .filter(|u| u.status == UserStatus::Active)
                    .map(|u| {
                        let profile = profiles.get(&u.name).cloned().unwrap_or_default();
                        let verified: Vec<Value> = identities
                            .get(&u.name)
                            .into_iter()
                            .flatten()
                            .filter(|i| i.status == IdentityStatus::Verified)
                            .map(identity_json)
                            .collect();
                        json!({
                            "name": u.name,
                            "display_name": profile.display_name,
                            "about": profile.about,
                            "role": u.role,
                            "tracker_name": u.tracker_name(),
                            "identities": verified,
                        })
                    })
                    .collect();
                Ok(json!({ "people": list }))
            },
        ),
        operation(
            Spec {
                name: "people.show",
                summary: "One person's profile and linked outside accounts.",
                access: SIGNED,
                input: &[NAME],
            },
            |c: &HubContext, caller: &Caller, input: Named| {
                let users = c.accounts()?.users()?;
                let Some(u) = users.get(&input.name) else {
                    return Err(Error::not_found(format!("no person called {}", input.name)));
                };
                let admin = is_admin(caller);
                let self_view = matches!(caller, Caller::Account { name, .. } if name == &u.name);
                if u.status != UserStatus::Active && !admin {
                    return Err(Error::not_found(format!("no person called {}", input.name)));
                }
                let people = c.people();
                let profile = people.profile(&u.name)?;
                let ids: Vec<Value> = people
                    .identities(&u.name)?
                    .into_iter()
                    .filter(|i| i.status == IdentityStatus::Verified || admin || self_view)
                    .map(|id| identity_json(&id))
                    .collect();
                Ok(json!({
                    "name": u.name,
                    "display_name": profile.display_name,
                    "about": profile.about,
                    "role": u.role,
                    "status": u.status.as_str(),
                    "tracker_name": u.tracker_name(),
                    "identities": ids,
                }))
            },
        ),
        operation(
            Spec {
                name: "me.profile",
                summary: "Set your display name and what you work on.",
                access: SESSION,
                input: &[DISPLAY_NAME, ABOUT],
            },
            |c: &HubContext, caller: &Caller, input: SetMyProfile| {
                let who = account_name(caller)?;
                let profile = c.people().set_profile(
                    who,
                    input.display_name.as_deref(),
                    input.about.as_deref(),
                )?;
                Ok(json!({
                    "name": who,
                    "display_name": profile.display_name,
                    "about": profile.about,
                }))
            },
        ),
        operation(
            Spec {
                name: "me.identities",
                summary: "Your linked outside accounts, both verified and suggested.",
                access: SIGNED,
                input: &[],
            },
            |c: &HubContext, caller: &Caller, _: Nothing| {
                let who = account_name(caller)?;
                let ids: Vec<Value> = c
                    .people()
                    .identities(who)?
                    .iter()
                    .map(identity_json)
                    .collect();
                Ok(json!({ "identities": ids }))
            },
        ),
        operation(
            Spec {
                name: "me.link-code",
                summary: "Make a single-use code to prove ownership of an outside account through a connector.",
                access: SESSION,
                input: LINK_CODE_FIELDS,
            },
            |c: &HubContext, caller: &Caller, input: IssueLinkCode| {
                let who = account_name(caller)?;
                let issued = c.people().issue_challenge(
                    who,
                    &input.platform,
                    input.connector.as_deref(),
                )?;
                Ok(json!({
                    "code": issued.code,
                    "platform": issued.platform,
                    "connector": issued.connector,
                    "expires": issued.expires,
                    "note": format!(
                        "Send `/link {}` through a {} connector before {} to verify your outside account.",
                        issued.code, issued.platform, issued.expires
                    ),
                }))
            },
        ),
        operation(
            Spec {
                name: "me.identity.confirm",
                summary: "Confirm a suggested outside account on your profile.",
                access: SESSION,
                input: &[PLATFORM, EXTERNAL_ID],
            },
            |c: &HubContext, caller: &Caller, input: IdentityKey| {
                let who = account_name(caller)?;
                let id = c
                    .people()
                    .confirm_identity(who, &input.platform, &input.external_id, "self")?;
                Ok(json!({ "identity": identity_json(&id) }))
            },
        ),
        operation(
            Spec {
                name: "me.identity.remove",
                summary: "Remove a linked outside account from your profile.",
                access: SESSION,
                input: &[PLATFORM, EXTERNAL_ID],
            },
            |c: &HubContext, caller: &Caller, input: IdentityKey| {
                let who = account_name(caller)?;
                c.people()
                    .remove_identity(who, &input.platform, &input.external_id)?;
                Ok(json!({ "removed": true }))
            },
        ),
        operation(
            Spec {
                name: "people.profile",
                summary: "Set a person's display name and what they work on.",
                access: ADMIN,
                input: &[NAME, DISPLAY_NAME, ABOUT],
            },
            |c: &HubContext, _: &Caller, input: SetUserProfile| {
                verify_user_exists(c, &input.name)?;
                let profile = c.people().set_profile(
                    &input.name,
                    input.display_name.as_deref(),
                    input.about.as_deref(),
                )?;
                Ok(json!({
                    "name": input.name,
                    "display_name": profile.display_name,
                    "about": profile.about,
                }))
            },
        ),
        operation(
            Spec {
                name: "people.identity.add",
                summary: "Link an outside account to a person, verified or suggested.",
                access: ADMIN,
                input: ADD_IDENTITY_FIELDS,
            },
            |c: &HubContext, caller: &Caller, input: AdminAddIdentity| {
                verify_user_exists(c, &input.name)?;
                let status = match input.status.as_deref() {
                    None | Some("verified") => IdentityStatus::Verified,
                    Some("suggested") => IdentityStatus::Suggested,
                    Some(other) => {
                        return Err(Error::invalid(format!(
                            "status '{other}' must be verified or suggested"
                        ))
                        .on("status"));
                    }
                };
                let by = match caller {
                    Caller::Account { name, .. } => format!("admin:{name}"),
                    _ => "admin:local".into(),
                };
                let id = c.people().add_identity(
                    &input.name,
                    &input.platform,
                    &input.external_id,
                    input.handle.as_deref(),
                    status,
                    &by,
                )?;
                Ok(json!({ "identity": identity_json(&id) }))
            },
        ),
        operation(
            Spec {
                name: "people.identity.confirm",
                summary: "Confirm a suggested outside account for a person.",
                access: ADMIN,
                input: &[NAME, PLATFORM, EXTERNAL_ID],
            },
            |c: &HubContext, caller: &Caller, input: UserIdentityKey| {
                verify_user_exists(c, &input.name)?;
                let by = match caller {
                    Caller::Account { name, .. } => format!("admin:{name}"),
                    _ => "admin:local".into(),
                };
                let id = c.people().confirm_identity(
                    &input.name,
                    &input.platform,
                    &input.external_id,
                    &by,
                )?;
                Ok(json!({ "identity": identity_json(&id) }))
            },
        ),
        operation(
            Spec {
                name: "people.identity.remove",
                summary: "Remove a linked outside account from a person.",
                access: ADMIN,
                input: &[NAME, PLATFORM, EXTERNAL_ID],
            },
            |c: &HubContext, _: &Caller, input: UserIdentityKey| {
                verify_user_exists(c, &input.name)?;
                c.people()
                    .remove_identity(&input.name, &input.platform, &input.external_id)?;
                Ok(json!({ "removed": true }))
            },
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use ensemble_core::workspace::testing::TempDir;

    #[test]
    fn profiles_identities_uniqueness_and_challenges_work_end_to_end() {
        let tmp = TempDir::new();
        let people = People::new(&tmp.0);

        // Profile set & clear.
        assert_eq!(people.profile("ana").unwrap(), Profile::default());
        let p = people
            .set_profile("ana", Some("Ana Petrova"), Some("Backend & NixOS"))
            .unwrap();
        assert_eq!(p.display_name.as_deref(), Some("Ana Petrova"));
        assert_eq!(p.about.as_deref(), Some("Backend & NixOS"));
        let p = people.set_profile("ana", None, Some("")).unwrap();
        assert_eq!(p.display_name.as_deref(), Some("Ana Petrova"));
        assert_eq!(p.about, None);

        // Suggested vs verified identities, and global uniqueness.
        let s = people
            .suggest_identity("ana", "Telegram", "1001", Some("@ana"))
            .unwrap();
        assert_eq!(s.platform, "telegram");
        assert_eq!(s.status, IdentityStatus::Suggested);
        assert!(people.find_verified("telegram", "1001").unwrap().is_none());

        // Another user cannot steal the identity.
        assert!(matches!(
            people.add_identity(
                "rex",
                "telegram",
                "1001",
                None,
                IdentityStatus::Verified,
                "admin:root"
            ),
            Err(PeopleError::Conflict(_))
        ));

        // Confirming promotes suggested -> verified.
        let v = people
            .confirm_identity("ana", "telegram", "1001", "self")
            .unwrap();
        assert_eq!(v.status, IdentityStatus::Verified);
        assert_eq!(
            people.find_verified("telegram", "1001").unwrap().unwrap().user,
            "ana"
        );

        // Single-use linking challenge.
        let issued = people
            .issue_challenge("rex", "telegram", Some("team-bot"))
            .unwrap();
        assert!(issued.code.starts_with("ens_link_"));
        // Wrong platform rejected.
        assert!(matches!(
            people.complete_challenge(&issued.code, "google", "team-bot", "2002", None),
            Err(PeopleError::Invalid(_))
        ));
        // Wrong connector rejected.
        assert!(matches!(
            people.complete_challenge(&issued.code, "telegram", "other-bot", "2002", None),
            Err(PeopleError::Invalid(_))
        ));
        // Already owned external_id rejected (challenge still unused until success).
        assert!(matches!(
            people.complete_challenge(&issued.code, "telegram", "team-bot", "1001", None),
            Err(PeopleError::Conflict(_))
        ));
        // Valid completion succeeds and consumes the code.
        let linked = people
            .complete_challenge(&issued.code, "telegram", "team-bot", "2002", Some("@rex"))
            .unwrap();
        assert_eq!(linked.user, "rex");
        assert_eq!(linked.status, IdentityStatus::Verified);
        assert_eq!(linked.verified_by.as_deref(), Some("connector:team-bot"));
        // Replaying the same code fails.
        assert!(matches!(
            people.complete_challenge(&issued.code, "telegram", "team-bot", "2002", None),
            Err(PeopleError::Unauthorized(_))
        ));

        // Removing a user cleans up everything.
        people.remove_user("ana").unwrap();
        assert_eq!(people.profile("ana").unwrap(), Profile::default());
        assert!(people.identities("ana").unwrap().is_empty());
        assert!(people.find_any("telegram", "1001").unwrap().is_none());
    }
}

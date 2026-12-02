//! A hub's settings ([`HubSettings`]), kept in typed tables of its
//! database (`ensemble_store::kept`) and changed only through its operations,
//! as a GitLab instance keeps its application settings. A hub is always a
//! server (`ensemble-hub serve`), for a team or for one person on their own
//! computer; where it listens is what `serve` is given, not a setting. Its
//! core is its accounts, their roles and what each may do, and its ANN
//! pool, the providers it calls and their models. Everything else is a
//! **module**, each always on: the REST API, MCP, the workers' link, the
//! knowledge base and the task tracker.
//!
//! No setting has a default value: a new hub starts with every one written
//! ([`HubSettings::starting`]), and secrets are named by the variable that
//! holds them.

use super::ann::{AnnPoolSetting, Use, check_model};
use super::picker::TaskPickerSetting;
use super::*;
use ensemble_core::state::HubDir;
use serde::{Deserialize, Serialize};

/// The hub's settings, resolved.
#[derive(Debug, Clone)]
pub struct Hub {
    /// The hub's name, for its log and its listings.
    pub owner: String,
    /// The hub's ANN pool: its own providers, and workers it reaches over
    /// their links.
    pub llm: AnnPool,
    pub accounts: Accounts,
    pub modules: Modules,
    /// Where it was loaded from, for error messages.
    pub source: PathBuf,
}

/// The hub's accounts: what each role may do, and how people join and sign
/// in. The accounts themselves are in its database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accounts {
    pub rules: AccountRules,
    /// What each role may do, by the role's name.
    pub roles: BTreeMap<String, Vec<Permission>>,
}

/// How people join, how long a login lasts and when failed logins lock a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountRules {
    pub registration: Registration,
    /// Hours a login lasts.
    pub session_hours: u32,
    /// Failed logins before a name is refused, and for how many minutes.
    pub lockout_failures: u32,
    pub lockout_minutes: u32,
}

/// The modules with settings. The REST API, MCP and the workers' link have
/// none, and are always on all the same.
#[derive(Debug, Clone, PartialEq)]
pub struct Modules {
    pub knowledge: Knowledge,
    pub tasks: Tasks,
    /// Multi-purpose external platform connectors (Telegram, Google, Microsoft 365),
    /// by the name the admin gives each.
    pub connectors: BTreeMap<String, Connector>,
}

/// The knowledge base's intake filter: the one model that collects and
/// filters what arrives without anyone sharing it on purpose, such as what an
/// integration will bring in, and what the admin counts as confidential.
/// Shares and task reports never pass it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntakeFilter {
    pub model: DirectAdapter,
    /// What is confidential, in the admin's words: it is removed before what
    /// arrived becomes a share the whole hub may recall.
    pub prompt: String,
}

/// The knowledge vault, and how shares become notes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Knowledge {
    /// The vault's directory, in the hub's folder (`knowledge/vault`).
    pub vault: PathBuf,
    /// The notes' vectors, a cache beside the vault
    /// (`knowledge/embeddings.db`).
    pub embeddings: PathBuf,
    /// The embedding model: each note's vector when it is written, and
    /// finding notes by what they mean, for the distiller and for recall.
    /// Absent: notes are found by their words alone.
    pub embed: Option<Embed>,
    /// The models that turn shares into notes, and the most tokens of an answer.
    pub distill: DirectAdapter,
    /// Absent: nothing may arrive without being shared on purpose.
    pub intake_filter: Option<IntakeFilter>,
    pub recall: Recall,
    /// The Git repository the whole vault is pushed to after each commit,
    /// private notes included, wherever the admin chose. Absent: it stays
    /// on the hub's computer.
    pub remote: Option<String>,
}

/// The task tracker: the tasks the hub keeps, its integrations with trackers
/// whose issues become tasks, and its task picker.
#[derive(Debug, Clone, PartialEq)]
pub struct Tasks {
    /// By the name the admin gives each; empty for no inbox.
    pub integrations: BTreeMap<String, Integration>,
    /// Who works on each task, as the decision models choose; none: no task
    /// is given to a worker.
    pub task_picker: Option<TaskPickerSetting>,
}

/// An integration of the task tracker with a tracker: issues in it that carry
/// the label become tasks of the person they are assigned to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Integration {
    pub kind: IssueTracker,
    /// The signal: an issue with this label is for the workers of the person
    /// it is assigned to.
    pub label: String,
    pub poll_seconds: u32,
}

/// Where issues are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueTracker {
    /// A folder of `<id>.md` issues, made absolute against the hub's directory.
    LocalMarkdown { dir: PathBuf },
}

/// Which hub responsibilities a connector participates in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorCapabilities {
    /// Proving ownership of an outside account (codes / OAuth) for `people`.
    pub linking: bool,
    /// Delivering outbound notices (task questions, choices, completions, reminders).
    pub notices: bool,
    /// Feeding messages into the knowledge base's `intake_filter`.
    pub intake: bool,
    /// Accepting interactive commands (`/recall`, `/share`, `/task`, `/answer`) from verified people.
    pub commands: bool,
}

impl Default for ConnectorCapabilities {
    fn default() -> Self {
        ConnectorCapabilities {
            linking: true,
            notices: true,
            intake: false,
            commands: false,
        }
    }
}

/// Platform-specific configuration of a connector, as kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConnectorKind {
    /// A Telegram bot reaching the Telegram Bot API.
    Telegram {
        /// Optional chat/group IDs watched when `intake` is enabled.
        #[serde(default)]
        intake_chats: Vec<String>,
    },
    /// Google Workspace / personal Google account via OAuth 2.0 (Gmail, Calendar, …).
    Google {
        /// OAuth 2.0 client ID registered with Google.
        client_id: String,
    },
    /// Microsoft 365 via Microsoft Graph / Entra ID OAuth 2.0 (Mail, Calendar, …).
    Microsoft365 {
        /// Entra ID tenant ID (or `common`).
        tenant_id: String,
        /// OAuth 2.0 application (client) ID.
        client_id: String,
    },
}

impl ConnectorKind {
    /// The canonical platform identifier used in `people` external identities.
    pub fn platform(&self) -> &'static str {
        match self {
            ConnectorKind::Telegram { .. } => "telegram",
            ConnectorKind::Google { .. } => "google",
            ConnectorKind::Microsoft365 { .. } => "microsoft",
        }
    }

    /// The setting type name (`telegram`, `google`, `microsoft365`).
    pub fn kind_name(&self) -> &'static str {
        match self {
            ConnectorKind::Telegram { .. } => "telegram",
            ConnectorKind::Google { .. } => "google",
            ConnectorKind::Microsoft365 { .. } => "microsoft365",
        }
    }
}

/// A multi-purpose external platform connector, as kept in settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorSetting {
    pub kind: ConnectorKind,
    pub enabled: bool,
    pub capabilities: ConnectorCapabilities,
    /// Variable (in env or sealed hub keys) holding the bot token or OAuth client secret.
    pub secret_env: Option<String>,
    /// Seconds between background polls.
    pub poll_seconds: u32,
    /// Optional connector-specific confidentiality instructions appended to the hub's intake filter.
    pub intake_prompt: Option<String>,
}

/// A resolved connector ready for the hub's `connectors` runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connector {
    pub kind: ConnectorKind,
    pub enabled: bool,
    pub capabilities: ConnectorCapabilities,
    pub secret_env: Option<String>,
    /// Resolved secret value from env or sealed keys; never serialized.
    pub secret: Option<String>,
    pub poll_seconds: u32,
    pub intake_prompt: Option<String>,
}

/// How people join a hub server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    /// Anyone who reaches the hub may sign up; an admin approves and gives a
    /// role. At most `max_pending` sign-ups wait at once.
    Approval { max_pending: u32 },
    /// Only an admin adds users.
    Closed,
}

/// What a role may let its users do on a hub server. Ensemble defines them;
/// each hub names its own roles as sets of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Permission {
    /// Keep knowledge in the organization vault.
    Share,
    /// Read the organization vault's notes.
    Recall,
    /// Receive the tasks the hub's inbox finds assigned to you.
    Tasks,
    /// Manage users: approve sign-ups, give roles, revoke tokens.
    Admin,
}

impl Permission {
    pub fn as_str(self) -> &'static str {
        match self {
            Permission::Share => "share",
            Permission::Recall => "recall",
            Permission::Tasks => "tasks",
            Permission::Admin => "admin",
        }
    }

    /// Every permission's name.
    pub const NAMES: &'static [&'static str] = &["share", "recall", "tasks", "admin"];
}

/// The issue tracker types that ship.
pub const LOCAL_MARKDOWN_TRACKER: &str = "local_markdown";

/// How much one recall returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recall {
    pub max_notes: u32,
    /// All the notes together.
    pub max_chars: u32,
}

/// An embedding model, which finds notes by what they mean as well as by
/// their words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Embed {
    /// The provider of an embedding model of the hub's ANN pool.
    pub provider: String,
    pub model: String,
    /// How alike a note must be to the query to be found by its meaning, in
    /// thousandths of cosine similarity.
    pub min_similarity_permille: u32,
}

impl Embed {
    pub fn min_similarity(&self) -> f32 {
        self.min_similarity_permille as f32 / 1000.0
    }
}

/// The hub's settings as they are kept, in typed tables of its database
/// (`ensemble_store::kept`), and as `export` and `import` write them: every
/// setting written, none with a default. [`HubSettings::resolve`] checks them
/// and makes the [`Hub`] that runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubSettings {
    /// The hub's name, for its log and its listings.
    pub owner: String,
    pub registration: RegistrationSetting,
    /// Hours a login lasts.
    pub session_hours: u32,
    /// Failed logins before a name is refused, and for how many minutes.
    pub lockout_failures: u32,
    pub lockout_minutes: u32,
    /// What each role may do, by the role's name.
    pub roles: BTreeMap<String, Vec<Permission>>,
    /// The providers the hub calls and the models they serve.
    pub ann_pool: AnnPoolSetting,
    /// The models that turn shares into notes. An empty `try` keeps shares
    /// waiting until one is chosen.
    pub distill: ModelsSetting,
    /// None: notes are found by their words alone.
    pub embed: Option<EmbedSetting>,
    pub recall_max_notes: u32,
    pub recall_max_chars: u32,
    /// None: nothing may arrive without being shared on purpose.
    pub intake_filter: Option<IntakeFilterSetting>,
    /// The Git repository the vault is pushed to, as `git push` takes it.
    /// None: the vault stays on the hub's computer.
    pub vault_remote: Option<String>,
    /// The task tracker's integrations with trackers whose issues become
    /// tasks, by the name given each.
    pub integrations: BTreeMap<String, IntegrationSetting>,
    /// The task tracker's task picker: the decision models that choose who works on each task, and what they
    /// are asked. None: the hub gives no task to a worker.
    pub task_picker: Option<TaskPickerSetting>,
    /// Multi-purpose external platform connectors (Telegram, Google, Microsoft 365),
    /// by the name given each.
    #[serde(default)]
    pub connectors: BTreeMap<String, ConnectorSetting>,
}

/// How people join, as kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum RegistrationSetting {
    Approval { max_pending: u32 },
    Closed,
}

/// Models tried in order, and what happens when none can be used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelsSetting {
    #[serde(rename = "try")]
    pub candidates: Vec<ModelSetting>,
    pub when_none: WhenNone,
    /// The most tokens of an answer.
    pub max_tokens: u32,
}

/// One model of the ANN pool, by the provider that serves it and its id there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSetting {
    pub provider: String,
    pub model: String,
}

/// The embedding model, as kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbedSetting {
    pub provider: String,
    pub model: String,
    /// How alike a note must be to be found by its meaning: 0 to 1.
    pub min_similarity: f64,
}

/// An integration of the task tracker with a tracker, as kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum IntegrationSetting {
    LocalMarkdown {
        /// The folder of issues; a relative path is in the hub's
        /// `trackers/`.
        dir: String,
        label: String,
        poll_seconds: u32,
    },
}

/// The knowledge base's intake filter, as kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntakeFilterSetting {
    pub models: ModelsSetting,
    /// What is confidential, in the admin's words.
    pub prompt: String,
}

impl HubSettings {
    /// The settings a new hub starts with: `owner`'s, on this computer
    /// alone, closed to sign-ups, with no provider, model or integration yet.
    /// Shares wait until a model is chosen; recall finds notes by their words.
    pub fn starting(owner: &str) -> Self {
        let roles = [
            (
                "admin",
                vec![
                    Permission::Admin,
                    Permission::Share,
                    Permission::Recall,
                    Permission::Tasks,
                ],
            ),
            (
                "member",
                vec![Permission::Share, Permission::Recall, Permission::Tasks],
            ),
            ("reader", vec![Permission::Recall]),
        ];
        HubSettings {
            owner: owner.to_string(),
            registration: RegistrationSetting::Closed,
            session_hours: 12,
            lockout_failures: 5,
            lockout_minutes: 15,
            roles: roles
                .into_iter()
                .map(|(name, can)| (name.to_string(), can))
                .collect(),
            ann_pool: AnnPoolSetting::default(),
            distill: ModelsSetting {
                candidates: Vec::new(),
                when_none: WhenNone::Wait,
                max_tokens: 4000,
            },
            embed: None,
            recall_max_notes: 8,
            recall_max_chars: 6000,
            intake_filter: None,
            vault_remote: None,
            integrations: BTreeMap::new(),
            task_picker: None,
            connectors: BTreeMap::new(),
        }
    }

    /// The hub in `dir` these settings make, checked, with the keys they name
    /// from `env`.
    pub fn resolve(&self, dir: &HubDir, env: &dyn Env) -> Result<Hub, ConfigError> {
        let source = &dir.database();
        let mut problems = Vec::new();
        if self.owner.trim().is_empty() {
            problems.push("owner: is empty; name the hub, such as acme or ana".into());
        }
        let llm = crate::ann::pool(&self.ann_pool, false, env, &mut problems);
        let registration = match self.registration {
            RegistrationSetting::Approval { max_pending } => {
                if max_pending == 0 {
                    problems.push("registration: `max_pending` must be greater than 0".into());
                }
                Registration::Approval { max_pending }
            }
            RegistrationSetting::Closed => Registration::Closed,
        };
        if self.session_hours == 0 {
            problems.push("session_hours: must be greater than 0".into());
        }
        if self.lockout_failures == 0 || self.lockout_minutes == 0 {
            problems.push("lockout: failures and minutes must be greater than 0".into());
        }
        if self.roles.is_empty() {
            problems.push("roles: name at least one role, such as member: [share, recall]".into());
        }
        for name in self.roles.keys() {
            if name.trim().is_empty() || name.contains(char::is_whitespace) {
                problems.push(format!("roles: the role name '{name}' must be one word"));
            }
        }
        let accounts = Accounts {
            rules: AccountRules {
                registration,
                session_hours: self.session_hours,
                lockout_failures: self.lockout_failures,
                lockout_minutes: self.lockout_minutes,
            },
            roles: self.roles.clone(),
        };
        let distill = models(
            "distill",
            &self.distill,
            true,
            &self.ann_pool,
            &mut problems,
        );
        if self.recall_max_notes == 0 || self.recall_max_chars == 0 {
            problems.push("recall: the most notes and characters must be greater than 0".into());
        }
        let embed = self.embed.as_ref().map(|e| {
            if e.model.trim().is_empty() {
                problems.push("embed.model: is empty".into());
            } else {
                check_model(
                    "embed",
                    &e.provider,
                    e.model.trim(),
                    Use::Embedding,
                    &self.ann_pool.known(),
                    &mut problems,
                );
            }
            if !(0.0..=1.0).contains(&e.min_similarity) {
                problems.push("embed.min_similarity: must be from 0 to 1, such as 0.5".into());
            }
            Embed {
                provider: e.provider.clone(),
                model: e.model.trim().to_string(),
                min_similarity_permille: (e.min_similarity.clamp(0.0, 1.0) * 1000.0).round() as u32,
            }
        });
        let intake_filter = self.intake_filter.as_ref().map(|f| {
            let model = models("intake_filter", &f.models, false, &self.ann_pool, &mut problems);
            if f.prompt.trim().is_empty() {
                problems.push(
                    "intake_filter.prompt: is empty; say what is confidential, such as salaries and clients' names".into(),
                );
            }
            IntakeFilter {
                model,
                prompt: f.prompt.trim().to_string(),
            }
        });
        let remote = self.vault_remote.as_deref().map(str::trim);
        if let Some(url) = remote
            && let Err(why) = check_remote(url)
        {
            problems.push(format!("vault_remote: {why}"));
        }
        let knowledge = Knowledge {
            vault: dir.vault(),
            embeddings: dir.knowledge().join("embeddings.db"),
            embed,
            distill,
            intake_filter,
            recall: Recall {
                max_notes: self.recall_max_notes,
                max_chars: self.recall_max_chars,
            },
            remote: remote.map(str::to_string),
        };
        let trackers_dir = dir.trackers();
        let mut integrations = BTreeMap::new();
        for (name, t) in &self.integrations {
            let at = format!("integrations.{name}");
            if !super::worker::valid_name(name) {
                problems.push(format!(
                    "{at}: the name must be letters, digits, '-', '_' or '.'"
                ));
            }
            let IntegrationSetting::LocalMarkdown {
                dir,
                label,
                poll_seconds,
            } = t;
            if dir.trim().is_empty() {
                problems.push(format!("{at}.dir: is empty"));
            }
            let label = label.trim();
            if label.is_empty() || label.contains(char::is_whitespace) || label.contains(':') {
                problems.push(format!(
                    "{at}.label: '{label}' must be one word with no ':', such as ensemble"
                ));
            }
            if *poll_seconds == 0 {
                problems.push(format!("{at}: `poll_seconds` must be greater than 0"));
            }
            let integration = Integration {
                kind: IssueTracker::LocalMarkdown {
                    dir: trackers_dir.join(dir.trim()),
                },
                label: label.to_string(),
                poll_seconds: *poll_seconds,
            };
            integrations.insert(name.clone(), integration);
        }
        // Two inboxes on one folder would each take its issues.
        let mut watched: BTreeMap<&Path, &str> = BTreeMap::new();
        for (name, integration) in &integrations {
            let IssueTracker::LocalMarkdown { dir } = &integration.kind;
            if let Some(first) = watched.insert(dir, name) {
                problems.push(format!(
                    "integrations.{name}: watches {}, as {first} does; give each integration a folder of its own",
                    dir.display()
                ));
            }
        }
        let tasks = Tasks {
            integrations,
            task_picker: self.task_picker.clone(),
        };
        if let Some(picker) = &self.task_picker {
            picker.check(&self.ann_pool.known(), &mut problems);
        }
        let mut connectors = BTreeMap::new();
        for (name, c) in &self.connectors {
            let at = format!("connectors.{name}");
            if !super::worker::valid_name(name) {
                problems.push(format!(
                    "{at}: the name must be letters, digits, '-', '_' or '.'"
                ));
            }
            if c.poll_seconds == 0 {
                problems.push(format!("{at}: `poll_seconds` must be greater than 0"));
            }
            let kind = match &c.kind {
                ConnectorKind::Telegram { intake_chats } => ConnectorKind::Telegram {
                    intake_chats: intake_chats
                        .iter()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect(),
                },
                ConnectorKind::Google { client_id } => {
                    let client_id = client_id.trim().to_string();
                    if client_id.is_empty() {
                        problems.push(format!("{at}.client_id: is empty"));
                    }
                    ConnectorKind::Google { client_id }
                }
                ConnectorKind::Microsoft365 {
                    tenant_id,
                    client_id,
                } => {
                    let tenant_id = tenant_id.trim().to_string();
                    let client_id = client_id.trim().to_string();
                    if tenant_id.is_empty() {
                        problems.push(format!("{at}.tenant_id: is empty"));
                    }
                    if client_id.is_empty() {
                        problems.push(format!("{at}.client_id: is empty"));
                    }
                    ConnectorKind::Microsoft365 {
                        tenant_id,
                        client_id,
                    }
                }
            };
            let secret_env = c
                .secret_env
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string);
            let secret = secret_env
                .as_deref()
                .and_then(|var| env.get(var))
                .filter(|v| !v.trim().is_empty());
            let intake_prompt = c
                .intake_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            connectors.insert(
                name.clone(),
                Connector {
                    kind,
                    enabled: c.enabled,
                    capabilities: c.capabilities,
                    secret_env,
                    secret,
                    poll_seconds: c.poll_seconds,
                    intake_prompt,
                },
            );
        }
        match problems.is_empty() {
            true => Ok(Hub {
                owner: self.owner.trim().to_string(),
                llm,
                accounts,
                modules: Modules {
                    knowledge,
                    tasks,
                    connectors,
                },
                source: source.to_path_buf(),
            }),
            _ => Err(ConfigError::Invalid {
                path: source.to_path_buf(),
                problems,
            }),
        }
    }
}

/// Whether `url` may be where the vault is pushed: what `git push` takes,
/// with no password in it, as every admin sees the settings. The hub's
/// computer signs in with its own SSH keys or Git credential helper.
pub fn check_remote(url: &str) -> Result<(), String> {
    if url.is_empty() {
        return Err(
            "is empty; give a Git repository, such as git@git.example.org:ana/vault.git".into(),
        );
    }
    if url.contains(char::is_whitespace) {
        return Err(format!("'{url}' has a space in it"));
    }
    if let Some((_, rest)) = url.split_once("://") {
        let host = rest.split('/').next().unwrap_or("");
        if host
            .rsplit_once('@')
            .is_some_and(|(user, _)| user.contains(':'))
        {
            return Err("has a password in it; the hub's computer signs in with its SSH keys or Git credential helper".into());
        }
    }
    Ok(())
}

/// `kept` as a model list, each an LLM of `pool` that is on; with
/// `may_be_empty`, an empty `try` is no problem.
fn models(
    at: &str,
    kept: &ModelsSetting,
    may_be_empty: bool,
    pool: &AnnPoolSetting,
    problems: &mut Vec<String>,
) -> DirectAdapter {
    if kept.candidates.is_empty() && !may_be_empty {
        problems.push(format!(
            "{at}: `try` is empty; name at least one model, as {{ provider, model }}"
        ));
    }
    if kept.max_tokens == 0 {
        problems.push(format!("{at}: `max_tokens` must be greater than 0"));
    }
    let known = pool.known();
    let mut candidates = Vec::new();
    for (i, c) in kept.candidates.iter().enumerate() {
        let here = format!("{at}.try[{i}]");
        if c.model.trim().is_empty() {
            problems.push(format!("{here}: `model` is empty"));
        }
        check_model(&here, &c.provider, &c.model, Use::Llm, &known, problems);
        candidates.push(Candidate {
            provider: c.provider.clone(),
            model: c.model.clone(),
        });
    }
    DirectAdapter {
        fallback: Fallback {
            candidates,
            when_none: kept.when_none,
        },
        max_tokens: kept.max_tokens,
    }
}

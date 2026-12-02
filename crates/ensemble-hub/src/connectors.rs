//! The hub's `connectors` module: multi-purpose external platforms (Telegram
//! bot, Google, Microsoft 365) wired into Ensemble's four integration points:
//!
//! 1. **Account linking** (`people`): proving ownership of an outside account
//!    via single-use challenges (`/link <code>` or OAuth) and suggesting links.
//! 2. **Notices**: delivering task questions, assignment choices, completions
//!    and reminders to a person's verified external identities.
//! 3. **Knowledge intake**: pulling messages through a connector's
//!    [`ensemble_knowledge::intake::Feed`] into the knowledge base's
//!    `intake_filter`.
//! 4. **Interactive commands**: running `/recall`, `/share`, `/tasks`, `/task`
//!    and `/answer` on behalf of a verified linked person, strictly enforcing
//!    their account's role permissions.
//!
//! Concrete platform drivers (Telegram Bot API, Google OAuth/Gmail/Calendar,
//! Microsoft 365 Graph) plug into [`ConnectorDriver`]; configured connectors
//! without a platform driver yet report their state (`disabled`,
//! `missing_secret`, or `awaiting_driver`) so admins can configure and inspect
//! them today.

use crate::board::{Asker, TaskService};
use crate::people::{Identity, People};
use crate::users::{Roles, Status as UserStatus, Users};
use ensemble_config::{Connector, ConnectorCapabilities, Permission};
use ensemble_core::time::utc;
use ensemble_knowledge::intake::{Feed, Taken};
use ensemble_knowledge::{Memory, Visibility};
use ensemble_link::protocol::{TASK_ANSWER, TASK_CREATE, TASK_PROJECTS, TASKS};
use ensemble_store::{self as store, Value as Sql};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

/// SQLite schema for `<hub>/connectors/database.db`.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS notice_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at TEXT NOT NULL,
    user TEXT NOT NULL,
    connector TEXT NOT NULL,
    platform TEXT NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    ref_id TEXT,
    status TEXT NOT NULL,
    error TEXT
);
";

/// Maximum rows kept in `notice_log`.
const MAX_NOTICE_LOG: i64 = 500;

/// What kind of outbound notice is being delivered to a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NoticeKind {
    TaskQuestion,
    TaskNeedsChoice,
    TaskDone,
    TaskFailed,
    Reminder,
    System,
}

impl NoticeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NoticeKind::TaskQuestion => "task-question",
            NoticeKind::TaskNeedsChoice => "task-needs-choice",
            NoticeKind::TaskDone => "task-done",
            NoticeKind::TaskFailed => "task-failed",
            NoticeKind::Reminder => "reminder",
            NoticeKind::System => "system",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "task-question" => Some(NoticeKind::TaskQuestion),
            "task-needs-choice" => Some(NoticeKind::TaskNeedsChoice),
            "task-done" => Some(NoticeKind::TaskDone),
            "task-failed" => Some(NoticeKind::TaskFailed),
            "reminder" => Some(NoticeKind::Reminder),
            "system" => Some(NoticeKind::System),
            _ => None,
        }
    }
}

/// An outbound notification for a hub user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub kind: NoticeKind,
    pub title: String,
    pub body: String,
    pub ref_id: Option<String>,
}

/// Per-connector outcome of delivering a [`Notice`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryResult {
    pub connector: String,
    pub platform: String,
    pub external_id: String,
    pub delivered: bool,
    pub error: Option<String>,
}

/// One persisted row from `notice_log`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticeRecord {
    pub id: i64,
    pub at: String,
    pub user: String,
    pub connector: String,
    pub platform: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub ref_id: Option<String>,
    pub status: String,
    pub error: Option<String>,
}

/// Runtime status reported by a [`ConnectorDriver`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverStatus {
    pub name: String,
    pub kind: String,
    pub platform: String,
    pub enabled: bool,
    pub capabilities: ConnectorCapabilities,
    pub has_secret: bool,
    /// `ready`, `disabled`, `missing_secret`, `awaiting_driver`, or `error`.
    pub state: String,
    pub detail: Option<String>,
    pub poll_seconds: u32,
    pub last_poll: Option<String>,
    pub last_error: Option<String>,
    pub notices_sent: u64,
    pub intake_shared: u64,
    pub commands_handled: u64,
}

/// Reply returned to an external user after an inbound command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandReply {
    pub ok: bool,
    pub text: String,
}

/// Platform driver implemented by Telegram, Google, Microsoft 365, and test
/// connectors.
pub trait ConnectorDriver: Send + Sync {
    /// Configured connector name.
    fn name(&self) -> &str;
    /// Setting type (`telegram`, `google`, `microsoft365`, …).
    fn kind_name(&self) -> &str;
    /// Canonical `people` platform (`telegram`, `google`, `microsoft`, …).
    fn platform(&self) -> &str;
    /// Whether this connector is currently enabled.
    fn enabled(&self) -> bool;
    /// Enabled hub capabilities.
    fn capabilities(&self) -> ConnectorCapabilities;
    /// Poll interval in seconds.
    fn poll_seconds(&self) -> u32;
    /// Whether a secret value is currently resolved (or not needed).
    fn has_secret(&self) -> bool;
    /// Current runtime status (`state`, optional `detail`).
    fn state(&self) -> (&'static str, Option<String>);
    /// Deliver an outbound notice to `external_id` on this platform.
    fn send_notice(&self, external_id: &str, notice: &Notice) -> Result<(), String>;
    /// Optional knowledge intake feed drained by the hub's intake filter.
    fn intake_feed(&self) -> Option<&dyn Feed> {
        None
    }
    /// One background poll tick (pull inbound updates, dispatch commands/links).
    fn poll(&self, _runtime: &ConnectorRuntime<'_>) -> Result<(), String> {
        Ok(())
    }
}

/// Placeholder driver for configured platform connectors whose external API
/// transport is not wired yet.
struct ConfiguredDriver {
    name: String,
    config: Connector,
}

impl ConnectorDriver for ConfiguredDriver {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind_name(&self) -> &str {
        self.config.kind.kind_name()
    }

    fn platform(&self) -> &str {
        self.config.kind.platform()
    }

    fn enabled(&self) -> bool {
        self.config.enabled
    }

    fn capabilities(&self) -> ConnectorCapabilities {
        self.config.capabilities
    }

    fn poll_seconds(&self) -> u32 {
        self.config.poll_seconds
    }

    fn has_secret(&self) -> bool {
        self.config.secret.is_some()
    }

    fn state(&self) -> (&'static str, Option<String>) {
        if !self.config.enabled {
            return ("disabled", Some("Connector is disabled.".into()));
        }
        if self.config.secret.is_none() {
            let var = self
                .config
                .secret_env
                .as_deref()
                .unwrap_or("a secret");
            return (
                "missing_secret",
                Some(format!("Secret ({var}) is not set yet.")),
            );
        }
        (
            "awaiting_driver",
            Some(format!(
                "Configured for {} ({}); platform transport is not wired yet.",
                self.kind_name(),
                self.platform()
            )),
        )
    }

    fn send_notice(&self, _external_id: &str, _notice: &Notice) -> Result<(), String> {
        let (state, detail) = self.state();
        Err(detail.unwrap_or_else(|| format!("connector '{}' is {state}", self.name)))
    }
}

/// Per-driver live telemetry tracked by [`Manager`].
struct Slot {
    driver: Arc<dyn ConnectorDriver>,
    last_poll: Mutex<Option<String>>,
    last_error: Mutex<Option<String>>,
    next_poll: Mutex<Instant>,
    notices_sent: AtomicU64,
    intake_shared: AtomicU64,
    commands_handled: AtomicU64,
}

impl Slot {
    fn new(driver: Arc<dyn ConnectorDriver>) -> Self {
        Slot {
            driver,
            last_poll: Mutex::new(None),
            last_error: Mutex::new(None),
            next_poll: Mutex::new(Instant::now()),
            notices_sent: AtomicU64::new(0),
            intake_shared: AtomicU64::new(0),
            commands_handled: AtomicU64::new(0),
        }
    }

    fn status(&self) -> DriverStatus {
        let (state, detail) = self.driver.state();
        let last_error = self
            .last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let effective_state = if state == "ready" && last_error.is_some() {
            "error"
        } else {
            state
        };
        DriverStatus {
            name: self.driver.name().to_string(),
            kind: self.driver.kind_name().to_string(),
            platform: self.driver.platform().to_string(),
            enabled: self.driver.enabled(),
            capabilities: self.driver.capabilities(),
            has_secret: self.driver.has_secret(),
            state: effective_state.to_string(),
            detail,
            poll_seconds: self.driver.poll_seconds(),
            last_poll: self
                .last_poll
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            last_error,
            notices_sent: self.notices_sent.load(Ordering::Relaxed),
            intake_shared: self.intake_shared.load(Ordering::Relaxed),
            commands_handled: self.commands_handled.load(Ordering::Relaxed),
        }
    }
}

/// Services exposed to a [`ConnectorDriver`] when handling inbound linking,
/// commands, or suggestions.
pub struct ConnectorRuntime<'a> {
    core_dir: &'a Path,
    roles: &'a RwLock<Roles>,
    memory: &'a Memory,
    tasks: Option<&'a dyn TaskService>,
    manager: &'a Manager,
}

impl<'a> ConnectorRuntime<'a> {
    /// Complete a `/link <code>` or OAuth linking flow for an external account.
    pub fn complete_link(
        &self,
        connector: &str,
        platform: &str,
        code: &str,
        external_id: &str,
        handle: Option<&str>,
    ) -> Result<Identity, String> {
        let slot = self
            .manager
            .slot(connector)
            .ok_or_else(|| format!("unknown connector '{connector}'"))?;
        if !slot.driver.enabled() || !slot.driver.capabilities().linking {
            return Err(format!(
                "connector '{connector}' does not accept account linking"
            ));
        }
        People::new(self.core_dir)
            .complete_challenge(code, platform, connector, external_id, handle)
            .map_err(|e| e.to_string())
    }

    /// Record an unverified suggestion for `user` to confirm later.
    pub fn suggest_link(
        &self,
        user: &str,
        platform: &str,
        external_id: &str,
        handle: Option<&str>,
    ) -> Result<Identity, String> {
        People::new(self.core_dir)
            .suggest_identity(user, platform, external_id, handle)
            .map_err(|e| e.to_string())
    }

    /// Handle one inbound message/command from `(platform, external_id)` arriving
    /// on `connector`.
    ///
    /// `/link <code>` works before the account is linked (when `linking` is
    /// enabled). Every other command requires `commands` enabled on the
    /// connector, a **verified** identity in [`People`], an active account, and
    /// the corresponding role [`Permission`].
    pub fn handle_command(
        &self,
        connector: &str,
        platform: &str,
        external_id: &str,
        handle: Option<&str>,
        raw_text: &str,
    ) -> CommandReply {
        let Some(slot) = self.manager.slot(connector) else {
            return CommandReply {
                ok: false,
                text: format!("Unknown connector '{connector}'."),
            };
        };
        if !slot.driver.enabled() {
            return CommandReply {
                ok: false,
                text: format!("Connector '{connector}' is disabled."),
            };
        }
        let text = raw_text.trim();
        let Some((cmd, rest)) = split_command(text) else {
            return CommandReply {
                ok: false,
                text: "Send a command starting with `/` (try `/help`).".into(),
            };
        };

        // `/link <code>` is allowed before the sender has a verified identity.
        if cmd == "/link" {
            if !slot.driver.capabilities().linking {
                return CommandReply {
                    ok: false,
                    text: "Account linking is disabled on this connector.".into(),
                };
            }
            let code = rest.trim();
            if code.is_empty() {
                return CommandReply {
                    ok: false,
                    text: "Usage: `/link <code>` (make a code on your Account page in Ensemble)."
                        .into(),
                };
            }
            return match self.complete_link(connector, platform, code, external_id, handle) {
                Ok(id) => {
                    slot.commands_handled.fetch_add(1, Ordering::Relaxed);
                    CommandReply {
                        ok: true,
                        text: format!(
                            "Linked your {} account to Ensemble user '{}'.",
                            id.platform, id.user
                        ),
                    }
                }
                Err(e) => CommandReply { ok: false, text: e },
            };
        }

        if !slot.driver.capabilities().commands {
            return CommandReply {
                ok: false,
                text: "Interactive commands are disabled on this connector.".into(),
            };
        }

        let people = People::new(self.core_dir);
        let verified = match people.find_verified(platform, external_id) {
            Ok(Some(id)) => id,
            Ok(None) => {
                return CommandReply {
                    ok: false,
                    text: "Your account is not linked yet. Make a linking code on your Account page in Ensemble and send `/link <code>`."
                        .into(),
                };
            }
            Err(e) => {
                return CommandReply {
                    ok: false,
                    text: format!("Could not check your account: {e}"),
                };
            }
        };

        let users = match Users::load(self.core_dir) {
            Ok(u) => u,
            Err(e) => {
                return CommandReply {
                    ok: false,
                    text: format!("Could not load hub accounts: {e}"),
                };
            }
        };
        let Some(user) = users
            .get(&verified.user)
            .filter(|u| u.status == UserStatus::Active)
        else {
            return CommandReply {
                ok: false,
                text: "Your Ensemble account is not active.".into(),
            };
        };
        let roles = self.roles.read().unwrap_or_else(|e| e.into_inner()).clone();
        let perms = roles.get(&user.role).cloned().unwrap_or_default();
        let has = |p: Permission| perms.contains(&p);

        slot.commands_handled.fetch_add(1, Ordering::Relaxed);

        match cmd {
            "/help" => {
                let mut lines = vec![format!("Signed in as {} ({}). Commands:", user.name, user.role)];
                if has(Permission::Recall) {
                    lines.push("  /recall <topic> — search notes you may see".into());
                }
                if has(Permission::Share) {
                    lines.push(
                        "  /share [--hub] <title> :: <text> — share knowledge into the vault"
                            .into(),
                    );
                }
                if has(Permission::Tasks) {
                    lines.push("  /tasks [project] — list projects or tasks".into());
                    lines.push(
                        "  /task <project> <title> :: <what to do> — create a task".into(),
                    );
                    lines.push(
                        "  /answer <project> <task-id> <reply> — answer a waiting task question"
                            .into(),
                    );
                }
                CommandReply {
                    ok: true,
                    text: lines.join("\n"),
                }
            }
            "/recall" => {
                if !has(Permission::Recall) {
                    return denied("recall");
                }
                let query = rest.trim();
                if query.is_empty() {
                    return CommandReply {
                        ok: false,
                        text: "Usage: `/recall <topic>`".into(),
                    };
                }
                CommandReply {
                    ok: true,
                    text: self.memory.recall_as(&user.name, query),
                }
            }
            "/share" => {
                if !has(Permission::Share) {
                    return denied("share");
                }
                let (visibility, payload) = if let Some(after) = rest.strip_prefix("--hub") {
                    if after.is_empty() || after.starts_with(char::is_whitespace) {
                        (Visibility::Hub, after.trim())
                    } else {
                        (Visibility::Private, rest.trim())
                    }
                } else {
                    (Visibility::Private, rest.trim())
                };
                let Some((title, body)) = split_title_body(payload) else {
                    return CommandReply {
                        ok: false,
                        text: "Usage: `/share [--hub] <title> :: <text>` (or put the title on the first line and the text below)."
                            .into(),
                    };
                };
                match self
                    .memory
                    .share_as(&user.name, Some(connector), None, visibility, title, body)
                {
                    Ok(share) => CommandReply {
                        ok: true,
                        text: format!("Shared as {} ({}).", share.id, visibility.as_str()),
                    },
                    Err(e) => CommandReply { ok: false, text: e },
                }
            }
            "/tasks" => {
                if !has(Permission::Tasks) {
                    return denied("tasks");
                }
                let Some(tasks) = self.tasks else {
                    return CommandReply {
                        ok: false,
                        text: "Tasks are not enabled on this hub.".into(),
                    };
                };
                let project = rest.trim();
                let asker = self.asker(&user.name);
                if project.is_empty() {
                    match tasks.handle(&asker, TASK_PROJECTS, &json!({})) {
                        Ok(val) => {
                            let items: Vec<String> = val["projects"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|p| {
                                    format!(
                                        "- {} ({})",
                                        p["project"].as_str().unwrap_or(""),
                                        p["tasks"].as_u64().unwrap_or(0)
                                    )
                                })
                                .collect();
                            CommandReply {
                                ok: true,
                                text: if items.is_empty() {
                                    "You have no tasks yet.".into()
                                } else {
                                    format!("Your projects:\n{}", items.join("\n"))
                                },
                            }
                        }
                        Err(e) => CommandReply { ok: false, text: e },
                    }
                } else {
                    match tasks.handle(&asker, TASKS, &json!({ "project": project })) {
                        Ok(val) => {
                            let items: Vec<String> = val["tasks"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|t| {
                                    let id = t["ticket"]["id"].as_str().unwrap_or("");
                                    let title = t["ticket"]["title"].as_str().unwrap_or("");
                                    let state = t["status"].as_str().unwrap_or("open");
                                    format!("- {id} [{state}]: {title}")
                                })
                                .collect();
                            CommandReply {
                                ok: true,
                                text: if items.is_empty() {
                                    format!("No tasks in {project}.")
                                } else {
                                    format!("Tasks in {project}:\n{}", items.join("\n"))
                                },
                            }
                        }
                        Err(e) => CommandReply { ok: false, text: e },
                    }
                }
            }
            "/task" => {
                if !has(Permission::Tasks) {
                    return denied("tasks");
                }
                let Some(tasks) = self.tasks else {
                    return CommandReply {
                        ok: false,
                        text: "Tasks are not enabled on this hub.".into(),
                    };
                };
                let mut parts = rest.trim().splitn(2, char::is_whitespace);
                let project = parts.next().unwrap_or("").trim();
                let remainder = parts.next().unwrap_or("").trim();
                let Some((title, body)) = split_title_body(remainder) else {
                    return CommandReply {
                        ok: false,
                        text: "Usage: `/task <project> <title> :: <what to do>`".into(),
                    };
                };
                if project.is_empty() {
                    return CommandReply {
                        ok: false,
                        text: "Usage: `/task <project> <title> :: <what to do>`".into(),
                    };
                }
                let asker = self.asker(&user.name);
                let args = json!({
                    "project": project,
                    "title": title,
                    "task": body,
                    "definition_of_done": "Complete what was asked and summarize the outcome.",
                });
                let ticket = match crate::mcp::ticket(&args, "/task") {
                    Ok(t) => t,
                    Err(e) => return CommandReply { ok: false, text: e },
                };
                match tasks.handle(
                    &asker,
                    TASK_CREATE,
                    &json!({ "project": project, "ticket": ticket }),
                ) {
                    Ok(val) => CommandReply {
                        ok: true,
                        text: format!(
                            "Created task {} in {}.",
                            val["id"].as_str().unwrap_or(""),
                            project
                        ),
                    },
                    Err(e) => CommandReply { ok: false, text: e },
                }
            }
            "/answer" => {
                if !has(Permission::Tasks) {
                    return denied("tasks");
                }
                let Some(tasks) = self.tasks else {
                    return CommandReply {
                        ok: false,
                        text: "Tasks are not enabled on this hub.".into(),
                    };
                };
                let mut parts = rest.trim().splitn(3, char::is_whitespace);
                let project = parts.next().unwrap_or("").trim();
                let id = parts.next().unwrap_or("").trim();
                let answer = parts.next().unwrap_or("").trim();
                if project.is_empty() || id.is_empty() || answer.is_empty() {
                    return CommandReply {
                        ok: false,
                        text: "Usage: `/answer <project> <task-id> <reply>`".into(),
                    };
                }
                let asker = self.asker(&user.name);
                match tasks.handle(
                    &asker,
                    TASK_ANSWER,
                    &json!({ "project": project, "id": id, "text": answer }),
                ) {
                    Ok(_) => CommandReply {
                        ok: true,
                        text: format!("Answered {id} in {project}."),
                    },
                    Err(e) => CommandReply { ok: false, text: e },
                }
            }
            other => CommandReply {
                ok: false,
                text: format!("Unknown command '{other}'. Send `/help` to list commands."),
            },
        }
    }

    fn asker<'b>(&'b self, user: &'b str) -> Asker<'b> {
        Asker {
            user,
            workers: &|_| Vec::new(),
            accounts: &|_| Ok(()),
        }
    }
}

fn denied(permission: &str) -> CommandReply {
    CommandReply {
        ok: false,
        text: format!("Your role does not allow `{permission}`."),
    }
}

fn split_command(text: &str) -> Option<(&str, &str)> {
    if !text.starts_with('/') {
        return None;
    }
    let split_at = text
        .find(char::is_whitespace)
        .unwrap_or(text.len());
    let raw_cmd = &text[..split_at];
    // Strip optional Telegram `@botname` suffix from commands (`/recall@mybot`).
    let cmd = raw_cmd.split('@').next().unwrap_or(raw_cmd);
    let rest = text[split_at..].trim_start();
    Some((cmd, rest))
}

fn split_title_body(input: &str) -> Option<(&str, &str)> {
    if let Some((t, b)) = input.split_once("::") {
        let (t, b) = (t.trim(), b.trim());
        if !t.is_empty() && !b.is_empty() {
            return Some((t, b));
        }
    }
    if let Some((t, b)) = input.split_once('\n') {
        let (t, b) = (t.trim(), b.trim());
        if !t.is_empty() && !b.is_empty() {
            return Some((t, b));
        }
    }
    None
}

/// Coordinates all configured connectors for a running hub.
pub struct Manager {
    core_dir: PathBuf,
    connectors_dir: PathBuf,
    drivers: RwLock<BTreeMap<String, Arc<Slot>>>,
    roles: RwLock<Roles>,
}

impl Manager {
    /// Create a connector manager backed by `core_dir` (for `people` & `users`)
    /// and `connectors_dir` (for `notice_log` and module state).
    pub fn new(core_dir: &Path, connectors_dir: &Path, roles: Roles) -> Self {
        Manager {
            core_dir: core_dir.to_path_buf(),
            connectors_dir: connectors_dir.to_path_buf(),
            drivers: RwLock::new(BTreeMap::new()),
            roles: RwLock::new(roles),
        }
    }

    /// Update roles when hub settings change live.
    pub fn apply_roles(&self, roles: Roles) {
        *self.roles.write().unwrap_or_else(|e| e.into_inner()) = roles;
    }

    /// Rebuild configured connectors from `settings`. Any custom drivers
    /// registered directly with [`Self::register_driver`] are replaced when
    /// their name appears in `settings`, and removed if absent.
    pub fn apply(&self, settings: &BTreeMap<String, Connector>) {
        let mut map = BTreeMap::new();
        for (name, cfg) in settings {
            let driver = build_driver(name, cfg);
            map.insert(name.clone(), Arc::new(Slot::new(driver)));
        }
        *self.drivers.write().unwrap_or_else(|e| e.into_inner()) = map;
    }

    /// Plug in a custom [`ConnectorDriver`] (for future platform transports or
    /// tests).
    pub fn register_driver(&self, driver: Arc<dyn ConnectorDriver>) {
        let name = driver.name().to_string();
        self.drivers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name, Arc::new(Slot::new(driver)));
    }

    fn slot(&self, name: &str) -> Option<Arc<Slot>> {
        self.drivers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
    }

    /// Snapshot runtime status of every registered connector.
    pub fn statuses(&self) -> Vec<DriverStatus> {
        self.drivers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|s| s.status())
            .collect()
    }

    /// Platforms & connector names currently enabled for account linking or
    /// notices (safe to show to any signed-in user on their Account page).
    pub fn available(&self) -> Vec<Value> {
        self.statuses()
            .into_iter()
            .filter(|s| s.enabled)
            .map(|s| {
                json!({
                    "name": s.name,
                    "kind": s.kind,
                    "platform": s.platform,
                    "capabilities": s.capabilities,
                    "state": s.state,
                })
            })
            .collect()
    }

    /// Deliver `notice` to every enabled notice-capable connector where `user`
    /// has a **verified** identity, recording every attempt in `notice_log`.
    pub fn notify(&self, user: &str, notice: &Notice) -> Result<Vec<DeliveryResult>, String> {
        let verified = People::new(&self.core_dir)
            .verified_identities(user)
            .map_err(|e| e.to_string())?;
        let slots: Vec<Arc<Slot>> = self
            .drivers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        let mut results = Vec::new();
        for slot in slots {
            if !slot.driver.enabled() || !slot.driver.capabilities().notices {
                continue;
            }
            let platform = slot.driver.platform();
            for id in verified.iter().filter(|i| i.platform == platform) {
                let res = slot.driver.send_notice(&id.external_id, notice);
                let (delivered, error) = match res {
                    Ok(()) => {
                        slot.notices_sent.fetch_add(1, Ordering::Relaxed);
                        (true, None)
                    }
                    Err(e) => {
                        *slot.last_error.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(e.clone());
                        (false, Some(e))
                    }
                };
                let _ = self.log_notice(
                    user,
                    slot.driver.name(),
                    platform,
                    notice,
                    if delivered { "sent" } else { "failed" },
                    error.as_deref(),
                );
                results.push(DeliveryResult {
                    connector: slot.driver.name().to_string(),
                    platform: platform.to_string(),
                    external_id: id.external_id.clone(),
                    delivered,
                    error,
                });
            }
        }
        Ok(results)
    }

    /// Recent notice delivery attempts, newest first. When `user` is `Some`,
    /// filtered to that account.
    pub fn recent_notices(
        &self,
        user: Option<&str>,
        limit: usize,
    ) -> Result<Vec<NoticeRecord>, String> {
        let limit = limit.clamp(1, 200) as i64;
        let user = user.map(str::to_string);
        let rows = store::with(&self.connectors_dir, SCHEMA, async |c| match user {
            Some(u) => {
                store::rows(
                    c,
                    "SELECT id, at, user, connector, platform, kind, title, body, ref_id, status, error
                     FROM notice_log WHERE user = ?1 ORDER BY id DESC LIMIT ?2",
                    vec![Sql::Text(u), Sql::Integer(limit)],
                )
                .await
            }
            None => {
                store::rows(
                    c,
                    "SELECT id, at, user, connector, platform, kind, title, body, ref_id, status, error
                     FROM notice_log ORDER BY id DESC LIMIT ?1",
                    vec![Sql::Integer(limit)],
                )
                .await
            }
        })?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                let id = match r[0] {
                    Sql::Integer(n) => n,
                    _ => return None,
                };
                Some(NoticeRecord {
                    id,
                    at: store::text(&r[1])?,
                    user: store::text(&r[2])?,
                    connector: store::text(&r[3])?,
                    platform: store::text(&r[4])?,
                    kind: store::text(&r[5])?,
                    title: store::text(&r[6])?,
                    body: store::text(&r[7])?,
                    ref_id: store::text(&r[8]),
                    status: store::text(&r[9])?,
                    error: store::text(&r[10]),
                })
            })
            .collect())
    }

    fn log_notice(
        &self,
        user: &str,
        connector: &str,
        platform: &str,
        notice: &Notice,
        status: &str,
        error: Option<&str>,
    ) -> Result<(), String> {
        let at = utc(SystemTime::now());
        store::with(&self.connectors_dir, SCHEMA, async |c| {
            store::transaction(
                c,
                vec![
                    (
                        "INSERT INTO notice_log (at, user, connector, platform, kind, title, body, ref_id, status, error)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        vec![
                            Sql::Text(at),
                            Sql::Text(user.to_string()),
                            Sql::Text(connector.to_string()),
                            Sql::Text(platform.to_string()),
                            Sql::Text(notice.kind.as_str().to_string()),
                            Sql::Text(notice.title.clone()),
                            Sql::Text(notice.body.clone()),
                            notice
                                .ref_id
                                .as_deref()
                                .map_or(Sql::Null, |s| Sql::Text(s.to_string())),
                            Sql::Text(status.to_string()),
                            error.map_or(Sql::Null, |s| Sql::Text(s.to_string())),
                        ],
                    ),
                    (
                        "DELETE FROM notice_log WHERE id NOT IN (SELECT id FROM notice_log ORDER BY id DESC LIMIT ?1)",
                        vec![Sql::Integer(MAX_NOTICE_LOG)],
                    ),
                ],
            )
            .await
        })
    }

    /// Build a [`ConnectorRuntime`] bound to the hub's services.
    pub fn runtime<'a>(
        &'a self,
        memory: &'a Memory,
        tasks: Option<&'a dyn TaskService>,
    ) -> ConnectorRuntime<'a> {
        ConnectorRuntime {
            core_dir: &self.core_dir,
            roles: &self.roles,
            memory,
            tasks,
            manager: self,
        }
    }

    /// Run one poll + intake pass across every due enabled connector.
    pub fn poll_once(
        &self,
        memory: &Memory,
        tasks: Option<&dyn TaskService>,
        force: bool,
        say: &(dyn Fn(&str) + Sync),
    ) {
        let slots: Vec<Arc<Slot>> = self
            .drivers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        let runtime = self.runtime(memory, tasks);
        let now = Instant::now();
        for slot in slots {
            if !slot.driver.enabled() {
                continue;
            }
            if !force {
                let due = *slot.next_poll.lock().unwrap_or_else(|e| e.into_inner());
                if now < due {
                    continue;
                }
            }
            let interval = Duration::from_secs(u64::from(slot.driver.poll_seconds().max(1)));
            *slot.next_poll.lock().unwrap_or_else(|e| e.into_inner()) = now + interval;
            *slot.last_poll.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(utc(SystemTime::now()));

            let mut poll_err: Option<String> = None;
            if let Err(e) = slot.driver.poll(&runtime) {
                say(&format!("connector {}: poll failed: {e}", slot.driver.name()));
                poll_err = Some(e);
            }
            if slot.driver.capabilities().intake
                && let Some(feed) = slot.driver.intake_feed()
            {
                match memory.take(feed) {
                    Ok(Taken::Shared { share, messages }) => {
                        slot.intake_shared.fetch_add(1, Ordering::Relaxed);
                        say(&format!(
                            "connector {}: intake kept {messages} messages as share {share}",
                            slot.driver.name()
                        ));
                    }
                    Ok(Taken::Idle | Taken::Nothing { .. }) => {}
                    Ok(Taken::Waiting(why)) => {
                        say(&format!(
                            "connector {}: intake waiting: {why}",
                            slot.driver.name()
                        ));
                    }
                    Ok(Taken::Dropped { messages, why }) => {
                        say(&format!(
                            "connector {}: intake dropped {messages} messages: {why}",
                            slot.driver.name()
                        ));
                    }
                    Err(e) => {
                        say(&format!(
                            "connector {}: intake failed: {e}",
                            slot.driver.name()
                        ));
                        poll_err = Some(e);
                    }
                }
            }
            *slot.last_error.lock().unwrap_or_else(|e| e.into_inner()) = poll_err;
        }
    }

    /// Background loop run by `ensemble-hub serve` until `stop` is set.
    pub fn work(
        &self,
        memory: &Memory,
        tasks: Option<&dyn TaskService>,
        stop: &AtomicBool,
        say: &(dyn Fn(&str) + Sync),
    ) {
        while !stop.load(Ordering::Relaxed) {
            self.poll_once(memory, tasks, false, say);
            for _ in 0..10 {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

fn build_driver(name: &str, cfg: &Connector) -> Arc<dyn ConnectorDriver> {
    Arc::new(ConfiguredDriver {
        name: name.to_string(),
        config: cfg.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::people::IdentityStatus;
    use ensemble_config::{HubSettings, ModelKind, ModelSetting, ModelsSetting, ProviderSetting, Tier, WhenNone};
    use ensemble_core::state::HubDir;
    use ensemble_core::workspace::testing::TempDir;
    use ensemble_knowledge::intake::Message;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// In-memory mock connector exercising linking, notices, intake & commands.
    struct MockDriver {
        name: String,
        platform: String,
        caps: ConnectorCapabilities,
        sent: Mutex<Vec<(String, Notice)>>,
        inbox: Mutex<Vec<Message>>,
        drained: Mutex<Vec<String>>,
    }

    impl MockDriver {
        fn new(name: &str, platform: &str, caps: ConnectorCapabilities) -> Self {
            MockDriver {
                name: name.into(),
                platform: platform.into(),
                caps,
                sent: Mutex::new(Vec::new()),
                inbox: Mutex::new(Vec::new()),
                drained: Mutex::new(Vec::new()),
            }
        }
    }

    impl Feed for MockDriver {
        fn name(&self) -> &str {
            &self.name
        }

        fn prompt(&self) -> Option<&str> {
            Some("never keep personal phone numbers")
        }

        fn messages(&self) -> Result<Vec<Message>, String> {
            Ok(self.inbox.lock().unwrap().clone())
        }

        fn done(&self, ids: &[String]) -> Result<(), String> {
            self.drained.lock().unwrap().extend(ids.iter().cloned());
            self.inbox.lock().unwrap().retain(|m| !ids.contains(&m.id));
            Ok(())
        }
    }

    impl ConnectorDriver for MockDriver {
        fn name(&self) -> &str {
            &self.name
        }
        fn kind_name(&self) -> &str {
            "telegram"
        }
        fn platform(&self) -> &str {
            &self.platform
        }
        fn enabled(&self) -> bool {
            true
        }
        fn capabilities(&self) -> ConnectorCapabilities {
            self.caps
        }
        fn poll_seconds(&self) -> u32 {
            5
        }
        fn has_secret(&self) -> bool {
            true
        }
        fn state(&self) -> (&'static str, Option<String>) {
            ("ready", None)
        }
        fn send_notice(&self, external_id: &str, notice: &Notice) -> Result<(), String> {
            self.sent
                .lock()
                .unwrap()
                .push((external_id.to_string(), notice.clone()));
            Ok(())
        }
        fn intake_feed(&self) -> Option<&dyn Feed> {
            Some(self)
        }
    }

    /// Tiny stub OpenAI-compatible HTTP server for testing `intake_filter`.
    fn stub_llm(answers: Vec<&'static str>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for answer in answers {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = json!({
                    "choices": [{ "message": { "content": answer } }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}/v1")
    }

    #[test]
    fn framework_handles_linking_commands_notices_and_intake_end_to_end() {
        let tmp = TempDir::new();
        let dir = HubDir::new(&tmp.0);
        // Two answers: 1st for COLLECT, 2nd for FILTER.
        let llm_url = stub_llm(vec![
            "Staging deploys move to Thursdays.",
            "Staging deploys move to Thursdays.",
        ]);
        let mut settings = HubSettings::starting("acme");
        settings.ann_pool.providers.insert(
            "local".into(),
            ProviderSetting::OpenAiCompatible {
                base_url: llm_url,
                api_key_env: None,
                timeout_seconds: 5,
                max_concurrent: 1,
            },
        );
        settings.ann_pool.add(
            "local",
            "small",
            ModelKind::Llm {
                tier: Tier::Small,
                context_window: None,
                tools: None,
                max_answer_tokens: None,
            },
        );
        settings.intake_filter = Some(ensemble_config::IntakeFilterSetting {
            models: ModelsSetting {
                candidates: vec![ModelSetting {
                    provider: "local".into(),
                    model: "small".into(),
                }],
                when_none: WhenNone::Wait,
                max_tokens: 200,
            },
            prompt: "salaries".into(),
        });
        let hub = settings
            .resolve(&dir, &BTreeMap::new())
            .unwrap();
        let memory = Memory::new(&hub, None);
        memory.vault().init().unwrap();
        memory
            .vault()
            .write_note(&ensemble_knowledge::Note {
                slug: "deploy-day".into(),
                kind: "decision".into(),
                title: "Deploy day".into(),
                tags: Vec::new(),
                audience: ensemble_knowledge::Audience::Hub,
                sources: vec!["s1".into()],
                shared_by: vec!["ana".into()],
                pipeline: 1,
                updated: "2026-11-12T00:00:00Z".into(),
                body: "Production deploys happen on Tuesdays.".into(),
                related: Vec::new(),
            })
            .unwrap();

        let mut users = Users::load(&dir.core()).unwrap();
        users.add("ana", "member", &hub.accounts.roles).unwrap();
        users.add("rex", "reader", &hub.accounts.roles).unwrap();
        users.save().unwrap();

        let tasks = crate::board::Service::new(&dir.tasks());
        let manager = Manager::new(&dir.core(), &dir.connectors(), hub.accounts.roles.clone());
        let driver = Arc::new(MockDriver::new(
            "tg",
            "telegram",
            ConnectorCapabilities {
                linking: true,
                notices: true,
                intake: true,
                commands: true,
            },
        ));
        manager.register_driver(driver.clone());
        let rt = manager.runtime(&memory, Some(&tasks));

        // Unlinked sender cannot run commands.
        let reply = rt.handle_command("tg", "telegram", "111", Some("@ana"), "/recall deploy");
        assert!(!reply.ok && reply.text.contains("not linked"), "{reply:?}");

        // Suggested (unverified) identity still cannot run commands or receive notices.
        let people = People::new(&dir.core());
        people
            .suggest_identity("ana", "telegram", "111", Some("@ana"))
            .unwrap();
        let reply = rt.handle_command("tg", "telegram", "111", Some("@ana"), "/recall deploy");
        assert!(!reply.ok, "suggested identity must not run commands");
        let notice = Notice {
            kind: NoticeKind::TaskDone,
            title: "Task done".into(),
            body: "All checks passed.".into(),
            ref_id: Some("shop/0001".into()),
        };
        assert!(manager.notify("ana", &notice).unwrap().is_empty());

        // Link Ana via `/link <code>`.
        let code = people.issue_challenge("ana", "telegram", Some("tg")).unwrap();
        let reply = rt.handle_command(
            "tg",
            "telegram",
            "111",
            Some("@ana"),
            &format!("/link {}", code.code),
        );
        assert!(reply.ok && reply.text.contains("ana"), "{reply:?}");

        // Now Ana can recall, share, create tasks, and answer tasks.
        let reply = rt.handle_command("tg", "telegram", "111", None, "/recall deploy");
        assert!(reply.ok && reply.text.contains("Tuesdays"), "{reply:?}");

        let reply = rt.handle_command(
            "tg",
            "telegram",
            "111",
            None,
            "/share --hub Staging :: Staging deploys on Mondays.",
        );
        assert!(reply.ok && reply.text.contains("(hub)"), "{reply:?}");

        let reply = rt.handle_command(
            "tg",
            "telegram",
            "111",
            None,
            "/task shop Add healthcheck :: Expose /healthz returning 200.",
        );
        assert!(reply.ok && reply.text.contains("0001-add-healthcheck"), "{reply:?}");

        let reply = rt.handle_command("tg", "telegram", "111", None, "/tasks shop");
        assert!(reply.ok && reply.text.contains("0001-add-healthcheck"), "{reply:?}");

        // Reader Rex (verified) can recall, but is refused /share and /task.
        people
            .add_identity(
                "rex",
                "telegram",
                "222",
                Some("@rex"),
                IdentityStatus::Verified,
                "admin:root",
            )
            .unwrap();
        assert!(rt.handle_command("tg", "telegram", "222", None, "/recall deploy").ok);
        let denied_share = rt.handle_command("tg", "telegram", "222", None, "/share T :: Body");
        assert!(!denied_share.ok && denied_share.text.contains("share"));
        let denied_task = rt.handle_command("tg", "telegram", "222", None, "/tasks");
        assert!(!denied_task.ok && denied_task.text.contains("tasks"));

        // Notices deliver to Ana's verified identity and appear in notice_log.
        let delivered = manager.notify("ana", &notice).unwrap();
        assert_eq!(delivered.len(), 1);
        assert!(delivered[0].delivered);
        assert_eq!(driver.sent.lock().unwrap().len(), 1);
        let log = manager.recent_notices(Some("ana"), 10).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].status, "sent");

        // Knowledge intake drains MockDriver's inbox through intake_filter into a hub share.
        let shares_before = memory.vault().shares().len();
        driver.inbox.lock().unwrap().push(Message {
            id: "m1".into(),
            from: "@ana".into(),
            at: "2026-12-01T10:00:00Z".into(),
            place: "#ops".into(),
            text: "Starting next week staging deploys move to Thursdays.".into(),
        });
        manager.poll_once(&memory, Some(&tasks), true, &|_| {});
        assert_eq!(memory.vault().shares().len(), shares_before + 1);
        assert_eq!(*driver.drained.lock().unwrap(), vec!["m1"]);

        // Telemetry reflects all activity.
        let st = manager.statuses();
        assert_eq!(st.len(), 1);
        assert_eq!(st[0].notices_sent, 1);
        assert_eq!(st[0].intake_shared, 1);
        assert!(st[0].commands_handled >= 5);
    }
}

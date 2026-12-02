//! What a worker and a hub server say to each other: JSON text frames over one
//! WebSocket the worker opens at [`PATH`] on the hub's port, saying the
//! [`VERSION`] it speaks and, once it has one, signed in with
//! `Authorization: Bearer <token>` when it connects.
//! A connection without a token may only sign in ([`LOGIN`], [`JOIN`]).
//!
//! - The worker asks: `{"id": 1, "method": "share", "params": {...}}`.
//! - The hub answers: `{"id": 1, "result": {...}}` or `{"id": 1, "error": "..."}`.
//! - The hub may also tell: `{"event": "...", "data": {...}}`, unasked.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The version of what is said here. The worker sends it as the
/// [`VERSION_HEADER`] of every link it opens, and a hub refuses one of
/// another version, or of none, before anything else.
pub const VERSION: u32 = 17;
/// The path of a worker's link on the hub's port.
pub const PATH: &str = "/link";
/// The header of the upgrade that carries the worker's [`VERSION`].
pub const VERSION_HEADER: &str = "ensemble-protocol";

/// Why a hub that speaks `hub` refuses a worker that speaks `worker`, or
/// named none, and which of the two to update.
pub fn mismatch(hub: u32, worker: Option<u32>) -> String {
    match worker {
        Some(worker) if worker > hub => {
            format!("this hub speaks link protocol {hub}, the worker {worker}: update ensemble-hub")
        }
        Some(worker) => format!(
            "this hub speaks link protocol {hub}, the worker {worker}: update ensemble-worker"
        ),
        None => format!(
            "this hub speaks link protocol {hub}, and the worker named none: update ensemble-worker"
        ),
    }
}

/// On a connection without a token: sign in with an account's password,
/// `{name, password, client}`, answered with `{name, token}`, a new access
/// token of the client's own, named after it, such as `worker laptop`.
/// Failed logins lock the name as they do anywhere.
pub const LOGIN: &str = "login";
/// On a connection without a token: join with a code made for an account,
/// `{code, client}`, answered as [`LOGIN`] is. The code is spent.
pub const JOIN: &str = "join";

/// Who the worker signed in as, what they may do, and the knowledge tools and
/// instructions their agent gets.
pub const HELLO: &str = "hello";
/// Keep knowledge in the organization vault: `{title, text, client, project}`.
pub const SHARE: &str = "share";
/// The notes about a topic: `{query}`.
pub const RECALL: &str = "recall";
/// Every note in the vault the signed-in account may see, with its links: `{}`.
pub const NOTES: &str = "notes";
/// One visible note, with its body, links and backlinks: `{slug}`.
pub const NOTE: &str = "note";
/// Every item waiting in `review/` the signed-in account may see: `{}`.
pub const REVIEWS: &str = "reviews";
/// One visible review item and its original share: `{share_id}`.
pub const REVIEW: &str = "review";
/// Dismiss one visible review item: `{share_id}`.
pub const REVIEW_DISMISS: &str = "review_dismiss";

/// The tasks the hub keeps for the signed-in account, by project (a working
/// folder's name). Each of these takes `{project, ...}` and needs the `tasks`
/// permission; `ensemble_tasks::board` says what each does.
///
/// Every task of the project: `{project}`, answered with `{tasks}`.
pub const TASKS: &str = "tasks";
/// One task, with its result and questions: `{project, id}`,
/// answered with `{task}`, null when there is none.
pub const TASK: &str = "task";
/// A new task: `{project, ticket}`, answered with `{id}`.
pub const TASK_CREATE: &str = "task_create";
/// Run a task the hub offers this worker, for a while: `{project, id, node,
/// seconds}`, answered with `{claimed}` and, when not, `{why}`. The worker
/// runs it on the assignment it was offered on, the task's `pick`.
pub const TASK_CLAIM: &str = "task_claim";
/// Keep running it: `{project, id, node, seconds}`, answered with `{renewal}`:
/// `kept`, `cancel` (someone cancelled it) or `lost` (another worker has it).
pub const TASK_RENEW: &str = "task_renew";
/// Stop running it, unfinished, for any worker to run again: `{project, id,
/// node}`.
pub const TASK_RELEASE: &str = "task_release";
/// How a run ended: `{project, id, node, end}`.
pub const TASK_FINISH: &str = "task_finish";
/// Answer the question a task asked: `{project, id, text}`.
pub const TASK_ANSWER: &str = "task_answer";
/// Give a task the gate its work must pass, or none: `{project, id, gate}`,
/// the gate `{command, timeout_seconds, attempts}` or null; not one that
/// runs or has ended. It confirms the gate of a task given to the account.
pub const TASK_GATE: &str = "task_gate";
/// Confirm the gate of a task another account gave this one, so its workers
/// take it: `{project, id}`.
pub const TASK_CONFIRM_GATE: &str = "task_confirm_gate";
/// Give a task to another account, whose workers then take it: `{project,
/// id, to}`, answered with `{id}`, its id among the tasks of `to`. Not one
/// that runs or has ended, nor one that waits for another or that another
/// waits for.
pub const TASK_REASSIGN: &str = "task_reassign";
/// Cancel a task: `{project, id}`, answered with `{cancel}`: `before` it
/// started, `running` (its worker stops it) or `ended` already.
pub const TASK_CANCEL: &str = "task_cancel";
/// The account's tasks, in every project, the hub offers this worker, each on
/// the assignment its `pick` names: `{worker}`, answered with `{tasks: [{project,
/// task}]}`. A worker looks for the projects it has no folder for among them.
pub const TASKS_WAITING: &str = "tasks_waiting";
/// Give a task back, for another worker: `{project, id, worker, why}`, such
/// as when this computer cannot reach its repository, or no longer has the
/// assignment it was offered on. Answered with `{blocked}`: whether no connected
/// worker that may take it is left to try. The hub chooses its assignment again,
/// without this worker.
pub const TASK_GIVE_BACK: &str = "task_give_back";
/// The projects the account has tasks in: `{}`, answered with `{projects:
/// [{project, tasks}]}`, each with how many tasks it has.
pub const TASK_PROJECTS: &str = "task_projects";
/// Choose the assignment of a task the decision models were not sure of (its
/// `pick` is `needs_choice`): `{project, id, assignment: {worker, harness,
/// model}}`, an assignment of one of the account's workers connected now. It is
/// kept with their decision, to learn from.
pub const TASK_CHOOSE: &str = "task_choose";
/// Every task method, for the server to pass on.
pub const TASK_METHODS: [&str; 16] = [
    TASKS,
    TASK,
    TASK_CREATE,
    TASK_CLAIM,
    TASK_RENEW,
    TASK_RELEASE,
    TASK_FINISH,
    TASK_ANSWER,
    TASK_GATE,
    TASK_CONFIRM_GATE,
    TASK_REASSIGN,
    TASK_CANCEL,
    TASKS_WAITING,
    TASK_GIVE_BACK,
    TASK_PROJECTS,
    TASK_CHOOSE,
];

/// This connection is a worker, said once it connects and again whenever its
/// pause state changes: `{name, version, paused, pause_note, harnesses:
/// [{harness, max_concurrent, models: [{model, provider, tier, context_window,
/// tools, abilities}]}], alone: [{model, provider, tier, context_window, tools,
/// abilities}], providers: {<name>: max_concurrent}}`, each of its harnesses
/// that may run, with how many runs it takes at once and the models it can
/// drive: a model of the ANN pool as `<provider>:<id>`, with its `provider`,
/// one of the harness's own by its id alone; the LLMs of its pool that may
/// answer a task alone, in one reply with no harness, each an assignment whose
/// harness is `alone`; and the most calls at once to each provider of its
/// pool. None when it runs no task. Answered with `{worker}`, its
/// `<owner>/<name>`.
pub const WORKER: &str = "worker";
/// How busy a worker is now, said after [`WORKER`] and again whenever it
/// changes: `{harnesses: {<harness>: runs}, providers: {<provider>: runs}}`,
/// the runs going on on each harness and holding a call of each provider.
/// Answered with `{}`.
pub const WORKER_BUSY: &str = "worker_busy";
/// The account's workers connected now: `{}`, answered with `{hub_version,
/// workers: [{worker, version, paused, pause_note, harnesses, alone,
/// providers, busy, models}]}`, each with what it runs on, as [`WORKER`] says,
/// how busy it is, as [`WORKER_BUSY`] says, and the models it shares,
/// `[{provider, id, kind}]`, as its relay socket offered them.
pub const WORKERS: &str = "workers";
/// An event the hub sends a connected worker to list its operations or run one
/// for its owner: `{call, kind, account, op?, input?}`, where `kind` is
/// `"operations"` or `"operate"`. Answered by the worker with
/// [`WORKER_RESULT`].
pub const WORKER_CALL: &str = "worker_call";
/// A worker's answer to a [`WORKER_CALL`] event: `{call, ok}` or `{call,
/// error}`, where `error` is an `ensemble_ops::Error` as JSON.
pub const WORKER_RESULT: &str = "worker_result";

/// The most a WebSocket message may be: a model call's request, and some
/// room.
pub const MAX_MESSAGE: usize = 24 * 1024 * 1024;

/// What the link's WebSockets accept, on both ends.
pub fn socket_config() -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE))
}

/// Something the hub tells a worker unasked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub event: String,
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Reply {
    pub fn ok(id: u64, result: Value) -> Reply {
        Reply {
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: u64, error: impl Into<String>) -> Reply {
        Reply {
            id,
            result: None,
            error: Some(error.into()),
        }
    }
}

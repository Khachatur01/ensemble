//! The operations only the running hub answers, for an account, for
//! itself: its tasks, its knowledge and the workers that work for it. Each
//! is the link's request of the same kind, asked of the running hub
//! ([`HubContext::ask`]), as MCP's tools are, so the link, MCP, the REST API
//! and the web UI cannot differ.
//!
//! | Operation | The link's request | Permission |
//! |---|---|---|
//! | `task.projects` | `task_projects` | `tasks` |
//! | `task.list`, `task.show`, `task.create` | `tasks`, `task`, `task_create` | `tasks` |
//! | `task.answer`, `task.gate`, `task.cancel` | `task_answer`, `task_gate`, `task_cancel` | `tasks` |
//! | `task.reassign`, `task.confirm-gate` | `task_reassign`, `task_confirm_gate` | `tasks` |
//! | `task.choose` | `task_choose` | `tasks` |
//! | `worker.list` | `workers` | `tasks` |
//! | `knowledge.share` | `share` | `share` |
//! | `knowledge.find` | `recall` | `recall` |

use crate::accounts::HubContext;
use ensemble_link::protocol::{
    NOTE, NOTES, RECALL, REVIEW, REVIEW_DISMISS, REVIEWS, SHARE, TASK, TASK_ANSWER, TASK_CANCEL,
    TASK_CHOOSE, TASK_CONFIRM_GATE, TASK_CREATE, TASK_GATE, TASK_PROJECTS, TASK_REASSIGN, TASKS,
    WORKERS,
};
use ensemble_ops::{Access, Caller, Error, Field, Kind, Operation, Spec, operation};
use serde::Deserialize;
use serde_json::{Value, json};

/// Who may ask: an account, for itself; the running hub checks the permission
/// each needs, as it does on the link.
const SIGNED: Access = Access::Signed;

const PROJECT: Field = Field::text(
    "project",
    "The project: the name of its repository's folder, such as shop.",
)
.required();
const ID: Field = Field::text("id", "The task's id, such as T7.").required();
const ON_PROJECT: &[Field] = &[PROJECT];
const ON_TASK: &[Field] = &[PROJECT, ID];
const ANSWER: &[Field] = &[
    PROJECT,
    ID,
    Field::text("text", "The answer to the question the task asked.").required(),
];
/// A task's gate, as three fields a form shows: no command for none.
const GATE_COMMAND: Field = Field::text(
    "gate",
    "A shell command its work must pass, run in its working directory after the run is done; exit status 0 passes.",
);
const GATE_TIMEOUT: Field = Field::new(
    "gate_timeout_seconds",
    Kind::Number,
    "Seconds the gate may run before it counts as failed, at least 1.",
);
const GATE_ATTEMPTS: Field = Field::new(
    "gate_attempts",
    Kind::Number,
    "How many runs it gets to pass the gate, at least 1.",
);
const SET_GATE: &[Field] = &[PROJECT, ID, GATE_COMMAND, GATE_TIMEOUT, GATE_ATTEMPTS];
const REASSIGN: &[Field] = &[
    PROJECT,
    ID,
    Field::text(
        "to",
        "The account to give it to: its workers take it, once it confirms the task's gate.",
    )
    .required(),
];
const CHOOSE: &[Field] = &[
    PROJECT,
    ID,
    Field::text("worker", "The worker of yours to run it, connected now.").required(),
    Field::text("harness", "The harness of that worker to run it on, such as claude-code.").required(),
    Field::text(
        "model",
        "The model that harness drives, as the worker names it, such as sonnet or local:qwen3.5:9b.",
    )
    .required(),
];
const CREATE: &[Field] = &[
    PROJECT,
    Field::text("title", "What it is, in one line.").required(),
    Field::text(
        "task",
        "What to do, with everything the run needs: it sees nothing else.",
    )
    .required(),
    Field::text(
        "definition_of_done",
        "What must be true when it is done: the run checks its work against it.",
    )
    .required(),
    Field::text(
        "repository",
        "The URL or path its repository is cloned from.",
    ),
    Field::text("context", "What led to it."),
    Field::text("goal", "Why it matters."),
    Field::new("constraints", Kind::List, "What the run must keep to."),
    Field::new("files", Kind::List, "The files it is about."),
    Field::new("after", Kind::List, "The ids of the tasks it waits for."),
    GATE_COMMAND,
    GATE_TIMEOUT,
    GATE_ATTEMPTS,
];
const SHARE_FIELDS: &[Field] = &[
    Field::text("title", "What it is about, in a few words.").required(),
    Field::text(
        "text",
        "What is worth keeping, written to stand on its own.",
    )
    .required(),
    Field::new(
        "visibility",
        Kind::Choice(&["private", "hub"]),
        "Who may recall it: you alone (private, the default), or everyone on the hub.",
    ),
];
const FIND: &[Field] = &[Field::text("query", "The topic to recall notes about.").required()];
const NOTE_SLUG: &[Field] = &[Field::text("slug", "The note's slug, without `.md`.").required()];
const REVIEW_ID: &[Field] =
    &[Field::text("share_id", "The share id of the review item.").required()];
const WORKER_NAME: Field = Field::text(
    "worker",
    "The connected worker of yours to reach, such as laptop or ana/laptop.",
)
.required();
const WORKER_OPS: &[Field] = &[WORKER_NAME];
const WORKER_OPERATE: &[Field] = &[
    WORKER_NAME,
    Field::text(
        "op",
        "The worker's operation to run, such as settings.pause or harness.add.",
    )
    .required(),
    Field::new(
        "input",
        Kind::Object,
        "The operation's input, as a JSON object; empty object when left out.",
    ),
];

#[derive(Deserialize)]
struct Nothing {}

#[derive(Deserialize)]
struct OnProject {
    project: String,
}

#[derive(Deserialize)]
struct OnTask {
    project: String,
    id: String,
}

#[derive(Deserialize)]
struct Choose {
    project: String,
    id: String,
    worker: String,
    harness: String,
    model: String,
}

#[derive(Deserialize)]
struct Answer {
    project: String,
    id: String,
    text: String,
}

#[derive(Deserialize)]
struct Create {
    project: String,
    title: String,
    task: String,
    definition_of_done: String,
    repository: Option<String>,
    context: Option<String>,
    goal: Option<String>,
    #[serde(default)]
    constraints: Vec<String>,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    after: Vec<String>,
    gate: Option<String>,
    gate_timeout_seconds: Option<u64>,
    gate_attempts: Option<u64>,
}

#[derive(Deserialize)]
struct Reassign {
    project: String,
    id: String,
    to: String,
}

#[derive(Deserialize)]
struct SetGate {
    project: String,
    id: String,
    gate: Option<String>,
    gate_timeout_seconds: Option<u64>,
    gate_attempts: Option<u64>,
}

/// The gate its three fields say: null without a command, which a form
/// leaves empty for none, else the command with both numbers.
fn gate_of(
    command: Option<&str>,
    timeout_seconds: Option<u64>,
    attempts: Option<u64>,
) -> Result<Value, Error> {
    match (
        command.map(str::trim).filter(|c| !c.is_empty()),
        timeout_seconds,
        attempts,
    ) {
        (None, ..) => Ok(Value::Null),
        (Some(command), Some(timeout_seconds), Some(attempts)) => Ok(json!({
            "command": command,
            "timeout_seconds": timeout_seconds,
            "attempts": attempts,
        })),
        (_, None, _) => {
            Err(Error::invalid("a gate needs the seconds it may run").on("gate_timeout_seconds"))
        }
        (.., None) => Err(Error::invalid("a gate needs how many runs it gets").on("gate_attempts")),
    }
}

#[derive(Deserialize)]
struct Share {
    title: String,
    text: String,
    visibility: Option<String>,
}

#[derive(Deserialize)]
struct Find {
    query: String,
}

#[derive(Deserialize)]
struct NoteSlug {
    slug: String,
}

#[derive(Deserialize)]
struct ReviewId {
    share_id: String,
}

#[derive(Deserialize)]
struct WorkerNamed {
    worker: String,
}

#[derive(Deserialize)]
struct WorkerOperate {
    worker: String,
    op: String,
    input: Option<Value>,
}

#[derive(Deserialize)]
struct SendNotice {
    user: Option<String>,
    kind: Option<String>,
    title: String,
    body: String,
    ref_id: Option<String>,
}

#[derive(Deserialize)]
struct ListNotices {
    user: Option<String>,
    limit: Option<u64>,
}

const NOTIFY_FIELDS: &[Field] = &[
    Field::text(
        "user",
        "Account to notify (admins may name any account; defaults to yourself).",
    ),
    Field::new(
        "kind",
        Kind::Choice(&[
            "reminder",
            "system",
            "task-question",
            "task-needs-choice",
            "task-done",
            "task-failed",
        ]),
        "Notice kind; `reminder` when left out.",
    ),
    Field::text("title", "Short notice title.").required(),
    Field::text("body", "Notice body.").required(),
    Field::text("ref_id", "Optional reference such as project/task-id."),
];

const NOTICES_FIELDS: &[Field] = &[
    Field::text(
        "user",
        "Filter by account (admins only; non-admins always see their own notices).",
    ),
    Field::new(
        "limit",
        Kind::Number,
        "Maximum recent notices to return (default 50).",
    ),
];

/// The operations the running hub answers.
pub(crate) fn operations() -> Vec<Operation<HubContext>> {
    vec![
        operation(
            Spec {
                name: "task.projects",
                summary: "The projects you have tasks in, each with how many.",
                access: SIGNED,
                input: &[],
            },
            |c: &HubContext, caller: &Caller, _: Nothing| c.ask(caller, TASK_PROJECTS, json!({})),
        ),
        operation(
            Spec {
                name: "task.list",
                summary: "Every task of one of your projects.",
                access: SIGNED,
                input: ON_PROJECT,
            },
            |c: &HubContext, caller: &Caller, input: OnProject| {
                c.ask(caller, TASKS, json!({ "project": input.project }))
            },
        ),
        operation(
            Spec {
                name: "task.show",
                summary: "One of your tasks, with its result, questions and hand-offs.",
                access: SIGNED,
                input: ON_TASK,
            },
            |c: &HubContext, caller: &Caller, input: OnTask| {
                let shown = c.ask(
                    caller,
                    TASK,
                    json!({ "project": input.project, "id": input.id }),
                )?;
                if shown["task"].is_null() {
                    return Err(Error::not_found(format!(
                        "no task '{}' in {}",
                        input.id, input.project
                    )));
                }
                Ok(shown)
            },
        ),
        operation(
            Spec {
                name: "task.create",
                summary: "Make a task for your workers.",
                access: SIGNED,
                input: CREATE,
            },
            |c: &HubContext, caller: &Caller, input: Create| {
                let gate = gate_of(
                    input.gate.as_deref(),
                    input.gate_timeout_seconds,
                    input.gate_attempts,
                )?;
                let args = json!({
                    "project": input.project,
                    "title": input.title,
                    "task": input.task,
                    "definition_of_done": input.definition_of_done,
                    "repository": input.repository,
                    "context": input.context,
                    "goal": input.goal,
                    "constraints": input.constraints,
                    "files": input.files,
                    "after": input.after,
                    "gate": gate,
                });
                let ticket = crate::mcp::ticket(&args, "task.create").map_err(Error::invalid)?;
                c.ask(
                    caller,
                    TASK_CREATE,
                    json!({ "project": input.project, "ticket": ticket }),
                )
            },
        ),
        operation(
            Spec {
                name: "task.answer",
                summary: "Answer the question one of your tasks asked, so it goes on.",
                access: SIGNED,
                input: ANSWER,
            },
            |c: &HubContext, caller: &Caller, input: Answer| {
                c.ask(
                    caller,
                    TASK_ANSWER,
                    json!({ "project": input.project, "id": input.id, "text": input.text }),
                )
            },
        ),
        operation(
            Spec {
                name: "task.gate",
                summary: "Give one of your tasks that is not running the gate its work must pass, or, with none, take it away.",
                access: SIGNED,
                input: SET_GATE,
            },
            |c: &HubContext, caller: &Caller, input: SetGate| {
                let gate = gate_of(
                    input.gate.as_deref(),
                    input.gate_timeout_seconds,
                    input.gate_attempts,
                )?;
                let gate = crate::mcp::gate(&json!({ "gate": gate }), "task.gate")
                    .map_err(Error::invalid)?;
                c.ask(
                    caller,
                    TASK_GATE,
                    json!({ "project": input.project, "id": input.id, "gate": gate }),
                )
            },
        ),
        operation(
            Spec {
                name: "task.confirm-gate",
                summary: "Confirm the gate of a task someone gave you, so your workers take it.",
                access: SIGNED,
                input: ON_TASK,
            },
            |c: &HubContext, caller: &Caller, input: OnTask| {
                c.ask(
                    caller,
                    TASK_CONFIRM_GATE,
                    json!({ "project": input.project, "id": input.id }),
                )
            },
        ),
        operation(
            Spec {
                name: "task.reassign",
                summary: "Give one of your tasks that is not running to another person, whose workers then take it.",
                access: SIGNED,
                input: REASSIGN,
            },
            |c: &HubContext, caller: &Caller, input: Reassign| {
                c.ask(
                    caller,
                    TASK_REASSIGN,
                    json!({ "project": input.project, "id": input.id, "to": input.to }),
                )
            },
        ),
        operation(
            Spec {
                name: "task.choose",
                summary: "Choose the assignment of one of your tasks the decision models were not sure of: a worker of yours, and the harness and the model it runs it on.",
                access: SIGNED,
                input: CHOOSE,
            },
            |c: &HubContext, caller: &Caller, input: Choose| {
                c.ask(
                    caller,
                    TASK_CHOOSE,
                    json!({
                        "project": input.project,
                        "id": input.id,
                        "assignment": { "worker": input.worker, "harness": input.harness, "model": input.model },
                    }),
                )
            },
        ),
        operation(
            Spec {
                name: "task.cancel",
                summary: "Cancel one of your tasks: before it starts, or its worker stops it.",
                access: SIGNED,
                input: ON_TASK,
            },
            |c: &HubContext, caller: &Caller, input: OnTask| {
                c.ask(
                    caller,
                    TASK_CANCEL,
                    json!({ "project": input.project, "id": input.id }),
                )
            },
        ),
        operation(
            Spec {
                name: "worker.list",
                summary: "The workers connected now that work for you, with the harnesses and models each runs tasks on.",
                access: SIGNED,
                input: &[],
            },
            |c: &HubContext, caller: &Caller, _: Nothing| c.ask(caller, WORKERS, json!({})),
        ),
        operation(
            Spec {
                name: "worker.operations",
                summary: "The operations one of your connected workers offers, with the JSON Schema of each.",
                access: Access::Session,
                input: WORKER_OPS,
            },
            |c: &HubContext, caller: &Caller, input: WorkerNamed| {
                c.call_worker(caller, &input.worker, None)
            },
        ),
        operation(
            Spec {
                name: "worker.operate",
                summary: "Run one of a connected worker's operations on it, as its owner; the hub keeps no record of it.",
                access: Access::Session,
                input: WORKER_OPERATE,
            },
            |c: &HubContext, caller: &Caller, input: WorkerOperate| {
                c.call_worker(
                    caller,
                    &input.worker,
                    Some((&input.op, input.input.unwrap_or_else(|| json!({})))),
                )
            },
        ),
        operation(
            Spec {
                name: "knowledge.share",
                summary: "Keep something in the knowledge vault, to be turned into notes.",
                access: SIGNED,
                input: SHARE_FIELDS,
            },
            |c: &HubContext, caller: &Caller, input: Share| {
                c.ask(
                    caller,
                    SHARE,
                    json!({
                        "title": input.title,
                        "text": input.text,
                        "visibility": input.visibility,
                        "client": "api",
                    }),
                )
            },
        ),
        operation(
            Spec {
                name: "knowledge.find",
                summary: "The notes about a topic that you may recall.",
                access: SIGNED,
                input: FIND,
            },
            |c: &HubContext, caller: &Caller, input: Find| {
                c.ask(caller, RECALL, json!({ "query": input.query }))
            },
        ),
        operation(
            Spec {
                name: "knowledge.notes",
                summary: "Every note in the vault you may see, with its links and counts by kind.",
                access: SIGNED,
                input: &[],
            },
            |c: &HubContext, caller: &Caller, _: Nothing| c.ask(caller, NOTES, json!({})),
        ),
        operation(
            Spec {
                name: "knowledge.note",
                summary: "One note from the vault you may see, with its body, links and backlinks.",
                access: SIGNED,
                input: NOTE_SLUG,
            },
            |c: &HubContext, caller: &Caller, input: NoteSlug| {
                let shown = c.ask(caller, NOTE, json!({ "slug": input.slug }))?;
                if shown["note"].is_null() {
                    return Err(Error::not_found(format!("no note '{}'", input.slug)));
                }
                Ok(shown)
            },
        ),
        operation(
            Spec {
                name: "knowledge.reviews",
                summary: "The items waiting in the vault's review queue that you may see.",
                access: SIGNED,
                input: &[],
            },
            |c: &HubContext, caller: &Caller, _: Nothing| c.ask(caller, REVIEWS, json!({})),
        ),
        operation(
            Spec {
                name: "knowledge.review",
                summary: "One review item you may see, with why it was set aside and its original share.",
                access: SIGNED,
                input: REVIEW_ID,
            },
            |c: &HubContext, caller: &Caller, input: ReviewId| {
                let shown = c.ask(caller, REVIEW, json!({ "share_id": input.share_id }))?;
                if shown["review"].is_null() {
                    return Err(Error::not_found(format!(
                        "no review item '{}'",
                        input.share_id
                    )));
                }
                Ok(shown)
            },
        ),
        operation(
            Spec {
                name: "knowledge.review-dismiss",
                summary: "Dismiss a review item you may see from `review/`, leaving the original share untouched.",
                access: SIGNED,
                input: REVIEW_ID,
            },
            |c: &HubContext, caller: &Caller, input: ReviewId| {
                let out = c.ask(caller, REVIEW_DISMISS, json!({ "share_id": input.share_id }))?;
                if out["dismissed"] != true {
                    return Err(Error::not_found(format!(
                        "no review item '{}'",
                        input.share_id
                    )));
                }
                Ok(out)
            },
        ),
        operation(
            Spec {
                name: "connector.available",
                summary: "Enabled connectors available for account linking and notices.",
                access: SIGNED,
                input: &[],
            },
            |c: &HubContext, _: &Caller, _: Nothing| {
                let list = match c.connectors() {
                    Some(m) => m.available(),
                    None => Vec::new(),
                };
                Ok(json!({ "connectors": list }))
            },
        ),
        operation(
            Spec {
                name: "connector.notify",
                summary: "Deliver a notice to a person's verified linked connectors.",
                access: Access::Session,
                input: NOTIFY_FIELDS,
            },
            |c: &HubContext, caller: &Caller, input: SendNotice| {
                let manager = c.connectors().ok_or_else(|| {
                    Error::new(
                        ensemble_ops::Code::Unavailable,
                        "only the running hub delivers notices; start it with `ensemble-hub serve`",
                    )
                })?;
                let (self_name, is_admin) = match caller {
                    Caller::Local => (None, true),
                    Caller::Account {
                        name, permissions, ..
                    } => (Some(name.as_str()), permissions.iter().any(|p| p == "admin")),
                    _ => {
                        return Err(Error::new(
                            ensemble_ops::Code::Forbidden,
                            "only a signed-in session may send a notice",
                        ));
                    }
                };
                let target = match input.user.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(u) if Some(u) == self_name || is_admin => u.to_string(),
                    Some(_) => {
                        return Err(Error::new(
                            ensemble_ops::Code::Forbidden,
                            "only an admin may send a notice to another account",
                        ));
                    }
                    None => self_name
                        .ok_or_else(|| Error::invalid("`user` is required").on("user"))?
                        .to_string(),
                };
                let kind = match input.kind.as_deref() {
                    None => crate::connectors::NoticeKind::Reminder,
                    Some(k) => crate::connectors::NoticeKind::parse(k).ok_or_else(|| {
                        Error::invalid(format!("unknown notice kind '{k}'")).on("kind")
                    })?,
                };
                let notice = crate::connectors::Notice {
                    kind,
                    title: input.title.trim().to_string(),
                    body: input.body.trim().to_string(),
                    ref_id: input
                        .ref_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                };
                if notice.title.is_empty() {
                    return Err(Error::invalid("`title` must not be empty").on("title"));
                }
                if notice.body.is_empty() {
                    return Err(Error::invalid("`body` must not be empty").on("body"));
                }
                let deliveries = manager.notify(&target, &notice).map_err(Error::failed)?;
                Ok(json!({ "user": target, "deliveries": deliveries }))
            },
        ),
        operation(
            Spec {
                name: "connector.notices",
                summary: "Recent outbound notice delivery log.",
                access: SIGNED,
                input: NOTICES_FIELDS,
            },
            |c: &HubContext, caller: &Caller, input: ListNotices| {
                let manager = c.connectors().ok_or_else(|| {
                    Error::new(
                        ensemble_ops::Code::Unavailable,
                        "only the running hub reads the notice log",
                    )
                })?;
                let (self_name, is_admin) = match caller {
                    Caller::Local => (None, true),
                    Caller::Account {
                        name, permissions, ..
                    } => (Some(name.as_str()), permissions.iter().any(|p| p == "admin")),
                    _ => {
                        return Err(Error::new(
                            ensemble_ops::Code::Forbidden,
                            "only a signed-in account may view notices",
                        ));
                    }
                };
                let filter_user: Option<String> = if is_admin {
                    input
                        .user
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                } else {
                    self_name.map(str::to_string)
                };
                let limit = input.limit.unwrap_or(50) as usize;
                let notices = manager
                    .recent_notices(filter_user.as_deref(), limit)
                    .map_err(Error::failed)?;
                Ok(json!({ "notices": notices }))
            },
        ),
    ]
}

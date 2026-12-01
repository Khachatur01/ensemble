//! The workers connected to a hub server.
//!
//! A worker is a connection that said `worker`: it has an owner (the account
//! it signed in as), a name, and the harnesses it runs tasks on, each with the
//! models it can drive; a worker with none runs no task. The hub keeps no
//! worker when its connection is gone; workers are presence, not state. Who is
//! connected, with its assignments and how busy each harness and provider is, is
//! what the hub's task picker chooses the assignment of a task from
//! (`dispatch`), and says whether a task they gave back is blocked
//! (`board`).
//!
//! Every connection has an outbox here: events for it are put there by
//! whichever connection has them, and the connection's own task sends them.

use crate::board::Present;
use crate::dispatch::{AssignmentNow, WorkerNow};
use ensemble_link::protocol::{Event, WORKER_CALL};
use ensemble_ops::{Code, Error};
use ensemble_tasks::tasks::{ALONE, Assignment};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::mpsc::{
    UnboundedReceiver as Receiver, UnboundedSender as Sender, unbounded_channel as channel,
};
use tokio::sync::oneshot;

/// How long `worker.operations` or `worker.operate` waits for a connected
/// worker to answer over its link.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// One connected worker.
#[derive(Debug, Clone)]
struct Worker {
    owner: String,
    name: String,
    /// The version of Ensemble the worker runs, as it said in `worker`.
    version: Option<String>,
    /// Whether the worker is paused: it takes no new task and the task picker
    /// chooses none of its assignments; runs already going finish and shared
    /// models stay shared.
    paused: bool,
    /// Why it is paused, if said.
    pause_note: Option<String>,
    /// Its harnesses that may run, each `{harness, max_concurrent, models:
    /// [{model, provider, tier, context_window, tools, abilities}]}`: what the
    /// hub may choose an assignment of for a task.
    harnesses: Vec<Value>,
    /// The LLMs of its pool that may answer a task alone, each `{model,
    /// provider, tier, context_window, tools, abilities}`.
    alone: Vec<Value>,
    /// The most calls at once to each provider of its pool.
    providers: Value,
    /// How busy it is, as it last said: `{harnesses, providers}`, the runs on
    /// each.
    busy: Value,
}

impl Worker {
    fn id(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    /// An assignment of it: `harness`, or [`ALONE`], and the model `m`, as it
    /// said it.
    fn assignment(&self, harness: &str, m: &Value) -> Option<AssignmentNow> {
        let (Some(model), Some(tier)) = (
            m["model"].as_str(),
            m["tier"].as_str().and_then(ensemble_config::Tier::parse),
        ) else {
            return None;
        };
        Some(AssignmentNow {
            assignment: Assignment {
                worker: self.name.clone(),
                harness: harness.to_string(),
                model: model.to_string(),
            },
            provider: m["provider"].as_str().map(String::from),
            tier,
            context_window: m["context_window"].as_u64().map(|n| n as u32),
            tools: m["tools"].as_bool(),
            abilities: m["abilities"].as_str().map(String::from),
        })
    }

    /// It as the task picker sees it.
    fn now(&self) -> WorkerNow {
        let mut assignments = Vec::new();
        let mut harness_limits = BTreeMap::new();
        for h in &self.harnesses {
            let Some(harness) = h["harness"].as_str() else {
                continue;
            };
            if let Some(n) = h["max_concurrent"].as_u64() {
                harness_limits.insert(harness.to_string(), n as u32);
            }
            for m in h["models"].as_array().into_iter().flatten() {
                assignments.extend(self.assignment(harness, m));
            }
        }
        for m in &self.alone {
            assignments.extend(self.assignment(ALONE, m));
        }
        WorkerNow {
            owner: self.owner.clone(),
            name: self.name.clone(),
            assignments,
            harness_limits,
            provider_limits: numbers(&self.providers),
            busy_harnesses: numbers(&self.busy["harnesses"]),
            busy_providers: numbers(&self.busy["providers"]),
        }
    }
}

/// A map of names to counts, as kept.
fn numbers(kept: &Value) -> BTreeMap<String, u32> {
    kept.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.as_u64()? as u32)))
        .collect()
}

#[derive(Default)]
struct Inner {
    outboxes: HashMap<u64, Sender<Event>>,
    workers: HashMap<u64, Worker>,
    /// In-flight `worker.operations` / `worker.operate` calls waiting for a
    /// worker's `worker_result`: call id -> (connection id, reply channel).
    pending: HashMap<u64, (u64, oneshot::Sender<Result<Value, Error>>)>,
}

/// The connections of a hub server, and the workers among them.
#[derive(Default)]
pub(crate) struct Routes {
    inner: Mutex<Inner>,
    next: AtomicU64,
    next_call: AtomicU64,
}

impl Routes {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A new connection: its number, and the events for it.
    pub(crate) fn connect(&self) -> (u64, Receiver<Event>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = channel();
        self.lock().outboxes.insert(id, tx);
        (id, rx)
    }

    /// A connection ended: its worker is gone, and any calls waiting on it
    /// fail at once.
    pub(crate) fn disconnect(&self, conn: u64) {
        let mut inner = self.lock();
        inner.outboxes.remove(&conn);
        inner.workers.remove(&conn);
        inner.pending.retain(|_, (c, _)| *c != conn);
    }

    /// Make `conn` a worker of `owner`, with what it says it runs on. Its name
    /// must not be taken by another connection of the same owner. Re-registering
    /// on the same connection updates its pause state and capabilities in place.
    pub(crate) fn register(&self, conn: u64, owner: &str, params: &Value) -> Result<Value, String> {
        let name = params["name"].as_str().unwrap_or("").trim().to_string();
        if !ensemble_config::worker::valid_name(&name) {
            return Err(format!(
                "worker: '{name}' is not a worker name: letters, digits, '-', '_' or '.'"
            ));
        }
        let version = params["version"]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(String::from);
        let paused = params["paused"].as_bool().unwrap_or(false);
        let pause_note = if paused {
            params["pause_note"]
                .as_str()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(String::from)
        } else {
            None
        };
        let harnesses: Vec<Value> = params["harnesses"]
            .as_array()
            .map(|a| a.iter().filter_map(harness).collect())
            .unwrap_or_default();
        let alone: Vec<Value> = params["alone"]
            .as_array()
            .map(|a| a.iter().filter_map(model).collect())
            .unwrap_or_default();
        let providers = counts(&params["providers"]);
        let mut inner = self.lock();
        let busy = inner
            .workers
            .get(&conn)
            .map(|before| before.busy.clone())
            .unwrap_or_else(|| json!({ "harnesses": {}, "providers": {} }));
        let worker = Worker {
            owner: owner.to_string(),
            name,
            version,
            paused,
            pause_note,
            harnesses,
            alone,
            providers,
            busy,
        };
        let id = worker.id();
        if inner
            .workers
            .iter()
            .any(|(c, r)| *c != conn && r.id() == id)
        {
            return Err(format!(
                "worker: {id} is connected already, from another process; give this one another name"
            ));
        }
        inner.workers.insert(conn, worker);
        Ok(json!({ "worker": id }))
    }

    /// How busy the worker on `conn` is now, as it says.
    pub(crate) fn busy(&self, conn: u64, params: &Value) -> Result<Value, String> {
        let mut inner = self.lock();
        let worker = inner
            .workers
            .get_mut(&conn)
            .ok_or("worker_busy: this connection has not said it is a worker")?;
        worker.busy = json!({
            "harnesses": counts(&params["harnesses"]),
            "providers": counts(&params["providers"]),
        });
        Ok(json!({}))
    }

    /// `user`'s workers, each with what it runs tasks on, its version and
    /// whether it is paused.
    pub(crate) fn listed(&self, user: &str) -> Value {
        let inner = self.lock();
        let mut workers: Vec<Value> = inner
            .workers
            .values()
            .filter(|r| r.owner == user)
            .map(|r| {
                json!({
                    "worker": r.id(),
                    "version": r.version,
                    "paused": r.paused,
                    "pause_note": r.pause_note,
                    "harnesses": r.harnesses,
                    "alone": r.alone,
                    "providers": r.providers,
                    "busy": r.busy,
                })
            })
            .collect();
        workers.sort_by(|a, b| a["worker"].as_str().cmp(&b["worker"].as_str()));
        json!({ "hub_version": env!("CARGO_PKG_VERSION"), "workers": workers })
    }

    /// The workers connected now that may take `account`'s tasks: its own
    /// unpaused workers that run tasks, by their names, each with its
    /// assignments.
    pub(crate) fn present(&self, account: &str) -> Vec<Present> {
        self.now()
            .into_iter()
            .filter(|r| r.owner == account && !r.assignments.is_empty())
            .map(|r| Present {
                assignments: r.assignments.into_iter().map(|w| w.assignment).collect(),
                name: r.name,
            })
            .collect()
    }

    /// Every unpaused worker connected now, with its assignments and how busy
    /// it is, by its owner and name.
    pub(crate) fn now(&self) -> Vec<WorkerNow> {
        let mut all: Vec<WorkerNow> = self
            .lock()
            .workers
            .values()
            .filter(|w| !w.paused)
            .map(Worker::now)
            .collect();
        all.sort_by(|a, b| (&a.owner, &a.name).cmp(&(&b.owner, &b.name)));
        all
    }

    /// Ask `owner`'s connected worker `worker_name` to list its operations
    /// (`op: None`) or run one (`op: Some((name, input))`). Only `owner` may
    /// reach its own workers.
    pub(crate) fn call_worker(
        &self,
        owner: &str,
        worker_name: &str,
        op: Option<(&str, Value)>,
    ) -> Result<Value, Error> {
        let raw = worker_name.trim();
        let name = match raw.split_once('/') {
            Some((who, name)) if who == owner => name,
            Some(_) => {
                return Err(Error::new(
                    Code::Forbidden,
                    "you may manage only your own workers",
                ));
            }
            None => raw,
        };
        if name.is_empty() {
            return Err(Error::invalid("`worker` is required").on("worker"));
        }
        let call = self.next_call.fetch_add(1, Ordering::Relaxed) + 1;
        let data = match op {
            None => json!({ "call": call, "kind": "operations", "account": owner }),
            Some((op_name, input)) => json!({
                "call": call,
                "kind": "operate",
                "account": owner,
                "op": op_name,
                "input": input,
            }),
        };
        let rx = {
            let mut inner = self.lock();
            let Some((&conn, _)) = inner
                .workers
                .iter()
                .find(|(_, w)| w.owner == owner && w.name == name)
            else {
                return Err(Error::new(
                    Code::Unavailable,
                    format!(
                        "the worker '{name}' is not connected: start it on its computer with `ensemble-worker serve`, or change it there with `ensemble-worker`"
                    ),
                ));
            };
            let Some(outbox) = inner.outboxes.get(&conn).cloned() else {
                return Err(Error::new(
                    Code::Unavailable,
                    format!("the worker '{name}' disconnected"),
                ));
            };
            let (tx, rx) = oneshot::channel();
            inner.pending.insert(call, (conn, tx));
            if outbox
                .send(Event {
                    event: WORKER_CALL.into(),
                    data,
                })
                .is_err()
            {
                inner.pending.remove(&call);
                return Err(Error::new(
                    Code::Unavailable,
                    format!("the worker '{name}' disconnected"),
                ));
            }
            rx
        };
        match ensemble_core::runtime::block_on(tokio::time::timeout(CALL_TIMEOUT, rx)) {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(Error::new(
                Code::Unavailable,
                format!("the worker '{name}' disconnected before answering"),
            )),
            Err(_) => {
                self.lock().pending.remove(&call);
                Err(Error::new(
                    Code::Unavailable,
                    format!(
                        "the worker '{name}' did not answer within {}s",
                        CALL_TIMEOUT.as_secs()
                    ),
                ))
            }
        }
    }

    /// Record a connected worker's answer to a [`WORKER_CALL`] event.
    pub(crate) fn complete_call(&self, conn: u64, params: &Value) -> Result<Value, String> {
        let Some(call) = params["call"].as_u64() else {
            return Err("worker_result: `call` is required".into());
        };
        let tx = {
            let mut inner = self.lock();
            let Some((owner_conn, _)) = inner.pending.get(&call) else {
                return Ok(json!({}));
            };
            if *owner_conn != conn {
                return Err("worker_result: that call is not yours".into());
            }
            inner.pending.remove(&call).map(|(_, tx)| tx)
        };
        if let Some(tx) = tx {
            let result = if let Some(err) = params.get("error").filter(|v| !v.is_null()) {
                let parsed = serde_json::from_value::<Error>(err.clone())
                    .unwrap_or_else(|_| Error::failed(err.to_string()));
                Err(parsed)
            } else {
                Ok(params.get("ok").cloned().unwrap_or(Value::Null))
            };
            let _ = tx.send(result);
        }
        Ok(json!({}))
    }
}

/// A harness as a worker said it, with only what the hub reads of it; none
/// when it is not one.
fn harness(h: &Value) -> Option<Value> {
    let models: Vec<Value> = h["models"].as_array()?.iter().filter_map(model).collect();
    Some(json!({
        "harness": h["harness"].as_str()?,
        "max_concurrent": h["max_concurrent"].as_u64(),
        "models": models,
    }))
}

/// A model as a worker said it, with only what the hub reads of it; none when
/// it is not one.
fn model(m: &Value) -> Option<Value> {
    Some(json!({
        "model": m["model"].as_str()?,
        "provider": m["provider"].as_str(),
        "tier": m["tier"].as_str()?,
        "context_window": m["context_window"].as_u64(),
        "tools": m["tools"].as_bool(),
        "abilities": m["abilities"].as_str(),
    }))
}

/// A map of names to counts as a worker said it, without what is not one.
fn counts(said: &Value) -> Value {
    let counted: serde_json::Map<String, Value> = said
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), json!(v.as_u64()?))))
        .collect();
    Value::Object(counted)
}

#[cfg(test)]
mod tests {
    use crate::server::testing::start;
    use ensemble_link::client::Connection;
    use ensemble_link::protocol::*;
    use ensemble_ops::{Code, Error};
    use serde_json::{Value, json};
    use std::time::Duration;

    /// What a worker on Claude Code and OpenCode says it runs on.
    fn harnesses() -> Value {
        json!([
            {"harness": "claude-code", "max_concurrent": 1, "models": [
                {"model": "sonnet", "provider": null, "tier": "strong", "context_window": null,
                 "tools": true, "abilities": "strong at Rust"},
            ]},
            {"harness": "opencode", "max_concurrent": 2, "models": [
                {"model": "local:qwen3.5:9b", "provider": "local", "tier": "medium",
                 "context_window": 32768, "tools": true, "abilities": null},
            ]},
        ])
    }

    /// What a worker whose pool has one LLM says may answer alone.
    fn alone() -> Value {
        json!([
            {"model": "local:qwen3.5:9b", "provider": "local", "tier": "medium",
             "context_window": 32768, "tools": true, "abilities": null},
        ])
    }

    /// A worker on Claude Code and OpenCode.
    async fn worker(url: &str, token: &str, name: &str) -> Connection {
        let mut link = Connection::open(url, token).await.unwrap();
        link.call(
            WORKER,
            json!({"name": name, "harnesses": harnesses(), "alone": alone(), "providers": {"local": 1}}),
        )
        .await
        .unwrap();
        link
    }

    async fn open(url: &str, token: &str) -> Connection {
        Connection::open(url, token).await.unwrap()
    }

    /// What a call is refused with.
    async fn refused(link: &mut Connection, method: &str, params: Value) -> String {
        link.call(method, params).await.unwrap_err().message()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn every_worker_is_listed_to_its_owner_alone_with_what_it_runs_on() {
        let hub = start();
        let _gpu = worker(&hub.url, &hub.root, "gpu-box").await;
        let mut ana = open(&hub.url, &hub.ana).await;
        let said = refused(&mut ana, WORKER, json!({"name": "a b"})).await;
        assert!(said.contains("not a worker name"), "{said}");
        ana.call(WORKER, json!({"name": "laptop", "harnesses": []}))
            .await
            .unwrap();
        let listed = ana.call(WORKERS, json!({})).await.unwrap();
        assert_eq!(
            listed["workers"].as_array().unwrap().len(),
            1,
            "root's works for root alone"
        );
        assert_eq!(listed["workers"][0]["worker"], "ana/laptop");
        assert_eq!(listed["workers"][0]["harnesses"], json!([]));
        assert!(
            hub.server.routes.present("ana").is_empty(),
            "a worker with no harness runs no task"
        );
        let mut root = open(&hub.url, &hub.root).await;
        let listed = root.call(WORKERS, json!({})).await.unwrap();
        assert_eq!(listed["workers"][0]["worker"], "root/gpu-box");
        assert_eq!(listed["workers"][0]["harnesses"], harnesses());
        assert_eq!(listed["workers"][0]["alone"], alone());
        let now = hub.server.routes.now();
        let gpu = now.iter().find(|r| r.name == "gpu-box").unwrap();
        let names: Vec<String> = gpu
            .assignments
            .iter()
            .map(|w| w.assignment.name())
            .collect();
        assert_eq!(
            names,
            [
                "claude-code on sonnet on gpu-box",
                "opencode on local:qwen3.5:9b on gpu-box",
                "local:qwen3.5:9b alone on gpu-box",
            ]
        );
        assert_eq!(listed["workers"][0]["providers"], json!({"local": 1}));
        assert_eq!(
            listed["workers"][0]["busy"],
            json!({"harnesses": {}, "providers": {}})
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_worker_says_how_busy_it_is_and_its_owner_sees_it() {
        let hub = start();
        let mut laptop = worker(&hub.url, &hub.ana, "laptop").await;
        let busy = json!({"harnesses": {"opencode": 1}, "providers": {"local": 1}});
        laptop.call(WORKER_BUSY, busy.clone()).await.unwrap();
        let mut ana = open(&hub.url, &hub.ana).await;
        let listed = ana.call(WORKERS, json!({})).await.unwrap();
        assert_eq!(listed["workers"][0]["busy"], busy);
        let said = refused(&mut ana, WORKER_BUSY, busy).await;
        assert!(said.contains("not said it is a worker"), "{said}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_workers_name_is_taken_once_and_it_is_present_while_connected() {
        let hub = start();
        let laptop = worker(&hub.url, &hub.ana, "laptop").await;
        let mut again = open(&hub.url, &hub.ana).await;
        let said = refused(&mut again, WORKER, json!({"name": "laptop"})).await;
        assert!(said.contains("connected already"), "{said}");
        let present = hub.server.routes.present("ana");
        assert_eq!(present.len(), 1);
        assert_eq!(present[0].name, "laptop");
        assert!(hub.server.routes.present("root").is_empty());
        // Another account's worker never takes ana's tasks.
        let _gpu = worker(&hub.url, &hub.root, "gpu-box").await;
        assert_eq!(hub.server.routes.present("ana").len(), 1);
        let mut laptop = laptop;
        laptop.close().await;
        drop(laptop);
        let gone = async {
            while !hub.server.routes.present("ana").is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), gone)
            .await
            .expect("a worker that went away is not present");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_paused_worker_is_listed_with_its_version_and_note_but_excluded_from_picking() {
        let hub = start();
        let mut laptop = Connection::open(&hub.url, &hub.ana).await.unwrap();
        laptop
            .call(
                WORKER,
                json!({
                    "name": "laptop",
                    "version": "0.9.0",
                    "paused": true,
                    "pause_note": "upgrading GPU",
                    "harnesses": harnesses(),
                    "alone": alone(),
                    "providers": {"local": 1},
                }),
            )
            .await
            .unwrap();
        let mut ana = open(&hub.url, &hub.ana).await;
        let listed = ana.call(WORKERS, json!({})).await.unwrap();
        assert_eq!(listed["hub_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(listed["workers"][0]["version"], "0.9.0");
        assert_eq!(listed["workers"][0]["paused"], true);
        assert_eq!(listed["workers"][0]["pause_note"], "upgrading GPU");
        assert!(
            hub.server.routes.present("ana").is_empty(),
            "a paused worker takes no new task"
        );
        assert!(
            hub.server.routes.now().is_empty(),
            "the task picker chooses none of a paused worker's assignments"
        );

        // Resuming on the same connection keeps busy counts and restores presence.
        let busy = json!({"harnesses": {"opencode": 1}, "providers": {"local": 1}});
        laptop.call(WORKER_BUSY, busy.clone()).await.unwrap();
        laptop
            .call(
                WORKER,
                json!({
                    "name": "laptop",
                    "version": "0.9.0",
                    "paused": false,
                    "pause_note": null,
                    "harnesses": harnesses(),
                    "alone": alone(),
                    "providers": {"local": 1},
                }),
            )
            .await
            .unwrap();
        let listed = ana.call(WORKERS, json!({})).await.unwrap();
        assert_eq!(listed["workers"][0]["paused"], false);
        assert_eq!(listed["workers"][0]["pause_note"], Value::Null);
        assert_eq!(listed["workers"][0]["busy"], busy);
        assert_eq!(hub.server.routes.present("ana").len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn worker_operations_and_operate_need_a_session_of_the_workers_owner_alone() {
        let hub = start();
        let mut laptop = worker(&hub.url, &hub.ana, "laptop").await;
        let (ops, ctx) = hub.server.operations();
        let ana_token = ensemble_ops::Caller::Account {
            name: "ana".into(),
            permissions: vec!["tasks".into()],
            session: false,
            token: "t1".into(),
        };
        let ana_session = ensemble_ops::Caller::Account {
            name: "ana".into(),
            permissions: vec!["tasks".into()],
            session: true,
            token: "s1".into(),
        };
        let root_session = ensemble_ops::Caller::Account {
            name: "root".into(),
            permissions: vec!["admin".into(), "tasks".into()],
            session: true,
            token: "s2".into(),
        };

        // An access token is refused: both operations need a session.
        let err = ops
            .run(
                ctx,
                &ana_token,
                "worker.operations",
                json!({ "worker": "laptop" }),
            )
            .unwrap_err();
        assert_eq!(err.code, Code::Forbidden, "{err}");

        // Even an admin with a session cannot manage someone else's worker.
        let err = ops
            .run(
                ctx,
                &root_session,
                "worker.operations",
                json!({ "worker": "ana/laptop" }),
            )
            .unwrap_err();
        assert_eq!(err.code, Code::Forbidden, "{err}");

        // A worker not connected says to start or change it on its computer.
        let err = ops
            .run(
                ctx,
                &ana_session,
                "worker.operations",
                json!({ "worker": "missing" }),
            )
            .unwrap_err();
        assert_eq!(err.code, Code::Unavailable, "{err}");
        assert!(err.message.contains("not connected"), "{err}");

        // Spawn the worker side handling one `worker_call` event and returning
        // a structured error on the next.
        let responder = tokio::spawn(async move {
            let ev = laptop.next_event().await.unwrap();
            assert_eq!(ev.event, WORKER_CALL);
            assert_eq!(ev.data["kind"], "operations");
            assert_eq!(ev.data["account"], "ana");
            let call = ev.data["call"].as_u64().unwrap();
            laptop
                .call(
                    WORKER_RESULT,
                    json!({ "call": call, "ok": { "operations": [{ "name": "settings.pause" }] } }),
                )
                .await
                .unwrap();

            let ev = laptop.next_event().await.unwrap();
            assert_eq!(ev.event, WORKER_CALL);
            assert_eq!(ev.data["kind"], "operate");
            assert_eq!(ev.data["op"], "settings.name");
            let call = ev.data["call"].as_u64().unwrap();
            laptop
                .call(
                    WORKER_RESULT,
                    json!({
                        "call": call,
                        "error": Error::invalid("bad name").on("name"),
                    }),
                )
                .await
                .unwrap();
            laptop
        });

        let out = ensemble_core::runtime::blocking(|| {
            ops.run(
                ctx,
                &ana_session,
                "worker.operations",
                json!({ "worker": "ana/laptop" }),
            )
        })
        .unwrap();
        assert_eq!(out["operations"][0]["name"], "settings.pause");

        let err = ensemble_core::runtime::blocking(|| {
            ops.run(
                ctx,
                &ana_session,
                "worker.operate",
                json!({ "worker": "laptop", "op": "settings.name", "input": { "name": "a b" } }),
            )
        })
        .unwrap_err();
        assert_eq!(err.code, Code::Invalid);
        assert_eq!(err.field.as_deref(), Some("name"));
        assert_eq!(err.message, "bad name");

        let _laptop = responder.await.unwrap();
    }
}

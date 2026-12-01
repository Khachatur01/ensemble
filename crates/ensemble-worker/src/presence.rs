//! What a worker tells the hub server it names about itself, and how the hub
//! asks it to list or run its own operations for its owner.
//! `ensemble-worker serve` keeps it whenever its settings name a hub.
//!
//! It keeps one connection to the hub and says what the worker is
//! (`worker`): its name, version, whether it is paused and why, its harnesses
//! that may run, each with the models it can drive, and the models of its pool
//! that may answer a task alone. So the hub knows which workers are connected,
//! and which may take an account's tasks.

use crate::cmd::worker::{Pause, WorkerContext};
use ensemble_agents::means::{Alone, Busy, Means, Pair};
use ensemble_config::{HarnessKind, Worker};
use ensemble_core::runtime;
use ensemble_link::client::{Connection, Failure, Token};
use ensemble_link::protocol::{WORKER, WORKER_BUSY, WORKER_CALL, WORKER_RESULT};
use ensemble_ops::{Caller, Error, Registry};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Why a connection ended when the token was replaced.
const REPLACED: &str = "signed in again with a new token";

/// How long a stopping worker waits for an in-flight operation requested over
/// the link to send its answer before closing the link (for example, when that
/// operation itself asked the worker to start again).
const REPLY_GRACE: Duration = Duration::from_secs(5);

/// A worker's link to its hub, ready to connect.
pub struct Presence {
    url: String,
    token: Token,
    worker: Worker,
    /// What it runs tasks on.
    means: Arc<Means>,
    /// The worker's operations, which its owner may ask of it through the hub.
    operations: Arc<Registry<WorkerContext>>,
    context: Arc<WorkerContext>,
    /// Live pause state, updated without restarting.
    pause: Pause,
}

impl Presence {
    /// The presence of `worker`, running tasks on `means`, reaching the hub at
    /// `url` with `token`, and again with the new one when it is replaced.
    pub fn new(
        url: &str,
        token: Token,
        worker: Worker,
        means: Arc<Means>,
        operations: Arc<Registry<WorkerContext>>,
        context: Arc<WorkerContext>,
        pause: Pause,
    ) -> Presence {
        Presence {
            url: url.to_string(),
            token,
            worker,
            means,
            operations,
            context,
            pause,
        }
    }

    /// What this worker says it is when it connects and whenever its pause
    /// state changes: its version, whether it is paused and why, each harness
    /// that may run with the models it can drive, the models of its pool that
    /// may answer a task alone, and its providers' limits.
    fn hello(&self, paused: bool, pause_note: Option<&str>) -> Value {
        let limits: BTreeMap<HarnessKind, u32> = self
            .means
            .harnesses()
            .iter()
            .map(|h| (h.kind, h.max_concurrent))
            .collect();
        let harnesses: Vec<Value> = self
            .means
            .offers()
            .into_iter()
            .map(|(harness, pairs)| {
                json!({
                    "harness": harness.as_str(),
                    "max_concurrent": limits.get(&harness),
                    "models": pairs.iter().map(model).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({
            "name": self.worker.name,
            "version": env!("CARGO_PKG_VERSION"),
            "paused": paused,
            "pause_note": pause_note,
            "harnesses": harnesses,
            "alone": self.means.alone().iter().map(alone).collect::<Vec<_>>(),
            "providers": self.means.provider_limits(),
        })
    }

    /// Serve the hub until `stop` is set, connecting again when the link
    /// breaks. A hub that refuses the worker (a name taken) makes it return,
    /// saying why.
    pub async fn work(&self, stop: &AtomicBool, say: &(dyn Fn(&str) + Sync)) -> Result<(), String> {
        let mut backoff = Duration::from_secs(1);
        let mut said_down = false;
        let mut replaced = self.token.watch();
        while !stop.load(Ordering::Relaxed) {
            replaced.mark_unchanged();
            match self.session(stop, say).await {
                Ok(()) => return Ok(()),
                Err(Failure::Hub(e)) => return Err(e),
                Err(Failure::Broken(e)) if e == REPLACED => {
                    say(&format!("{REPLACED}: connecting to {} with it", self.url));
                    (backoff, said_down) = (Duration::from_secs(1), false);
                    continue;
                }
                Err(Failure::Broken(e)) => {
                    if !said_down {
                        say(&format!(
                            "the link to {} is down ({e}); trying again",
                            self.url
                        ));
                        said_down = true;
                    }
                }
            }
            tokio::select! {
                () = tokio::time::sleep(backoff) => {}
                () = runtime::until_set(stop) => {}
                // Signed in again: try the new token at once.
                _ = replaced.changed() => {
                    backoff = Duration::from_secs(1);
                    continue;
                }
            }
            backoff = (backoff * 2).min(Duration::from_secs(60));
        }
        Ok(())
    }

    /// One connection's life. It ends when the token is replaced, as
    /// [`REPLACED`].
    async fn session(&self, stop: &AtomicBool, say: &(dyn Fn(&str) + Sync)) -> Result<(), Failure> {
        let mut replaced = self.token.watch();
        replaced.mark_unchanged();
        let mut pause_rx = self.pause.watch();
        pause_rx.mark_unchanged();
        let (paused, pause_note) = self.pause.current();
        let mut link = Connection::open(&self.url, &self.token.get())
            .await
            .map_err(Failure::Broken)?;
        let me = link
            .call(WORKER, self.hello(paused, pause_note.as_deref()))
            .await?;
        let mut busy = self.means.busy();
        busy.mark_changed();
        say(&format!(
            "connected to {} as the worker {}",
            self.url,
            me["worker"].as_str().unwrap_or("?")
        ));
        let (results_tx, mut results_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let mut in_flight: usize = 0;
        let mut stopping = false;
        let deadline = tokio::time::sleep(REPLY_GRACE);
        tokio::pin!(deadline);
        let result = loop {
            if stopping && in_flight == 0 {
                break Ok(());
            }
            tokio::select! {
                () = runtime::until_set(stop), if !stopping => {
                    stopping = true;
                    deadline.as_mut().reset(tokio::time::Instant::now() + REPLY_GRACE);
                }
                () = &mut deadline, if stopping => break Ok(()),
                Ok(()) = replaced.changed(), if !stopping => {
                    break Err(Failure::Broken(REPLACED.into()));
                }
                Ok(()) = busy.changed(), if !stopping => {
                    let now = told(&busy.borrow_and_update());
                    if let Err(e) = link.send(WORKER_BUSY, now).await {
                        break Err(Failure::Broken(e));
                    }
                }
                Ok(()) = pause_rx.changed(), if !stopping => {
                    let (paused, note) = pause_rx.borrow_and_update().clone();
                    if let Err(e) = link.send(WORKER, self.hello(paused, note.as_deref())).await {
                        break Err(Failure::Broken(e));
                    }
                }
                Some(payload) = results_rx.recv() => {
                    in_flight = in_flight.saturating_sub(1);
                    if let Err(e) = link.call(WORKER_RESULT, payload).await {
                        break Err(e);
                    }
                }
                event = link.next_event(), if !stopping => {
                    match event {
                        Ok(ev) if ev.event == WORKER_CALL => {
                            let ops = self.operations.clone();
                            let ctx = self.context.clone();
                            let tx = results_tx.clone();
                            in_flight += 1;
                            tokio::task::spawn_blocking(move || {
                                let reply = handle_call(&ops, &ctx, ev.data);
                                let _ = tx.send(reply);
                            });
                        }
                        Ok(_) => {}
                        Err(e) => break Err(Failure::Broken(e)),
                    }
                }
            }
        };
        link.close().await;
        result
    }
}

/// Handle one [`WORKER_CALL`] event from the hub: list the operations open to
/// the worker's owner, or run one of them as that account through the hub.
fn handle_call(
    operations: &Registry<WorkerContext>,
    context: &WorkerContext,
    data: Value,
) -> Value {
    let call = data["call"].as_u64().unwrap_or(0);
    let account = data["account"].as_str().unwrap_or("").trim().to_string();
    if account.is_empty() {
        return json!({
            "call": call,
            "error": Error::invalid("worker_call: `account` is required"),
        });
    }
    let caller = Caller::Owner { account };
    let answer = match data["kind"].as_str() {
        Some("operations") => {
            let list: Vec<Value> = operations
                .operations()
                .iter()
                .filter(|op| caller.may(op.spec.access).is_ok())
                .map(|op| op.spec.describe())
                .collect();
            Ok(json!({ "operations": list }))
        }
        Some("operate") => match data["op"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => {
                let input = match data.get("input") {
                    Some(v) if !v.is_null() => v.clone(),
                    _ => json!({}),
                };
                operations.run(context, &caller, name, input)
            }
            None => Err(Error::invalid("`op` is required").on("op")),
        },
        other => Err(Error::invalid(format!(
            "unknown worker_call kind: {}",
            other.unwrap_or("(none)")
        ))),
    };
    match answer {
        Ok(ok) => json!({ "call": call, "ok": ok }),
        Err(error) => json!({ "call": call, "error": error }),
    }
}

/// A model a harness can drive, as the worker tells the hub.
fn model(pair: &Pair) -> Value {
    json!({
        "model": pair.model_name(),
        "provider": pair.provider,
        "tier": pair.tier.as_str(),
        "context_window": pair.context_window,
        "tools": pair.tools,
        "abilities": pair.abilities,
    })
}

/// A model of the pool that may answer a task alone, as the worker tells
/// the hub.
fn alone(a: &Alone) -> Value {
    json!({
        "model": a.model_name(),
        "provider": a.provider,
        "tier": a.tier.as_str(),
        "context_window": a.context_window,
        "tools": a.tools,
        "abilities": a.abilities,
    })
}

/// How busy the worker is, as it tells the hub.
fn told(busy: &Busy) -> Value {
    let harnesses: BTreeMap<&str, u32> = busy
        .harnesses
        .iter()
        .map(|(h, n)| (h.as_str(), *n))
        .collect();
    json!({ "harnesses": harnesses, "providers": busy.providers })
}

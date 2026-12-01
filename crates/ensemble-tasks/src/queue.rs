//! The loop of one repository: it runs the tasks the hub keeps for the
//! repository's project ([`crate::board`]).
//!
//! While the loop runs ([`Queue::work`], in the worker), it claims every
//! task of the project the hub offers this worker, oldest id first, each on
//! the harness and the LLM the hub's task picker chose for it once that pair
//! is free here, renews its claim while the run works, and tells the hub how
//! the run ended. A task offered on a pair the worker no longer has is given
//! back, for the hub to choose again. A task offered on a model alone, one
//! that only needs an answer, is asked of that model in one request, with no
//! worktree, and its answer is the task's result. A task the
//! loop's end interrupts is put back, and a worker that dies stops
//! renewing, so either way another run takes it up. What each run does as it
//! goes is kept in its activity log ([`Runs`]).
//!
//! Its tests run it against the tasks the hub keeps, in `ensemble-hub`
//! (`tests/queue.rs`).

use super::delegation::{RunResult, run_delegation};
use crate::board::{Board, Claim, End, LEASE, Progress, Renewal};
use crate::runs::Runs;
use crate::tasks::{
    ASK_MARKER, Detail, GateFailed, Pick, Status, Task, Ticket, question_in, utc, waiting_for,
};
use ensemble_agents::external::gate;
use ensemble_agents::means::{ALONE, Taken, TakenAlone};
use ensemble_agents::router::Ensemble;
use ensemble_agents::runtime::blocking;
use ensemble_agents::worktree;
use futures_util::stream::{FuturesUnordered, StreamExt};
use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::Notify;
use tokio::sync::futures::Notified;

/// How often the loop looks at the hub for tasks that may start.
const SCAN_EVERY: Duration = Duration::from_secs(2);

/// How many times a run's end is told to the hub before it is given up.
const FINISH_ATTEMPTS: u32 = 3;

/// A task that runs here.
struct Live {
    cancel: Arc<AtomicBool>,
    /// Set when someone cancelled it, as opposed to the loop ending.
    asked: bool,
}

/// One run of [`Queue::work`].
type Run<'q> = Pin<Box<dyn Future<Output = ()> + Send + 'q>>;

/// What a run holds of the worker's means: a harness and its model, or a
/// model alone.
enum Held {
    Pair(Taken),
    Alone(TakenAlone),
}

/// What one look found to start.
struct Looked {
    /// Tasks claimed on the board, each with what it runs on and the flag
    /// that stops it.
    claimed: Vec<(Ticket, Held, Arc<AtomicBool>)>,
    /// The loop is closing: nothing new starts.
    closed: bool,
    /// Tasks offered on a pair this worker does not have, and why.
    unfit: Vec<(String, String)>,
}

#[derive(Default)]
struct Inner {
    /// Set by `close`: nothing new starts.
    closed: bool,
    live: BTreeMap<String, Live>,
    /// Tasks already noted as waiting for their harness and model to be
    /// free, so the note is written once per wait, not once per scan.
    waits: HashSet<String>,
    /// Whether the hub could not be reached at the last look, so that is said
    /// once, not every few seconds.
    board_down: bool,
}

/// What the last run of a task was on, for its result.
struct RanOn {
    harness: String,
    model: String,
}

/// The tasks of one repository.
pub struct Queue<'e> {
    ensemble: &'e Ensemble,
    /// Where the project's tasks are kept: on the worker's hub.
    board: Box<dyn Board + 'e>,
    /// This worker's name, which its claims on tasks carry.
    worker: String,
    /// How long a claim lasts unless renewed.
    lease: Duration,
    /// What this worker keeps of its runs here: logs and worktrees.
    runs: Runs,
    /// Whether it runs only what a model answers alone, for a project the
    /// worker has no folder for.
    answers_only: bool,
    /// When set, the worker is paused: take no new task, while runs already
    /// going finish.
    paused: Arc<AtomicBool>,
    inner: Mutex<Inner>,
    /// Signalled whenever something starts or ends.
    changed: Notify,
}

impl<'e> Queue<'e> {
    /// The tasks of `board`, run with `ensemble` as the worker `worker`,
    /// keeping what it runs in `runs`.
    pub fn new(ensemble: &'e Ensemble, runs: Runs, board: impl Board + 'e, worker: &str) -> Self {
        Queue {
            ensemble,
            board: Box::new(board),
            worker: worker.to_string(),
            lease: LEASE,
            runs,
            answers_only: false,
            paused: Arc::new(AtomicBool::new(false)),
            inner: Mutex::new(Inner::default()),
            changed: Notify::new(),
        }
    }

    /// Take no new task while `paused` is set; runs already going finish.
    pub fn with_paused(mut self, paused: Arc<AtomicBool>) -> Self {
        self.paused = paused;
        self
    }

    /// Run only the tasks offered on a model alone, which need no folder:
    /// for a project the worker has no folder for.
    pub fn answers_only(mut self) -> Self {
        self.answers_only = true;
        self
    }

    /// Claims that last `lease` unless renewed, in place of [`LEASE`].
    pub fn with_lease(mut self, lease: Duration) -> Self {
        self.lease = lease;
        self
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Resolves at the next change. Made before what it waits for is looked
    /// at, so a change in between is not missed.
    fn watch(&self) -> Pin<Box<Notified<'_>>> {
        let mut changed = Box::pin(self.changed.notified());
        changed.as_mut().enable();
        changed
    }

    /// Record what the run of task `id` is doing now.
    fn note(&self, id: &str, line: &str) {
        self.runs.log(id, line);
    }

    /// Run every task of the board that may start, oldest id first, as the
    /// worker's harnesses and models allow, until [`Queue::close`] and the
    /// runs left end. The board is looked at again every few seconds, and at
    /// once when a run ends.
    pub async fn work(&self) {
        let mut runs: FuturesUnordered<Run<'_>> = FuturesUnordered::new();
        loop {
            let changed = self.watch();
            // The runs go on while the board is looked at: a run renewing its
            // claim and the look share one link to the hub.
            let look = self.look();
            tokio::pin!(look);
            let looked = loop {
                tokio::select! {
                    looked = &mut look => break looked,
                    Some(()) = runs.next(), if !runs.is_empty() => {}
                }
            };
            for (ticket, held, cancel) in looked.claimed {
                runs.push(Box::pin(async move {
                    match held {
                        Held::Pair(taken) => self.run_ticket(ticket, taken, &cancel).await,
                        Held::Alone(taken) => self.run_alone(ticket, taken, &cancel).await,
                    }
                }));
            }
            for (id, why) in looked.unfit {
                self.note(&id, &format!("gave it back: {why}"));
                if let Err(e) = self.board.give_back(&id, &self.worker, &why).await {
                    self.note(&id, &format!("could not give it back: {e}"));
                }
            }
            if runs.is_empty() && looked.closed {
                return;
            }
            tokio::select! {
                Some(()) = runs.next(), if !runs.is_empty() => {}
                () = changed => {}
                () = tokio::time::sleep(SCAN_EVERY) => {}
            }
        }
    }

    /// The harness and the model the hub offers `task` to this worker on,
    /// when it may start here: not ended, not asking, not waiting for its gate
    /// to be confirmed or another task, not running on another worker, and
    /// not given back by this one.
    fn offered<'t>(&self, task: &'t Task, all: &[Task]) -> Option<(&'t str, &'t str)> {
        let Pick::Offered { assignment } = &task.pick else {
            return None;
        };
        let may = assignment.worker == self.worker
            && task.status.is_none()
            && task.question.is_none()
            && !task.gate_unconfirmed
            && task.running_on.as_ref().is_none_or(|n| *n == self.worker)
            && !task.given_back.iter().any(|g| g.worker == self.worker)
            && waiting_for(&task.ticket, all).is_empty();
        may.then_some((assignment.harness.as_str(), assignment.model.as_str()))
    }

    /// The board's tasks. A board that cannot be reached is said once, until
    /// it can again.
    async fn scan(&self) -> Vec<Task> {
        match self.board.scan().await {
            Ok(all) => {
                self.lock().board_down = false;
                all
            }
            Err(e) => {
                let mut inner = self.lock();
                if !inner.board_down {
                    inner.board_down = true;
                    eprintln!(
                        "ensemble: cannot read the tasks on {}: {e}; trying again",
                        self.board.place()
                    );
                }
                Vec::new()
            }
        }
    }

    /// One look at what to start: the tasks the hub offers this worker,
    /// each claimed with the pair the hub chose for it once that is free.
    async fn look(&self) -> Looked {
        if self.paused.load(Ordering::Relaxed) {
            let closed = self.lock().closed;
            return Looked {
                claimed: Vec::new(),
                closed,
                unfit: Vec::new(),
            };
        }
        let all = self.scan().await;
        let means = self.ensemble.means();
        // Taken a pair for, to claim on the board.
        let mut picked = Vec::new();
        let mut unfit = Vec::new();
        let closed = {
            let mut inner = self.lock();
            let closed = inner.closed;
            for task in all.iter().filter(|_| !closed) {
                let ticket = &task.ticket;
                if inner.live.contains_key(&ticket.id) {
                    continue;
                }
                let Some((harness, model)) = self.offered(task, &all) else {
                    continue;
                };
                let alone = harness == ALONE;
                if alone && ticket.gate.is_some() {
                    unfit.push((
                        ticket.id.clone(),
                        format!(
                            "{}: a task with a gate is not answered by a model alone, as its gate runs in a worktree",
                            self.worker
                        ),
                    ));
                    continue;
                }
                if !alone && self.answers_only {
                    // The worker gets the project's folder for it.
                    continue;
                }
                let taken = if alone {
                    means.take_alone(model).map(|t| t.map(Held::Alone))
                } else {
                    means.take(harness, model).map(|t| t.map(Held::Pair))
                };
                let taken = match taken {
                    Ok(Some(taken)) => taken,
                    Ok(None) => {
                        if inner.waits.insert(ticket.id.clone()) {
                            let what = if alone {
                                model.to_string()
                            } else {
                                format!("{harness} on {model}")
                            };
                            self.note(&ticket.id, &format!("waiting for {what} to be free"));
                        }
                        continue;
                    }
                    Err(why) => {
                        unfit.push((ticket.id.clone(), format!("{}: {why}", self.worker)));
                        continue;
                    }
                };
                let cancel = Arc::new(AtomicBool::new(false));
                inner.live.insert(
                    ticket.id.clone(),
                    Live {
                        cancel: cancel.clone(),
                        asked: false,
                    },
                );
                picked.push((ticket.clone(), taken, cancel));
            }
            closed
        };
        let mut claimed = Vec::new();
        for (ticket, taken, cancel) in picked {
            // An answer leaves nothing in a folder: any worker may go on.
            let movable = matches!(taken, Held::Alone(_)) || self.movable(&ticket);
            match self
                .board
                .claim(&ticket.id, &self.worker, self.lease, movable)
                .await
            {
                Ok(Claim::Taken) => {
                    self.lock().waits.remove(&ticket.id);
                    claimed.push((ticket, taken, cancel));
                }
                // Another worker was first, or the hub could not be asked:
                // the next look tries again.
                Ok(Claim::Refused(_)) | Err(_) => {
                    self.lock().live.remove(&ticket.id);
                    drop(taken);
                }
            }
        }
        Looked {
            claimed,
            closed,
            unfit,
        }
    }

    /// Keep this worker's claim on task `id` while it runs: renewed four times
    /// a lease. Someone cancelling the task, or the claim lost to another
    /// worker (or not renewed for a whole lease), stops the run through
    /// `cancel`; a lost claim also sets `lost`. Never resolves.
    async fn hold(&self, id: &str, cancel: &AtomicBool, lost: &AtomicBool) {
        let mut failing: Option<Instant> = None;
        loop {
            tokio::time::sleep(self.lease / 4).await;
            match self.board.renew(id, &self.worker, self.lease).await {
                Ok(Renewal::Kept) => failing = None,
                Ok(Renewal::Cancel) => {
                    if let Some(live) = self.lock().live.get_mut(id) {
                        live.asked = true;
                    }
                    cancel.store(true, Ordering::Relaxed);
                }
                Ok(Renewal::Lost) => {
                    lost.store(true, Ordering::Relaxed);
                    cancel.store(true, Ordering::Relaxed);
                }
                Err(_) => {
                    if failing.get_or_insert_with(Instant::now).elapsed() >= self.lease {
                        lost.store(true, Ordering::Relaxed);
                        cancel.store(true, Ordering::Relaxed);
                    }
                }
            }
        }
    }

    /// The repository `ticket` works in: the loop's, or a folder of it the
    /// ticket's `repo` names.
    fn project_of(&self, ticket: &Ticket) -> Result<PathBuf, String> {
        let workdir = self
            .ensemble
            .workdir()
            .map_err(|e| format!("no project directory to work in: {e}"))?;
        match ticket.repo.as_deref() {
            Some(repo) => ensemble_core::workspace::resolve_repo(&workdir, repo),
            None => Ok(workdir),
        }
    }

    /// Whether a run of `ticket` here could be carried on elsewhere: its
    /// branch can be pushed to the repository's remote. Without one, the
    /// work is in this computer's folder, so the task stays with this worker
    /// once it has run.
    fn movable(&self, ticket: &Ticket) -> bool {
        self.project_of(ticket)
            .is_ok_and(|project| blocking(|| worktree::has_remote(&project)))
    }

    /// Push the task's branch, when its repository has a remote, and say
    /// where it is for the next run, wherever that is.
    fn push(&self, ticket: &Ticket, wt: &worktree::Worktree) -> Option<Progress> {
        if !blocking(|| worktree::has_remote(&wt.dir)) {
            return None;
        }
        match blocking(|| worktree::push(wt)) {
            Ok(commit) => {
                self.note(
                    &ticket.id,
                    &format!("pushed {} at {commit} to {}", wt.branch, worktree::REMOTE),
                );
                Some(Progress {
                    node: self.worker.clone(),
                    branch: wt.branch.clone(),
                    commit,
                })
            }
            Err(e) => {
                self.note(
                    &ticket.id,
                    &format!("{} could not be pushed: {e}", wt.branch),
                );
                None
            }
        }
    }

    /// Tell the board how a run of `id` ended, trying again when the hub
    /// cannot be reached; a run whose end is never told is run again once its
    /// claim runs out.
    async fn tell(&self, id: &str, end: Option<End>, progress: Option<Progress>) {
        let mut said = String::new();
        for attempt in 1..=FINISH_ATTEMPTS {
            let told = match &end {
                Some(end) => {
                    self.board
                        .finish(id, &self.worker, end.clone(), progress.clone())
                        .await
                }
                None => self.board.release(id, &self.worker, progress.clone()).await,
            };
            match told {
                Ok(()) => return,
                Err(e) => said = e,
            }
            if attempt < FINISH_ATTEMPTS {
                tokio::time::sleep(SCAN_EVERY).await;
            }
        }
        self.note(
            id,
            &format!("the hub was not told how this run ended: {said}"),
        );
        eprintln!(
            "ensemble: {}: cannot tell {} how {id} ended: {said}",
            self.worker,
            self.board.place()
        );
    }

    async fn run_ticket(&self, ticket: Ticket, taken: Taken, cancel: &AtomicBool) {
        let since = SystemTime::now();
        // What it asked and was answered, and where the work of an earlier
        // run was pushed.
        let detail = self.board.get(&ticket.id).await.ok().flatten();
        let carried = detail
            .as_ref()
            .and_then(|d| d.progress.as_ref())
            .map(|p| p.commit.clone());
        let place = self.project_of(&ticket).and_then(|project| {
            self.note(&ticket.id, "preparing a git worktree");
            let root = self.runs.root();
            blocking(|| worktree::prepare_from(&project, root, &ticket.id, carried.as_deref()))
        });
        let ran_on = RanOn {
            harness: taken.spec.kind().to_string(),
            model: taken.spec.model().to_string(),
        };
        let lost = AtomicBool::new(false);
        let work = async {
            match &place {
                Ok(wt) => {
                    self.work_on(&ticket, detail.as_ref(), &wt.dir, taken, cancel)
                        .await
                }
                Err(e) => (RunResult::err(e.clone()), Vec::new(), ran_on, None),
            }
        };
        let (mut result, mut extra, ran_on, gate_failed) = tokio::select! {
            done = work => done,
            () = self.hold(&ticket.id, cancel, &lost) => unreachable!("holding never ends"),
        };
        self.changed.notify_waiters();
        let lost = lost.load(Ordering::Relaxed);
        // Commit the work on the task's branch, unless the loop ended under
        // it: then the worktree is left as it is, for the next run.
        let asked = self.lock().live.get(&ticket.id).is_some_and(|l| l.asked);
        let interrupted_now = cancel.load(Ordering::Relaxed) && !asked;
        // A question pauses the task: its worktree stays as it is until the
        // answer comes and the task goes on.
        let question = (!result.is_error && !cancel.load(Ordering::Relaxed))
            .then(|| question_in(&result.text))
            .flatten();
        if let Some(question) = &question {
            self.note(&ticket.id, &format!("needs input: {question}"));
        }
        // Its work to be done again after its gate failed stays on its branch
        // too, for the next run, wherever it is.
        let again = gate_failed.is_some() && !interrupted_now;
        if let Ok(wt) = &place
            && !interrupted_now
            && question.is_none()
            && !again
        {
            extra.push(("branch", wt.branch.clone()));
            let message = format!("{}: {}", ticket.id, ticket.title);
            let note = match blocking(|| worktree::commit(wt, &message)) {
                Ok(Some(sha)) => {
                    extra.push(("commit", sha.clone()));
                    format!(
                        "[work committed on branch {} as {sha}; Ensemble does not merge it]",
                        wt.branch
                    )
                }
                Ok(None) => format!("[no changes to commit on branch {}]", wt.branch),
                Err(e) => format!(
                    "[the work in {} could not be committed: {e}]",
                    wt.dir.display()
                ),
            };
            result.text = format!("{}\n{note}", result.text);
        }
        // A run that stops unfinished keeps what it did so far on its branch,
        // and the branch goes to the remote, for the next run wherever it is.
        let progress = match &place {
            Ok(wt) if !lost => {
                if interrupted_now || question.is_some() || again {
                    let message = format!("{}: work so far", ticket.id);
                    if let Err(e) = blocking(|| worktree::commit(wt, &message)) {
                        self.note(
                            &ticket.id,
                            &format!("the work so far was not committed: {e}"),
                        );
                    }
                }
                self.push(&ticket, wt)
            }
            _ => None,
        };
        let end = if lost {
            // Another worker runs it now; what this run did stays here.
            self.note(
                &ticket.id,
                "stopped: this worker's claim on the task ran out, and another worker runs it now",
            );
            None
        } else if interrupted_now {
            // The loop ended under it: put back, to run again.
            Some(None)
        } else if let Some(gate) = gate_failed.filter(|_| again) {
            Some(Some(End::Retry {
                harness: ran_on.harness,
                model: ran_on.model,
                gate,
            }))
        } else if let Some(question) = question {
            Some(Some(End::Ask {
                question,
                reply: result.text.clone(),
                repository: false,
            }))
        } else {
            let status = if asked {
                Status::Cancelled
            } else if result.is_error {
                Status::Failed
            } else {
                Status::Done
            };
            Some(Some(End::Result {
                status,
                harness: ran_on.harness,
                model: ran_on.model,
                started: utc(since),
                extra: extra.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
                text: result.text.clone(),
            }))
        };
        if let Some(end) = end {
            self.tell(&ticket.id, end, progress).await;
        }
        self.lock().live.remove(&ticket.id);
        self.changed.notify_waiters();
    }

    /// Ask the model `taken` holds to answer `ticket` alone, in one request,
    /// with no worktree, and tell the hub its answer: the task's result, or
    /// the question it ends with.
    async fn run_alone(&self, ticket: Ticket, taken: TakenAlone, cancel: &AtomicBool) {
        let since = SystemTime::now();
        let detail = self.board.get(&ticket.id).await.ok().flatten();
        let mut prompt = format!("Task: {}\n\n{}", ticket.title, ticket.prompt());
        let attempts = detail.as_ref().map_or(&[][..], |d| &d.task.attempts[..]);
        if !attempts.is_empty() {
            prompt.push_str("\n\nEarlier runs of this task, and what came of them:");
            for a in attempts {
                prompt.push_str(&format!("\n- {}: {}", a.assignment.name(), a.outcome));
            }
        }
        prompt.push_str(&asked_before(detail.as_ref()));
        prompt.push_str(&ask_line());
        let (name, model) = (taken.alone.name(), taken.alone.model_name());
        self.note(&ticket.id, &format!("asking {name}"));
        let lost = AtomicBool::new(false);
        let work = async {
            let answered = self.ensemble.answer(&taken, &prompt, cancel).await;
            drop(taken);
            answered
        };
        let answered = tokio::select! {
            answered = work => answered,
            () = self.hold(&ticket.id, cancel, &lost) => unreachable!("holding never ends"),
        };
        self.changed.notify_waiters();
        let asked = self.lock().live.get(&ticket.id).is_some_and(|l| l.asked);
        let stopped = cancel.load(Ordering::Relaxed);
        let result = match answered {
            Ok(out) => RunResult::ok(format!("{}\n\n[{name}: one reply]", out.text)),
            Err(e) => RunResult::err(format!("the run failed ({name}): {e}")),
        };
        let question = (!result.is_error && !stopped)
            .then(|| question_in(&result.text))
            .flatten();
        let end = if lost.load(Ordering::Relaxed) {
            self.note(
                &ticket.id,
                "stopped: this worker's claim on the task ran out, and another worker runs it now",
            );
            None
        } else if stopped && !asked {
            // The loop ended under it: put back, to run again.
            Some(None)
        } else if let Some(question) = question {
            self.note(&ticket.id, &format!("needs input: {question}"));
            Some(Some(End::Ask {
                question,
                reply: result.text.clone(),
                repository: false,
            }))
        } else {
            let status = if asked {
                Status::Cancelled
            } else if result.is_error {
                Status::Failed
            } else {
                Status::Done
            };
            Some(Some(End::Result {
                status,
                harness: ALONE.to_string(),
                model,
                started: utc(since),
                extra: Vec::new(),
                text: result.text.clone(),
            }))
        };
        if let Some(end) = end {
            self.tell(&ticket.id, end, None).await;
        }
        self.lock().live.remove(&ticket.id);
        self.changed.notify_waiters();
    }

    /// Run `taken` on `ticket` in `dir`, then its gate if it has one. A run
    /// whose work does not pass the gate, with runs of the task left, comes
    /// back with how the gate failed, for the hub to choose the assignment of the
    /// next run, which is told. Returns the outcome, front matter for the
    /// result, what the run was on, and how the gate failed when it is to run
    /// again.
    async fn work_on(
        &self,
        ticket: &Ticket,
        detail: Option<&Detail>,
        dir: &Path,
        taken: Taken,
        cancel: &AtomicBool,
    ) -> (
        RunResult,
        Vec<(&'static str, String)>,
        RanOn,
        Option<GateFailed>,
    ) {
        let note = |line: &str| self.note(&ticket.id, line);
        let ran_on = RanOn {
            harness: taken.spec.kind().to_string(),
            model: taken.spec.model().to_string(),
        };
        let mut prompt = ticket.prompt();
        prompt.push_str(&asked_before(detail));
        if let Some(p) = detail
            .and_then(|d| d.progress.as_ref())
            .filter(|p| p.node != self.worker)
        {
            prompt.push_str(&format!(
                "\n\nThis task was started on {}: its work so far is in this folder, committed on {} at {}. Go on from there; do not start over.",
                p.node, p.branch, p.commit
            ));
        }
        if let (Some(gate), Some(failed)) =
            (&ticket.gate, detail.and_then(|d| d.gate_failed.as_ref()))
        {
            prompt.push_str(&format!(
                "\n\nA previous attempt did not pass the check `{}` ({}). Its output:\n```\n{}\n```\n\nIts reply was:\n{}\n\nFix what the check reports.",
                gate.command, failed.ended, failed.output, failed.reply
            ));
        }
        prompt.push_str(&ask_line());
        note(&format!("running on {}", taken.spec.name));
        let result = run_delegation(
            self.ensemble,
            &taken,
            &prompt,
            ticket.context.as_deref(),
            dir,
            &note,
            cancel,
        )
        .await;
        drop(taken);
        let Some(gate) = &ticket.gate else {
            return (result, Vec::new(), ran_on, None);
        };
        let attempts = gate.attempts.max(1);
        let attempt = detail.map_or(0, |d| d.task.gate_failures) + 1;
        let command = serde_json::to_string(&gate.command).expect("a string serializes");
        let reported = |verdict: &str| {
            vec![
                ("gate", command.clone()),
                ("gate_result", verdict.to_string()),
                ("attempts", attempt.to_string()),
            ]
        };
        if result.is_error || cancel.load(Ordering::Relaxed) || question_in(&result.text).is_some()
        {
            return (result, reported("not run"), ran_on, None);
        }
        note(&format!("gate: running `{}`", gate.command));
        let verdict = gate::run(&gate.command, gate.timeout_seconds, dir, cancel).await;
        if verdict.passed {
            let text = format!(
                "{}\n\n[gate: passed on attempt {attempt} of {attempts}]",
                result.text
            );
            return (RunResult::ok(text), reported("passed"), ran_on, None);
        }
        note(&format!(
            "gate: failed ({}) on attempt {attempt} of {attempts}",
            verdict.ended
        ));
        if attempt >= attempts || cancel.load(Ordering::Relaxed) {
            let text = format!(
                "{}\n\n[gate: failed ({}) on attempt {attempt} of {attempts}]\n```\n{}\n```",
                result.text, verdict.ended, verdict.output
            );
            return (RunResult::err(text), reported("failed"), ran_on, None);
        }
        let failed = GateFailed {
            ended: verdict.ended.to_string(),
            output: verdict.output,
            reply: result.text.clone(),
        };
        (result, reported("failed"), ran_on, Some(failed))
    }

    /// Stop every run, and start nothing more, for when the loop ends.
    /// Tasks that were running are put back on the hub, and those that had
    /// not started stay there, for the next run.
    pub fn close(&self) {
        let mut inner = self.lock();
        inner.closed = true;
        for live in inner.live.values() {
            live.cancel.store(true, Ordering::Relaxed);
        }
        drop(inner);
        self.changed.notify_waiters();
    }
}

/// What a run is told of what it asked before and was answered, when it
/// stopped earlier to ask.
fn asked_before(detail: Option<&Detail>) -> String {
    match detail.and_then(|d| d.conversation.as_ref()) {
        Some((questions, reply)) => format!(
            "\n\nYou stopped earlier to ask. The questions and their answers:\n\n{}\n\nYour reply when you last stopped:\n{}\n\nGo on from there.",
            questions.trim(),
            reply.trim()
        ),
        None => String::new(),
    }
}

/// How a run is told to ask.
fn ask_line() -> String {
    format!(
        "\n\nIf you cannot finish without a decision that only the person who asked can make, stop and end your reply with one line: {ASK_MARKER} <your question>"
    )
}

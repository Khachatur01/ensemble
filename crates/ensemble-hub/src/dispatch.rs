//! The hub's task picker at work: it chooses the assignment of each task, a
//! worker of the task's account and the harness and the model it runs it
//! on, by asking a decision model, and offers the task to that worker.
//!
//! A task is chosen for once it may start: made, answered, its gate
//! confirmed, what it waits for done, and not running. The decision models of
//! the hub's `task_picker` are asked in order, the next when one fails, with
//! the task (its title, text, definition of done, project, and what came of
//! its earlier runs) as the state: first the questions a person wrote, then
//! which assignment, among the assignments of the account's workers connected now
//! that every answer's effects allow, those that gave the task back left
//! out. An assignment is a harness and the model it drives or, when an answer
//! says the task only needs an answer (`model_alone`), a model of a worker's
//! pool alone, and then only such a model; never for a task with a gate. Its assignments most likely first, those at least as likely as the
//! picker's least confidence are its candidates, an assignment preferred by an
//! answer first; the first of them that is free is offered the task, and a
//! task whose candidates are all busy waits for one. An answer less likely
//! than its question's least confidence, or no candidate, leaves the choice
//! to the task's account (`needs_choice`), who chooses among the assignments
//! ranked; that choice is kept with the decision, to learn from.
//!
//! With no task picker, or no decision model that answers, a task waits,
//! saying why, and is tried again later. A change to the task picker, its
//! decision models or the assignments connected sends every task decided and
//! not yet offered, or waiting for a choice, back to be chosen again; a
//! worker that goes away before it ran a task offered to it has the task
//! chosen again without it.

use crate::board::{DbBoard, boards};
use crate::picker_learning::{LearningContext, LearningStore, MAX_PROMPT_EXAMPLES, TrackRecord};
use ensemble_backends::decide::{self, Answer, Question};
use ensemble_config::picker::{ASSIGNMENT, NO, YES};
use ensemble_config::{
    Effect, HarnessKind, LlmBackend, PickerQuestion, QuestionKind, TaskPickerSetting, Tier,
};
use ensemble_tasks::tasks::{Answered, Assignment, Decision, Pick, Ranked, Task, utc, waiting_for};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// The most assignments one question offers: Laya takes 100 options at most.
pub const MAX_OPTIONS: usize = 100;

/// How often the tasks are looked at.
const EVERY: Duration = Duration::from_secs(1);

/// How long a task that could not be chosen for waits before it is tried
/// again, at first and at most.
const FIRST_WAIT: Duration = Duration::from_secs(10);
const LONGEST_WAIT: Duration = Duration::from_secs(300);

/// What the assignment choice asks.
const ASSIGNMENT_INSTRUCTIONS: &str = "Which of these assignments should work on this task? Each is a harness, the program that works in the repository, and the model it drives; choose the one whose model fits the task best, by how strong it is and what it is good at.";

/// What the assignment choice asks when an answer said a model alone answers
/// the task.
const ALONE_INSTRUCTIONS: &str = "Which of these models should answer this task? Each answers alone, in one reply, with no harness: it changes no file and runs no command. Choose the one that fits the task best, by how strong it is and what it is good at.";

/// An assignment of a worker connected now, with what its worker says of its
/// model.
#[derive(Debug, Clone, PartialEq)]
pub struct AssignmentNow {
    pub assignment: Assignment,
    /// The provider of the worker's pool its model is on; none for one of
    /// the harness's own.
    pub provider: Option<String>,
    pub tier: Tier,
    pub context_window: Option<u32>,
    pub tools: Option<bool>,
    pub abilities: Option<String>,
}

impl AssignmentNow {
    /// It, as the decision model reads it, optionally enriched with empirical
    /// past outcomes for this user.
    fn describe_with(&self, track: Option<&TrackRecord>) -> String {
        let mut said = self.describe();
        if let Some(t) = track {
            said.push_str(&t.describe());
        }
        said
    }

    /// It, as the decision model reads it.
    fn describe(&self) -> String {
        let w = &self.assignment;
        let mut said = if w.alone() {
            format!("{}, a {} model, alone", w.model, self.tier.as_str())
        } else {
            format!(
                "{} driving {}, a {} model",
                w.harness,
                w.model,
                self.tier.as_str()
            )
        };
        if let Some(n) = self.context_window {
            said.push_str(&format!(" with {n} tokens of context"));
        }
        match self.tools.filter(|_| !w.alone()) {
            Some(true) => said.push_str(", that makes tool calls"),
            Some(false) => said.push_str(", that makes no tool calls"),
            None => {}
        }
        said.push_str(&format!(", on the computer {}.", w.worker));
        if let Some(a) = self.abilities.as_deref().filter(|a| !a.trim().is_empty()) {
            said.push_str(&format!(" What it is good and bad at: {}", a.trim()));
        }
        said
    }

    /// Whether `effect` allows it.
    fn fits(&self, effect: &Effect) -> bool {
        match effect {
            Effect::MinTier { tier } => self.tier >= *tier,
            Effect::MinContext { tokens } => self.context_window.is_none_or(|n| n >= *tokens),
            // A model alone is given no tools.
            Effect::NeedsTools => !self.assignment.alone() && self.tools == Some(true),
            Effect::Avoid { .. } => !self.named(effect),
            Effect::Prefer { .. } | Effect::ModelAlone => true,
        }
    }

    /// Whether `effect`, a preference or an avoidance, names its harness or
    /// its model.
    fn named(&self, effect: &Effect) -> bool {
        let (Effect::Prefer { name } | Effect::Avoid { name }) = effect else {
            return false;
        };
        match effect.harness() {
            Some(h) => HarnessKind::parse(&self.assignment.harness) == Some(h),
            None => self.assignment.model == *name,
        }
    }
}

/// A worker connected now: its assignments, and how busy it is.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WorkerNow {
    pub owner: String,
    pub name: String,
    pub assignments: Vec<AssignmentNow>,
    /// The most runs at once of each harness.
    pub harness_limits: BTreeMap<String, u32>,
    /// The most calls at once to each provider of its pool.
    pub provider_limits: BTreeMap<String, u32>,
    /// Runs going on now, on each harness and holding a call of each
    /// provider.
    pub busy_harnesses: BTreeMap<String, u32>,
    pub busy_providers: BTreeMap<String, u32>,
}

/// The task picker, as the hub's settings say now, with its providers.
#[derive(Debug, Clone, PartialEq)]
struct Picking {
    setting: TaskPickerSetting,
    backends: BTreeMap<String, LlmBackend>,
}

/// What a decision came to.
struct Chosen {
    decision: Decision,
    pick: Pick,
}

/// Tasks that could not be chosen for, by account, project and id: when to
/// try again, and how long the last wait was.
type Later = HashMap<(String, String, String), (Instant, Duration)>;

/// The workers connected now.
type Workers = dyn Fn() -> Vec<WorkerNow> + Send + Sync;

/// Called when a task needs its owner to pick an assignment.
type OnNeedsChoice = dyn Fn(&str, &str, &str, &str, &str) + Send + Sync;

/// The hub's task picker at work, on the tasks in `dir`.
pub struct Dispatcher {
    dir: PathBuf,
    workers: Box<Workers>,
    picking: Mutex<Option<Picking>>,
    /// Set when what tasks were chosen of changed.
    stale: AtomicBool,
    /// The assignments connected at the last look, to see them change.
    seen: Mutex<Vec<(String, String, Vec<AssignmentNow>)>>,
    /// Tasks that could not be chosen for, by account, project and id: when
    /// to try again, and how long the last wait was.
    later: Mutex<Later>,
    needs_choice: Option<Box<OnNeedsChoice>>,
}

impl Dispatcher {
    /// The task picker on the tasks in `dir`, choosing of the assignments
    /// `workers` says are connected; with none until [`Dispatcher::apply`].
    pub fn new(dir: &Path, workers: impl Fn() -> Vec<WorkerNow> + Send + Sync + 'static) -> Self {
        Dispatcher {
            dir: dir.to_path_buf(),
            workers: Box::new(workers),
            picking: Mutex::new(None),
            stale: AtomicBool::new(false),
            seen: Mutex::new(Vec::new()),
            later: Mutex::new(HashMap::new()),
            needs_choice: None,
        }
    }

    /// Notify when a task enters `Pick::NeedsChoice`.
    pub fn on_needs_choice(
        mut self,
        cb: impl Fn(&str, &str, &str, &str, &str) + Send + Sync + 'static,
    ) -> Self {
        self.needs_choice = Some(Box::new(cb));
        self
    }

    fn later(&self) -> MutexGuard<'_, Later> {
        self.later.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Choose with `picker`, its decision models reached as `backends` say,
    /// or with none. When it changed, every task decided and not yet
    /// offered is chosen for again.
    pub fn apply(
        &self,
        picker: Option<&TaskPickerSetting>,
        backends: &BTreeMap<String, LlmBackend>,
    ) {
        let now = picker.map(|setting| Picking {
            setting: setting.clone(),
            backends: setting
                .decision_models
                .iter()
                .filter_map(|m| Some((m.provider.clone(), backends.get(&m.provider)?.clone())))
                .collect(),
        });
        let mut picking = self.picking.lock().unwrap_or_else(|e| e.into_inner());
        if *picking != now {
            *picking = now;
            self.stale.store(true, Ordering::Relaxed);
        }
    }

    /// Look at the tasks every second until `stop` is set.
    pub fn work(&self, stop: &AtomicBool, say: &(dyn Fn(&str) + Sync)) {
        let mut failing = false;
        while !stop.load(Ordering::Relaxed) {
            match self.pass() {
                Ok(()) => failing = false,
                Err(e) if !failing => {
                    failing = true;
                    say(&format!("the task picker cannot read the tasks: {e}"));
                }
                Err(_) => {}
            }
            std::thread::sleep(EVERY);
        }
    }

    /// One look at every task: choose the assignment of those that may start,
    /// and offer those chosen for to the first of their candidates that is
    /// free.
    pub fn pass(&self) -> Result<(), String> {
        let workers = (self.workers)();
        let seen: Vec<(String, String, Vec<AssignmentNow>)> = workers
            .iter()
            .map(|r| (r.owner.clone(), r.name.clone(), r.assignments.clone()))
            .collect();
        {
            let mut before = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            if *before != seen {
                *before = seen;
                self.stale.store(true, Ordering::Relaxed);
            }
        }
        let stale = self.stale.swap(false, Ordering::Relaxed);
        if stale {
            self.later().clear();
        }
        let picking = self
            .picking
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut all: Vec<(DbBoard, Vec<Task>, String)> = Vec::new();
        for (owner, project) in boards(&self.dir)? {
            let board = DbBoard::new(&self.dir, &owner, &project);
            let mut tasks = board.list()?;
            if stale {
                let mut changed = false;
                for t in tasks.iter().filter(|t| t.status.is_none()) {
                    changed |= board.reconsider(t.id())?;
                }
                if changed {
                    tasks = board.list()?;
                }
            }
            all.push((board, tasks, project));
        }
        // Runs each worker has been offered and has not started, on each
        // harness and provider, counted as busy.
        let mut offered: HashMap<(String, String), u32> = HashMap::new();
        let mut offered_providers: HashMap<(String, String), u32> = HashMap::new();
        let provider_of = |w: &Assignment, owner: &str| {
            workers
                .iter()
                .find(|r| r.owner == owner && r.name == w.worker)
                .and_then(|r| r.assignments.iter().find(|x| x.assignment == *w))
                .and_then(|x| x.provider.clone())
        };
        for (board, tasks, _) in &all {
            for t in tasks
                .iter()
                .filter(|t| t.status.is_none() && t.running_on.is_none())
            {
                if let Pick::Offered { assignment } = &t.pick {
                    let owner = board.owner();
                    *offered
                        .entry((key(owner, &assignment.worker), assignment.harness.clone()))
                        .or_default() += 1;
                    if let Some(p) = provider_of(assignment, owner) {
                        *offered_providers
                            .entry((key(owner, &assignment.worker), p))
                            .or_default() += 1;
                    }
                }
            }
        }
        for (board, tasks, project) in &all {
            let owner = board.owner();
            let mine: Vec<&WorkerNow> = workers.iter().filter(|r| r.owner == owner).collect();
            for task in tasks.iter().filter(|t| t.status.is_none()) {
                match &task.pick {
                    Pick::Offered { assignment } => {
                        if task.running_on.is_none()
                            && !mine.iter().any(|r| r.name == assignment.worker)
                        {
                            board.withdraw(task.id(), &assignment.worker)?;
                        }
                    }
                    Pick::Undecided { .. } => {
                        if !may_start(task, tasks) {
                            continue;
                        }
                        let at = (owner.to_string(), project.clone(), task.id().to_string());
                        if self
                            .later()
                            .get(&at)
                            .is_some_and(|(when, _)| Instant::now() < *when)
                        {
                            continue;
                        }
                        let chosen = match &picking {
                            None => Err(
                                "there is no task picker: an admin chooses its decision models (`picker set`)".to_string(),
                            ),
                            Some(p) => self.choose(p, owner, task, project, &mine),
                        };
                        match chosen {
                            Ok(chosen) => {
                                self.later().remove(&at);
                                let why_choice = match &chosen.pick {
                                    Pick::NeedsChoice { why } => Some(why.clone()),
                                    _ => None,
                                };
                                board.decide(
                                    task.id(),
                                    task.round,
                                    chosen.decision,
                                    chosen.pick,
                                )?;
                                if let Some(why) = why_choice
                                    && let Some(cb) = &self.needs_choice
                                {
                                    cb(owner, project, task.id(), &task.ticket.title, &why);
                                }
                            }
                            Err(why) => {
                                let mut later = self.later();
                                let wait = later
                                    .get(&at)
                                    .map_or(FIRST_WAIT, |(_, w)| (*w * 2).min(LONGEST_WAIT));
                                later.insert(at, (Instant::now() + wait, wait));
                                drop(later);
                                board.wait(task.id(), task.round, &why)?;
                            }
                        }
                    }
                    Pick::Decided | Pick::NeedsChoice { .. } => {}
                }
            }
            // What was decided, now or before, is offered once a candidate
            // is free.
            for task in board.list()?.iter().filter(|t| t.status.is_none()) {
                if task.pick != Pick::Decided {
                    continue;
                }
                let Some(decision) = &task.decision else {
                    continue;
                };
                let present: Vec<&Assignment> = decision
                    .candidates
                    .iter()
                    .filter(|w| {
                        mine.iter().any(|r| {
                            r.name == w.worker && r.assignments.iter().any(|x| x.assignment == **w)
                        })
                    })
                    .collect();
                if present.is_empty() {
                    // None of them is there any more: chosen for again.
                    board.reconsider(task.id())?;
                    continue;
                }
                let free = present.into_iter().find(|w| {
                    let Some(r) = mine.iter().find(|r| r.name == w.worker) else {
                        return false;
                    };
                    let k = key(owner, &r.name);
                    let runs = r.busy_harnesses.get(&w.harness).copied().unwrap_or(0)
                        + offered
                            .get(&(k.clone(), w.harness.clone()))
                            .copied()
                            .unwrap_or(0);
                    // A model alone holds no harness, only its provider's call.
                    let harness_free =
                        w.alone() || runs < r.harness_limits.get(&w.harness).copied().unwrap_or(1);
                    let provider = r
                        .assignments
                        .iter()
                        .find(|x| x.assignment == **w)
                        .and_then(|x| x.provider.clone());
                    let provider_free = provider.as_ref().is_none_or(|p| {
                        let calls = r.busy_providers.get(p).copied().unwrap_or(0)
                            + offered_providers
                                .get(&(k.clone(), p.clone()))
                                .copied()
                                .unwrap_or(0);
                        r.provider_limits.get(p).is_none_or(|max| calls < *max)
                    });
                    harness_free && provider_free
                });
                if let Some(w) = free
                    && board.offer(task.id(), w)?
                {
                    let k = key(owner, &w.worker);
                    *offered.entry((k.clone(), w.harness.clone())).or_default() += 1;
                    if let Some(p) = provider_of(w, owner) {
                        *offered_providers.entry((k, p)).or_default() += 1;
                    }
                }
            }
        }
        Ok(())
    }

    /// Ask the decision models of `picking`, in order, to choose the assignment
    /// of `task` of `project`, among the assignments of `workers`, its account's.
    /// Why none could, when none could.
    fn choose(
        &self,
        picking: &Picking,
        owner: &str,
        task: &Task,
        project: &str,
        workers: &[&WorkerNow],
    ) -> Result<Chosen, String> {
        let options: Vec<&AssignmentNow> = workers
            .iter()
            .filter(|r| !task.given_back.iter().any(|g| g.worker == r.name))
            .filter(|r| task.pinned_to.as_ref().is_none_or(|p| *p == r.name))
            .flat_map(|r| r.assignments.iter())
            .collect();
        if options.is_empty() {
            return Err(match &task.pinned_to {
                Some(p) => format!("its work is in {p}'s folder, and {p} is not connected"),
                None => "no worker of its account that may take it is connected".to_string(),
            });
        }
        let learning = LearningStore::new(&self.dir)
            .context_for(owner, project, &task.ticket, MAX_PROMPT_EXAMPLES)
            .unwrap_or_default();
        let mut failed = Vec::new();
        for m in &picking.setting.decision_models {
            let name = format!("{}:{}", m.provider, m.model);
            let Some(backend) = picking.backends.get(&m.provider) else {
                failed.push(format!("{name}: its provider cannot be reached"));
                continue;
            };
            match ask(
                backend,
                &m.model,
                &picking.setting,
                task,
                project,
                &options,
                workers,
                &learning,
            ) {
                Ok(mut chosen) => {
                    chosen.decision.by = name;
                    return Ok(chosen);
                }
                Err(e) => failed.push(format!("{name}: {e}")),
            }
        }
        Err(format!("no decision model answered: {}", failed.join("; ")))
    }
}

/// `<owner>/<worker>`, a worker of an account.
fn key(owner: &str, worker: &str) -> String {
    format!("{owner}/{worker}")
}

/// Whether `task`, not ended, may start: answered, its gate confirmed, what
/// it waits for done, and not running.
fn may_start(task: &Task, all: &[Task]) -> bool {
    task.status.is_none()
        && task.question.is_none()
        && !task.gate_unconfirmed
        && task.running_on.is_none()
        && waiting_for(&task.ticket, all).is_empty()
}

/// The task, as a decision model is told of it, enriched with relevant past
/// choices made by this task's owner.
fn state(task: &Task, project: &str, learning: &LearningContext) -> Value {
    let t = &task.ticket;
    let attempts: Vec<Value> = task
        .attempts
        .iter()
        .map(|a| json!({ "assignment": a.assignment.name(), "outcome": a.outcome }))
        .collect();
    let mut out = json!({
        "project": project,
        "title": t.title,
        "task": t.text,
        "definition_of_done": t.definition_of_done,
        "goal": t.goal,
        "constraints": t.constraints,
        "earlier_runs": attempts,
    });
    if !learning.past_choices.is_empty() {
        out["past_choices"] = json!(learning.past_choices);
    }
    out
}

/// `q`, as it is asked.
fn question(q: &PickerQuestion) -> Question {
    let instructions = q.instructions.clone();
    match q.kind {
        QuestionKind::Choice => Question::Choice {
            instructions,
            criteria: q
                .answers
                .iter()
                .map(|a| (a.name.clone(), a.description.clone()))
                .collect(),
        },
        QuestionKind::Score => Question::Score {
            instructions: format!(
                "{instructions} Levels, lowest first: {}",
                q.answers
                    .iter()
                    .map(|a| format!("{}: {}", a.name, a.description))
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
            criteria: q.answers.iter().map(|a| a.name.clone()).collect(),
        },
        QuestionKind::Noul => Question::Noul { instructions },
    }
}

/// What `answer` answered `q`: the answer taken, its probability, and every
/// answer's.
fn read(q: &PickerQuestion, answer: &Answer) -> Result<Answered, String> {
    let names: Vec<&str> = q.answers.iter().map(|a| a.name.as_str()).collect();
    let (taken, probabilities): (String, BTreeMap<String, f64>) = match (q.kind, answer) {
        (
            QuestionKind::Choice,
            Answer::Choice {
                choice,
                probabilities,
                ..
            },
        ) => {
            if !names.contains(&choice.as_str()) {
                return Err(format!(
                    "{} was answered '{choice}', not one of its answers",
                    q.name
                ));
            }
            (choice.clone(), probabilities.clone())
        }
        (
            QuestionKind::Score,
            Answer::Score {
                probabilities,
                score,
                ..
            },
        ) => {
            // Each level's probability, by its number.
            let by_name: BTreeMap<String, f64> = names
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    (
                        n.to_string(),
                        probabilities.get(&i.to_string()).copied().unwrap_or(0.0),
                    )
                })
                .collect();
            let level = if by_name.values().any(|p| *p > 0.0) {
                names
                    .iter()
                    .copied()
                    .max_by(|a, b| by_name[*a].total_cmp(&by_name[*b]))
                    .unwrap_or_default()
                    .to_string()
            } else {
                let i = (score.round().max(0.0) as usize).min(names.len().saturating_sub(1));
                names.get(i).copied().unwrap_or_default().to_string()
            };
            (level, by_name)
        }
        (QuestionKind::Noul, Answer::Noul { noul }) => {
            let taken = if *noul >= 0.5 { YES } else { NO };
            let probabilities =
                BTreeMap::from([(YES.to_string(), *noul), (NO.to_string(), 1.0 - noul)]);
            (taken.to_string(), probabilities)
        }
        _ => {
            return Err(format!(
                "{} was answered as another type of question",
                q.name
            ));
        }
    };
    Ok(Answered {
        question: q.name.clone(),
        probability: probabilities.get(&taken).copied().unwrap_or(0.0),
        answer: taken,
        probabilities,
    })
}

/// Ask the decision model `model` of `backend` to choose the assignment of
/// `task` among `options`, by `picker`: its questions first, then the assignment.
#[allow(clippy::too_many_arguments)]
fn ask(
    backend: &LlmBackend,
    model: &str,
    picker: &TaskPickerSetting,
    task: &Task,
    project: &str,
    options: &[&AssignmentNow],
    workers: &[&WorkerNow],
    learning: &LearningContext,
) -> Result<Chosen, String> {
    let mut state = state(task, project, learning);
    let mut answered = Vec::new();
    let mut unsure = Vec::new();
    let mut alone_unsure = false;
    let mut effects: Vec<Effect> = Vec::new();
    if !picker.questions.is_empty() {
        let asked: BTreeMap<String, Question> = picker
            .questions
            .iter()
            .map(|q| (q.name.clone(), question(q)))
            .collect();
        let answers = decide::decide(backend, model, &state, &asked).map_err(|e| e.to_string())?;
        for q in &picker.questions {
            let a = answers
                .answers
                .get(&q.name)
                .ok_or_else(|| format!("it did not answer {}", q.name))?;
            let a = read(q, a)?;
            if a.probability < q.min_confidence {
                if q.answers
                    .iter()
                    .any(|ans| ans.effects.contains(&Effect::ModelAlone))
                {
                    alone_unsure = true;
                }
                unsure.push(format!(
                    "{} is {} at {:.2}, less than {}",
                    q.name, a.answer, a.probability, q.min_confidence
                ));
            }
            if let Some(found) = q.answers.iter().find(|x| x.name == a.answer) {
                effects.extend(found.effects.iter().cloned());
            }
            answered.push(a);
        }
        state["answers"] = json!(
            answered
                .iter()
                .map(|a| (a.question.clone(), json!(a.answer)))
                .collect::<serde_json::Map<_, _>>()
        );
    }
    // A model alone answers the task only when an answer says so, and then
    // nothing else does — unless no model-alone is connected on an ungated
    // task, in which case harnesses remain eligible rather than stalling empty.
    let wants_alone = effects.contains(&Effect::ModelAlone);
    let has_alone = options.iter().any(|w| w.assignment.alone());
    let alone = wants_alone && (task.ticket.gate.is_some() || has_alone);
    let mut fitting: Vec<&AssignmentNow> = options
        .iter()
        .copied()
        .filter(|w| w.assignment.alone() == alone)
        .filter(|w| effects.iter().all(|e| w.fits(e)))
        .collect();
    let decision = |ranked: Vec<Ranked>, candidates: Vec<Assignment>| Decision {
        at: utc(SystemTime::now()),
        by: String::new(),
        answers: answered.clone(),
        ranked,
        candidates,
        picked_by_person: None,
    };
    let unranked = |include_alone: bool, include_harness: bool| -> Vec<Ranked> {
        options
            .iter()
            .filter(|w| {
                (w.assignment.alone() && include_alone)
                    || (!w.assignment.alone() && include_harness)
            })
            .map(|w| Ranked {
                assignment: w.assignment.clone(),
                probability: 0.0,
            })
            .collect()
    };
    if wants_alone && task.ticket.gate.is_some() {
        // Its gate runs in a worktree, which a model alone has not.
        return Ok(Chosen {
            decision: decision(unranked(false, true), Vec::new()),
            pick: Pick::NeedsChoice {
                why: "it only needs an answer, the decision model says, but it has a gate, which runs in a worktree: a model alone cannot work on it, so choose a harness, or take its gate away".into(),
            },
        });
    }
    if fitting.is_empty() {
        let written: Vec<String> = effects.iter().map(Effect::written).collect();
        // When nothing fits the strict filter, show every legal option (harnesses
        // and, if ungated, models alone) so a person can override and teach the picker.
        let legal_alone = task.ticket.gate.is_none();
        return Ok(Chosen {
            decision: decision(unranked(legal_alone, true), Vec::new()),
            pick: Pick::NeedsChoice {
                why: format!(
                    "no assignment connected fits the answers ({})",
                    written.join(", ")
                ),
            },
        });
    }
    if fitting.len() > MAX_OPTIONS {
        // The busiest and the weakest are left out first.
        let busy = |w: &AssignmentNow| {
            workers
                .iter()
                .find(|r| r.name == w.assignment.worker)
                .and_then(|r| r.busy_harnesses.get(&w.assignment.harness).copied())
                .unwrap_or(0)
        };
        fitting.sort_by_key(|w| (busy(w), std::cmp::Reverse(w.tier)));
        fitting.truncate(MAX_OPTIONS);
    }
    let names: Vec<String> = fitting.iter().map(|w| w.assignment.name()).collect();
    let asked = BTreeMap::from([(
        ASSIGNMENT.to_string(),
        Question::Choice {
            instructions: if alone {
                ALONE_INSTRUCTIONS
            } else {
                ASSIGNMENT_INSTRUCTIONS
            }
            .into(),
            criteria: fitting
                .iter()
                .zip(&names)
                .map(|(w, n)| {
                    let track = learning
                        .track_records
                        .get(&(w.assignment.harness.clone(), w.assignment.model.clone()));
                    (n.clone(), w.describe_with(track))
                })
                .collect(),
        },
    )]);
    let answers = decide::decide(backend, model, &state, &asked).map_err(|e| e.to_string())?;
    let Some(Answer::Choice { probabilities, .. }) = answers.answers.get(ASSIGNMENT) else {
        return Err("it did not choose an assignment".into());
    };
    let mut ranked: Vec<Ranked> = fitting
        .iter()
        .zip(&names)
        .map(|(w, n)| Ranked {
            assignment: w.assignment.clone(),
            probability: probabilities.get(n).copied().unwrap_or(0.0),
        })
        .collect();
    ranked.sort_by(|a, b| b.probability.total_cmp(&a.probability));
    let likely: Vec<&Ranked> = ranked
        .iter()
        .filter(|r| r.probability >= picker.assignment_min_confidence)
        .collect();
    // An assignment an answer prefers goes first.
    let preferred = |r: &Ranked| {
        fitting.iter().any(|w| {
            w.assignment == r.assignment
                && effects
                    .iter()
                    .any(|e| matches!(e, Effect::Prefer { .. }) && w.named(e))
        })
    };
    let candidates: Vec<Assignment> = likely
        .iter()
        .filter(|r| preferred(r))
        .chain(likely.iter().filter(|r| !preferred(r)))
        .map(|r| r.assignment.clone())
        .collect();
    let pick = if !unsure.is_empty() {
        // When unsure whether a model alone or a harness fits, include both sides
        // (for ungated tasks) so the person can pick either and teach the picker.
        if alone_unsure && task.ticket.gate.is_none() {
            for w in options {
                if !ranked.iter().any(|r| r.assignment == w.assignment) {
                    ranked.push(Ranked {
                        assignment: w.assignment.clone(),
                        probability: 0.0,
                    });
                }
            }
        }
        Pick::NeedsChoice {
            why: format!("the decision model is not sure: {}", unsure.join("; ")),
        }
    } else if candidates.is_empty() {
        Pick::NeedsChoice {
            why: format!(
                "no assignment is at least {} likely: the likeliest, {}, is {:.2}",
                picker.assignment_min_confidence,
                ranked[0].assignment.name(),
                ranked[0].probability
            ),
        }
    } else {
        Pick::Decided
    };
    Ok(Chosen {
        decision: decision(ranked, candidates),
        pick,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ensemble_backends::testing::{answers, decision_server};
    use ensemble_config::picker::template;
    use ensemble_config::{BackendSettings, ModelSetting};
    use ensemble_core::workspace::testing::TempDir;
    use ensemble_tasks::tasks::{ALONE, Gate, Ticket};
    use std::sync::Arc;

    /// What the stub decision model answers: for each question, the answer
    /// whose name holds the text given for it, else the first, with the
    /// probability given.
    type Answering = Arc<Mutex<BTreeMap<String, (String, f64)>>>;

    struct Hub {
        tmp: TempDir,
        workers: Arc<Mutex<Vec<WorkerNow>>>,
        answering: Answering,
        dispatcher: Dispatcher,
        stub: ensemble_backends::testing::ModelServer,
    }

    impl Hub {
        fn new() -> Hub {
            let tmp = TempDir::new();
            let workers: Arc<Mutex<Vec<WorkerNow>>> = Arc::default();
            let answering: Answering = Arc::default();
            let said = answering.clone();
            let stub = decision_server(move |asked| {
                let said = said.lock().unwrap();
                answers(asked, |question, options| {
                    let (want, p) = said.get(question).cloned().unwrap_or(("".into(), 0.9));
                    let found = options
                        .iter()
                        .find(|o| !want.is_empty() && o.contains(&want))
                        .unwrap_or(&options[0]);
                    (found.clone(), p)
                })
            });
            let seen = workers.clone();
            let dispatcher = Dispatcher::new(&tmp.0, move || seen.lock().unwrap().clone());
            Hub {
                tmp,
                workers,
                answering,
                dispatcher,
                stub,
            }
        }

        /// The task picker: the stub, sure of the assignment at least `min`, asking
        /// `questions` first.
        fn picker(&self, min: f64, questions: Vec<PickerQuestion>) {
            let setting = TaskPickerSetting {
                decision_models: vec![ModelSetting {
                    provider: "laya".into(),
                    model: "stub".into(),
                }],
                assignment_min_confidence: min,
                questions,
            };
            let backends = BTreeMap::from([(
                "laya".to_string(),
                LlmBackend {
                    name: "laya".into(),
                    timeout_seconds: 5,
                    settings: BackendSettings::Decision {
                        base_url: self.stub.url.clone(),
                        api_key: None,
                    },
                },
            )]);
            self.dispatcher.apply(Some(&setting), &backends);
        }

        fn answer(&self, question: &str, with: &str, p: f64) {
            self.answering
                .lock()
                .unwrap()
                .insert(question.into(), (with.into(), p));
        }

        fn board(&self) -> DbBoard {
            DbBoard::new(&self.tmp.0, "ana", "shop")
        }

        fn task(&self, id: &str) -> Task {
            self.board().detail(id).unwrap().unwrap().task
        }

        fn add(&self) -> String {
            self.board()
                .add(&Ticket {
                    title: "Fix the cart".into(),
                    text: "The cart loses items.".into(),
                    definition_of_done: "Items stay.".into(),
                    ..Ticket::default()
                })
                .unwrap()
        }
    }

    fn assignment(worker: &str, harness: &str, model: &str) -> Assignment {
        Assignment {
            worker: worker.into(),
            harness: harness.into(),
            model: model.into(),
        }
    }

    /// A worker of ana's with Claude Code on Sonnet, strong, and OpenCode on
    /// a small model of its local server, one run of each at once, and that
    /// model alone.
    fn worker(name: &str) -> WorkerNow {
        let now = |harness: &str, model: &str, provider: Option<&str>, tier| AssignmentNow {
            assignment: assignment(name, harness, model),
            provider: provider.map(String::from),
            tier,
            context_window: provider.map(|_| 32768),
            tools: Some(true),
            abilities: None,
        };
        WorkerNow {
            owner: "ana".into(),
            name: name.into(),
            assignments: vec![
                now("claude-code", "sonnet", None, Tier::Strong),
                now("opencode", "local:small", Some("local"), Tier::Small),
                now(ALONE, "local:small", Some("local"), Tier::Small),
            ],
            harness_limits: BTreeMap::from([("claude-code".into(), 1), ("opencode".into(), 1)]),
            provider_limits: BTreeMap::from([("local".into(), 1)]),
            ..WorkerNow::default()
        }
    }

    #[test]
    fn with_no_task_picker_or_no_decision_model_answering_a_task_waits_saying_why() {
        let hub = Hub::new();
        hub.workers.lock().unwrap().push(worker("desk"));
        let id = hub.add();
        hub.dispatcher.pass().unwrap();
        let Pick::Undecided { why: Some(why) } = hub.task(&id).pick else {
            panic!("{:?}", hub.task(&id).pick)
        };
        assert!(why.contains("there is no task picker"), "{why}");
        let mut setting = TaskPickerSetting {
            decision_models: vec![ModelSetting {
                provider: "laya".into(),
                model: "stub".into(),
            }],
            assignment_min_confidence: 0.5,
            questions: Vec::new(),
        };
        let down = BTreeMap::from([(
            "laya".to_string(),
            LlmBackend {
                name: "laya".into(),
                timeout_seconds: 2,
                settings: BackendSettings::Decision {
                    base_url: ensemble_backends::testing::nowhere(),
                    api_key: None,
                },
            },
        )]);
        hub.dispatcher.apply(Some(&setting), &down);
        hub.dispatcher.pass().unwrap();
        let task = hub.task(&id);
        let Pick::Undecided { why: Some(why) } = &task.pick else {
            panic!("{:?}", task.pick)
        };
        assert!(
            why.starts_with("no decision model answered: laya:stub: "),
            "{why}"
        );
        assert!(task.decision.is_none());
        // Waiting, it is not asked again at once.
        setting.assignment_min_confidence = 0.5;
        hub.dispatcher.pass().unwrap();
        assert_eq!(hub.task(&id).round, task.round);
    }

    #[test]
    fn a_task_is_offered_to_the_assignment_the_decision_model_is_sure_of() {
        let hub = Hub::new();
        hub.workers.lock().unwrap().push(worker("desk"));
        hub.picker(0.6, Vec::new());
        hub.answer(ASSIGNMENT, "sonnet", 0.9);
        let id = hub.add();
        hub.dispatcher.pass().unwrap();
        let task = hub.task(&id);
        assert_eq!(
            task.pick,
            Pick::Offered {
                assignment: assignment("desk", "claude-code", "sonnet")
            }
        );
        let d = task.decision.unwrap();
        assert_eq!(d.by, "laya:stub");
        assert_eq!(d.ranked[0].assignment.model, "sonnet");
        assert_eq!(d.ranked[0].probability, 0.9);
        assert_eq!(d.candidates.len(), 1, "only sonnet is likely enough");
        // The decision model was told the task and each assignment.
        let asked: Value = serde_json::from_str(&hub.stub.requests.lock().unwrap()[0]).unwrap();
        assert_eq!(asked["state"]["title"], "Fix the cart");
        assert_eq!(asked["state"]["definition_of_done"], "Items stay.");
        let criteria = &asked["questions"]["assignment"]["criteria"];
        assert!(
            criteria["claude-code on sonnet on desk"]
                .as_str()
                .unwrap()
                .contains("a strong model"),
            "{criteria}"
        );
        // The worker claims it there.
        assert_eq!(
            hub.board().take(&id, "desk", 60, true).unwrap(),
            ensemble_tasks::board::Claim::Taken
        );
    }

    #[test]
    fn when_the_decision_model_is_not_sure_the_tasks_account_chooses() {
        let hub = Hub::new();
        hub.workers.lock().unwrap().push(worker("desk"));
        hub.picker(0.6, Vec::new());
        hub.answer(ASSIGNMENT, "sonnet", 0.5);
        let id = hub.add();
        hub.dispatcher.pass().unwrap();
        let Pick::NeedsChoice { why } = hub.task(&id).pick else {
            panic!("{:?}", hub.task(&id).pick)
        };
        assert!(
            why.contains("no assignment is at least 0.6 likely"),
            "{why}"
        );
        let small = assignment("desk", "opencode", "local:small");
        hub.board().choose(&id, &small).unwrap();
        hub.dispatcher.pass().unwrap();
        let task = hub.task(&id);
        assert_eq!(
            task.pick,
            Pick::Offered {
                assignment: small.clone()
            }
        );
        assert_eq!(task.decision.unwrap().picked_by_person, Some(small));
        let err = hub
            .board()
            .choose(&id, &assignment("desk", "x", "y"))
            .unwrap_err();
        assert!(err.contains("does not wait for you to choose"), "{err}");
    }

    #[test]
    fn a_task_whose_assignment_is_busy_waits_and_is_offered_once_it_is_free() {
        let hub = Hub::new();
        let mut desk = worker("desk");
        desk.busy_harnesses.insert("claude-code".into(), 1);
        hub.workers.lock().unwrap().push(desk.clone());
        hub.picker(0.6, Vec::new());
        hub.answer(ASSIGNMENT, "sonnet", 0.9);
        let id = hub.add();
        let other = hub.add();
        hub.dispatcher.pass().unwrap();
        assert_eq!(hub.task(&id).pick, Pick::Decided);
        desk.busy_harnesses.clear();
        // The same assignments: what was decided stays.
        *hub.workers.lock().unwrap() = vec![desk];
        hub.dispatcher.pass().unwrap();
        assert!(matches!(hub.task(&id).pick, Pick::Offered { .. }));
        // One run of Claude Code at once: the next waits for it.
        assert_eq!(hub.task(&other).pick, Pick::Decided);
        assert_eq!(hub.task(&id).round, 0, "decided once");
    }

    #[test]
    fn the_answers_narrow_the_assignments_the_decision_model_chooses_of() {
        let hub = Hub::new();
        hub.workers.lock().unwrap().push(worker("desk"));
        hub.picker(0.6, template("basic").unwrap());
        hub.answer("answer_only", "no", 0.9);
        hub.answer("difficulty", "hard", 0.8);
        hub.answer("tools", "yes", 0.9);
        hub.answer(ASSIGNMENT, "small", 0.9);
        let id = hub.add();
        hub.dispatcher.pass().unwrap();
        let requests = hub.stub.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "the questions, then the assignment");
        let assignment_asked: Value = serde_json::from_str(&requests[1]).unwrap();
        let options: Vec<&String> = assignment_asked["questions"]["assignment"]["criteria"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        assert_eq!(
            options,
            ["claude-code on sonnet on desk"],
            "a hard task wants a strong model"
        );
        assert_eq!(assignment_asked["state"]["answers"]["difficulty"], "hard");
        let task = hub.task(&id);
        let d = task.decision.unwrap();
        assert_eq!(
            (d.answers[1].question.as_str(), d.answers[1].answer.as_str()),
            ("difficulty", "hard")
        );
        assert!(matches!(task.pick, Pick::Offered { .. }));

        // An answer it is not sure of leaves the choice to a person.
        hub.answer("difficulty", "easy", 0.4);
        let unsure = hub.add();
        hub.dispatcher.pass().unwrap();
        let Pick::NeedsChoice { why } = hub.task(&unsure).pick else {
            panic!()
        };
        assert!(
            why.contains("difficulty is easy at 0.40, less than 0.5"),
            "{why}"
        );
    }

    #[test]
    fn a_change_to_the_picker_sends_what_was_decided_back_to_be_chosen_again() {
        let hub = Hub::new();
        let mut desk = worker("desk");
        desk.busy_harnesses.insert("claude-code".into(), 1);
        hub.workers.lock().unwrap().push(desk);
        hub.picker(0.6, Vec::new());
        hub.answer(ASSIGNMENT, "sonnet", 0.9);
        let id = hub.add();
        hub.dispatcher.pass().unwrap();
        assert_eq!(hub.task(&id).pick, Pick::Decided);
        hub.picker(0.7, Vec::new());
        hub.dispatcher.pass().unwrap();
        let task = hub.task(&id);
        assert_eq!(task.pick, Pick::Decided);
        assert_eq!(task.round, 1, "chosen again");
        assert_eq!(hub.stub.requests.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_task_given_back_or_whose_worker_went_away_is_chosen_again_without_it() {
        let hub = Hub::new();
        hub.workers
            .lock()
            .unwrap()
            .extend([worker("desk"), worker("laptop")]);
        hub.picker(0.6, Vec::new());
        hub.answer(ASSIGNMENT, "sonnet on desk", 0.9);
        let id = hub.add();
        hub.dispatcher.pass().unwrap();
        assert_eq!(
            hub.task(&id).pick,
            Pick::Offered {
                assignment: assignment("desk", "claude-code", "sonnet")
            }
        );
        hub.board()
            .give_back(&id, "desk", "no key for the repository")
            .unwrap();
        hub.answer(ASSIGNMENT, "sonnet", 0.9);
        hub.dispatcher.pass().unwrap();
        let task = hub.task(&id);
        assert_eq!(
            task.pick,
            Pick::Offered {
                assignment: assignment("laptop", "claude-code", "sonnet")
            }
        );
        assert_eq!(task.attempts.len(), 1);
        assert!(task.attempts[0].outcome.contains("desk gave it back"));
        let asked: Value =
            serde_json::from_str(hub.stub.requests.lock().unwrap().last().unwrap()).unwrap();
        assert!(
            asked["state"]["earlier_runs"][0]["outcome"]
                .as_str()
                .unwrap()
                .contains("no key"),
            "{asked}"
        );

        // The laptop goes away before it runs it: it waits for a worker.
        hub.workers.lock().unwrap().retain(|r| r.name != "laptop");
        hub.dispatcher.pass().unwrap();
        // Its offer taken back, it is chosen for again.
        hub.dispatcher.pass().unwrap();
        let Pick::Undecided { why: Some(why) } = hub.task(&id).pick else {
            panic!("{:?}", hub.task(&id).pick)
        };
        assert!(why.contains("no worker of its account"), "{why}");
    }

    #[test]
    fn a_task_that_only_needs_an_answer_is_offered_to_a_model_alone() {
        let hub = Hub::new();
        let mut desk = worker("desk");
        // OpenCode is busy, which a model alone does not need.
        desk.busy_harnesses.insert("opencode".into(), 1);
        hub.workers.lock().unwrap().push(desk);
        hub.picker(0.6, template("basic").unwrap());
        hub.answer("answer_only", "yes", 0.9);
        hub.answer("difficulty", "easy", 0.9);
        hub.answer("tools", "no", 0.9);
        hub.answer(ASSIGNMENT, "small", 0.9);
        let id = hub.add();
        hub.dispatcher.pass().unwrap();
        let requests = hub.stub.requests.lock().unwrap().clone();
        let assignment_asked: Value = serde_json::from_str(&requests[1]).unwrap();
        let asked = &assignment_asked["questions"]["assignment"];
        let options: Vec<&String> = asked["criteria"].as_object().unwrap().keys().collect();
        assert_eq!(options, ["local:small alone on desk"], "models alone only");
        assert!(
            asked["instructions"]
                .as_str()
                .unwrap()
                .contains("answers alone"),
            "{asked}"
        );
        assert!(
            asked["criteria"]["local:small alone on desk"]
                .as_str()
                .unwrap()
                .contains("a small model, alone"),
            "{asked}"
        );
        assert_eq!(
            hub.task(&id).pick,
            Pick::Offered {
                assignment: assignment("desk", ALONE, "local:small")
            }
        );
    }

    #[test]
    fn a_task_with_a_gate_is_never_answered_by_a_model_alone() {
        let hub = Hub::new();
        let mut desk = worker("desk");
        desk.busy_providers.insert("local".into(), 1);
        hub.workers.lock().unwrap().push(desk);
        hub.picker(0.6, template("basic").unwrap());
        hub.answer("answer_only", "yes", 0.9);
        hub.answer("tools", "no", 0.9);
        hub.answer(ASSIGNMENT, "small", 0.9);
        let gate = Gate {
            command: "cargo test".into(),
            timeout_seconds: 60,
            attempts: 1,
        };
        let gated = hub
            .board()
            .add(&Ticket {
                title: "Explain the cart".into(),
                text: "Why does the cart lose items?".into(),
                definition_of_done: "It is explained.".into(),
                gate: Some(gate.clone()),
                ..Ticket::default()
            })
            .unwrap();
        // Decided on a model alone, it waits while its provider is busy.
        let open = hub.add();
        hub.dispatcher.pass().unwrap();
        let task = hub.task(&gated);
        let Pick::NeedsChoice { why } = &task.pick else {
            panic!("{:?}", task.pick)
        };
        assert!(why.contains("it has a gate"), "{why}");
        let ranked = task.decision.unwrap().ranked;
        assert!(!ranked.is_empty() && ranked.iter().all(|r| !r.assignment.alone()));
        let err = hub
            .board()
            .choose(&gated, &assignment("desk", ALONE, "local:small"))
            .unwrap_err();
        assert!(err.contains("a model alone cannot work on it"), "{err}");
        hub.board()
            .choose(&gated, &assignment("desk", "claude-code", "sonnet"))
            .unwrap();

        // A gate given to a task chosen a model alone has it chosen again.
        assert_eq!(hub.task(&open).pick, Pick::Decided);
        hub.board().set_gate(&open, Some(gate)).unwrap();
        assert_eq!(hub.task(&open).pick, Pick::Undecided { why: None });
    }

    #[test]
    fn person_choices_and_outcomes_feed_into_future_decision_model_prompts() {
        let hub = Hub::new();
        hub.workers.lock().unwrap().push(worker("desk"));
        let mut qs = template("basic").unwrap();
        // A noul's taken probability is max(p, 1-p) >= 0.5; require 0.7 so 0.55 is unsure.
        qs[0].min_confidence = 0.7;
        hub.picker(0.6, qs);
        // First task: answer_only is unsure -> NeedsChoice offers BOTH harnesses and model-alone.
        hub.answer("answer_only", "yes", 0.55);
        hub.answer("difficulty", "easy", 0.9);
        hub.answer("tools", "no", 0.9);
        hub.answer(ASSIGNMENT, "small", 0.8);
        let first = hub
            .board()
            .add(&Ticket {
                title: "Explain auth middleware".into(),
                text: "Walk through JWT validation.".into(),
                definition_of_done: "Clear explanation.".into(),
                ..Ticket::default()
            })
            .unwrap();
        hub.dispatcher.pass().unwrap();
        let task = hub.task(&first);
        assert!(matches!(task.pick, Pick::NeedsChoice { .. }));
        let ranked = task.decision.unwrap().ranked;
        assert!(
            ranked.iter().any(|r| r.assignment.alone())
                && ranked.iter().any(|r| !r.assignment.alone()),
            "unsure answer_only offers both model-alone and harnesses: {ranked:?}"
        );

        // Person chooses model-alone; task is claimed and finishes Done.
        let chosen = assignment("desk", ALONE, "local:small");
        hub.board().choose(&first, &chosen).unwrap();
        hub.dispatcher.pass().unwrap();
        hub.board().take(&first, "desk", 60, true).unwrap();
        hub.board()
            .end(
                &first,
                "desk",
                ensemble_tasks::board::End::Result {
                    status: ensemble_tasks::tasks::Status::Done,
                    harness: ALONE.into(),
                    model: "local:small".into(),
                    started: "2026-12-01T00:00:00Z".into(),
                    extra: Vec::new(),
                    text: "Explained.".into(),
                },
                None,
            )
            .unwrap();

        // Second similar task: decision model sees `past_choices` AND track record!
        hub.stub.requests.lock().unwrap().clear();
        hub.answer("answer_only", "yes", 0.95);
        hub.answer(ASSIGNMENT, "small", 0.95);
        let _second = hub
            .board()
            .add(&Ticket {
                title: "Explain token middleware".into(),
                text: "Walk through refresh tokens.".into(),
                definition_of_done: "Clear explanation.".into(),
                ..Ticket::default()
            })
            .unwrap();
        hub.dispatcher.pass().unwrap();
        let requests = hub.stub.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "questions + assignment");
        let q_req: Value = serde_json::from_str(&requests[0]).unwrap();
        let past = q_req["state"]["past_choices"].as_array().unwrap();
        assert_eq!(past.len(), 1);
        assert_eq!(past[0]["title"], "Explain auth middleware");
        assert_eq!(past[0]["alone"], true);
        assert_eq!(past[0]["source"], "person_choice");
        assert_eq!(past[0]["outcome"], "done");

        let a_req: Value = serde_json::from_str(&requests[1]).unwrap();
        let desc = a_req["questions"]["assignment"]["criteria"]["local:small alone on desk"]
            .as_str()
            .unwrap();
        assert!(
            desc.contains("Past record for this user: 1 done, 1 chosen by person."),
            "{desc}"
        );
    }

    #[test]
    fn model_alone_falls_back_to_harnesses_when_no_alone_model_is_connected() {
        let hub = Hub::new();
        let mut desk = worker("desk");
        desk.assignments.retain(|a| !a.assignment.alone());
        hub.workers.lock().unwrap().push(desk);
        hub.picker(0.6, template("basic").unwrap());
        hub.answer("answer_only", "yes", 0.95);
        hub.answer("difficulty", "easy", 0.95);
        hub.answer("tools", "no", 0.95);
        hub.answer(ASSIGNMENT, "sonnet", 0.95);
        let id = hub.add();
        hub.dispatcher.pass().unwrap();
        assert_eq!(
            hub.task(&id).pick,
            Pick::Offered {
                assignment: assignment("desk", "claude-code", "sonnet")
            }
        );
    }
}

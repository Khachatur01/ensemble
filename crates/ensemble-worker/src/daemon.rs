//! `ensemble-worker serve`: the worker, the one long-running process that
//! runs tasks on this computer, on its harnesses and its ANN pool.
//!
//! It works in its workspace, the folder its settings name: each git
//! repository directly inside it is a project, named for its folder, and gets
//! a repository loop that runs the tasks the hub keeps for that project ([`Queue`]).
//! Like a person handed work, it also looks on the hub for the
//! account's tasks in projects it has no folder for: it clones
//! the `repository` such a task names into the workspace, asks on the task
//! where the project is when it names none, and gives the task back, saying
//! why, when this computer cannot clone it. A task a model answers alone needs
//! no folder: a loop of such tasks answers them for a project it has none
//! for. The workspace and the hub are
//! looked at again every [`RESCAN`], so a repository added or cloned later
//! gets a loop too. With a hub, the worker also keeps one link that says it
//! is connected, with what it runs tasks on (`presence`). Its socket takes the
//! operations `ensemble-worker …` asks of it.
//!
//! What it keeps for a repository lives as long as the worker, so it is
//! leaked on purpose.

use crate::cmd::worker::WorkerContext;
use ensemble_agents::means::Means;
use ensemble_agents::router::Ensemble;
use ensemble_config::Worker;
use ensemble_link::Link;
use ensemble_link::Token;
use ensemble_ops::local::{self, STOP, read_line};
use ensemble_ops::{Error, Registry};
use ensemble_tasks::board::{Board, Claim, End, LEASE, RemoteBoard, Waiting};
use ensemble_tasks::queue::Queue;
use ensemble_tasks::runs::Runs;
use ensemble_tasks::tasks::Pick;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;

/// How long stopping waits for the loops' running tasks to be put back.
const STOP_GRACE: Duration = Duration::from_secs(10);
/// How often the workspace is looked at for repositories added since, and
/// the hub for tasks in projects the worker has no folder for.
const RESCAN: Duration = Duration::from_secs(30);
/// Seconds that stand in for [`RESCAN`], when set: for tests, which cannot
/// wait half a minute.
const RESCAN_VARIABLE: &str = "ENSEMBLE_WORKER_RESCAN_SECONDS";
/// The most a clone of a task's repository may take.
const CLONE_LIMIT: Duration = Duration::from_secs(600);

/// What a worker keeps for one repository of its workspace.
struct Repository {
    queue: &'static Queue<'static>,
}

/// The worker: what it runs tasks on, and the repositories it works in.
pub struct Daemon<'a> {
    worker: Worker,
    /// The hub server it names, and its token, replaced when you sign in again.
    hub: Option<(String, Token)>,
    /// Its harnesses and its ANN pool, shared by every repository's loop.
    means: Arc<Means>,
    /// The worker's operations, and what they are given here.
    operations: (Arc<Registry<WorkerContext>>, Arc<WorkerContext>),
    /// Whether the worker is paused: take no new task, while runs already going
    /// finish.
    paused: Arc<AtomicBool>,
    /// The repositories with a loop, by their folder.
    open: Mutex<HashMap<PathBuf, Repository>>,
    /// The projects it has no folder for with a loop of the tasks a model
    /// answers alone, by name.
    answering: Mutex<HashMap<String, Repository>>,
    /// The repositories' loops, which stopping waits for.
    loops: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Its link to the hub for the tasks it has no folder for.
    hub_link: Option<Link>,
    /// Whether the hub could not be asked at the last look, so that is said
    /// once, not at every look.
    hub_down: AtomicBool,
    say: &'a (dyn Fn(&str) + Sync),
}

impl<'a> Daemon<'a> {
    /// A worker from `worker`, running tasks on `means`.
    pub fn new(
        worker: Worker,
        hub: Option<(String, Token)>,
        means: Arc<Means>,
        operations: Arc<Registry<WorkerContext>>,
        context: Arc<WorkerContext>,
        paused: Arc<AtomicBool>,
        say: &'a (dyn Fn(&str) + Sync),
    ) -> Self {
        Daemon {
            hub_link: hub
                .as_ref()
                .map(|(url, token)| Link::with_token(url, token.clone())),
            hub_down: AtomicBool::new(false),
            worker,
            hub,
            means,
            operations: (operations, context),
            paused,
            open: Mutex::new(HashMap::new()),
            answering: Mutex::new(HashMap::new()),
            loops: Mutex::new(Vec::new()),
            say,
        }
    }

    /// Run the loops of the workspace's repositories, and take what is asked
    /// on `socket`, until [`STOP`] is set.
    pub async fn serve(&self, socket: &Path) -> Result<(), String> {
        let workspace = &self.worker.workspace;
        std::fs::create_dir_all(workspace)
            .map_err(|e| format!("cannot make the workspace {}: {e}", workspace.display()))?;
        let listener = local::listen(socket)?;
        (self.say)(&format!(
            "worker '{}' works in {}",
            self.worker.name,
            workspace.display()
        ));
        if self.hub.is_none() {
            (self.say)(
                "it names no hub, so it has no tasks to run; `ensemble-worker login <url>` names one",
            );
        } else if !self.means.can_run() {
            (self.say)(
                "it runs no task: it has no harness with a model it can drive, and no LLM in its ANN pool; `ensemble-worker harness list` and `ensemble-worker model list` say what it has",
            );
        }
        // What is asked on the socket is answered while the worker looks for
        // work, and while it clones.
        let answering = async {
            while !STOP.load(Ordering::Relaxed) {
                let accepted = tokio::select! {
                    accepted = listener.accept() => accepted,
                    () = tokio::time::sleep(Duration::from_millis(200)) => continue,
                };
                let Ok((stream, _)) = accepted else { continue };
                if let Err(e) = self.answer(stream).await {
                    (self.say)(&format!("a request was refused: {e}"));
                }
            }
            // Gone at once, so a command asks no worker that stops.
            drop(listener);
            let _ = std::fs::remove_file(socket);
        };
        let looking = async {
            let every = rescan_every();
            while !STOP.load(Ordering::Relaxed) {
                self.find_projects().await;
                self.scan();
                tokio::select! {
                    () = tokio::time::sleep(every) => {}
                    () = ensemble_core::runtime::until_set(&STOP) => {}
                }
            }
        };
        tokio::join!(answering, looking);
        (self.say)("stopping: running tasks are stopped and queued again");
        for repository in self.open.lock().unwrap().values() {
            repository.queue.close();
        }
        for repository in self.answering.lock().unwrap().values() {
            repository.queue.close();
        }
        let loops = std::mem::take(&mut *self.loops.lock().unwrap());
        let stopped = async {
            for handle in loops {
                let _ = handle.await;
            }
        };
        let _ = tokio::time::timeout(STOP_GRACE, stopped).await;
        Ok(())
    }

    /// Answer the one line asked on `stream`: `{"op": …, "input": …}` runs
    /// one of the worker's operations (`local`), and answers what it did.
    async fn answer(&self, mut stream: UnixStream) -> Result<(), String> {
        let line = read_line(&mut stream).await?;
        let asked = serde_json::from_str::<serde_json::Value>(&line).unwrap_or_default();
        let reply = if asked.get("op").is_some() {
            let (registry, context) = &self.operations;
            local::answer(registry, context.as_ref(), &asked).unwrap_or_else(
                || serde_json::json!({ "error": Error::invalid("`op` must name an operation") }),
            )
        } else {
            serde_json::json!({"error": "ask for an operation (`op`)"})
        };
        stream
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .map_err(|e| e.to_string())
    }

    /// Give each git repository of the workspace a loop, when it has none
    /// yet, and stop the loops of those that went away. Without a hub there
    /// are no tasks, and so no loops.
    fn scan(&self) {
        let Some((url, token)) = &self.hub else {
            return;
        };
        let found = repositories(&self.worker.workspace);
        let mut open = self.open.lock().unwrap();
        open.retain(|dir, repository| {
            let there = found.contains(dir);
            if !there {
                repository.queue.close();
                (self.say)(&format!("{} went away: its loop stops", dir.display()));
            }
            there
        });
        // A project that has a folder now has its answers run by its folder's
        // loop.
        self.answering
            .lock()
            .unwrap()
            .retain(|project, repository| {
                let folder = found
                    .iter()
                    .any(|d| d.file_name() == Some(project.as_ref()));
                if folder {
                    repository.queue.close();
                }
                !folder
            });
        for dir in found {
            if open.contains_key(&dir) {
                continue;
            }
            match self.start(&dir, url, token) {
                Ok(repository) => {
                    open.insert(dir, repository);
                }
                Err(e) => (self.say)(&format!("{}: {e}", dir.display())),
            }
        }
    }

    /// Look on the hub for the tasks that wait for a worker in a project this
    /// one has no folder for, and get each such project: clone the
    /// repository a task names into the workspace, where the next scan gives
    /// it a loop; ask on the task where the project is when none names one;
    /// and give the task back, saying why, when this computer cannot clone it.
    /// A project whose task waits for an answer is left until it has one.
    async fn find_projects(&self) {
        let (Some((url, token)), Some(link)) = (&self.hub, &self.hub_link) else {
            return;
        };
        if self.paused.load(Ordering::Relaxed) || !self.means.can_run() {
            return;
        }
        let waiting = match ensemble_tasks::board::waiting(link, &self.worker.name).await {
            Ok(found) => {
                self.hub_down.store(false, Ordering::Relaxed);
                found
            }
            Err(e) => {
                if !self.hub_down.swap(true, Ordering::Relaxed) {
                    (self.say)(&format!(
                        "cannot ask {url} for tasks in projects without a folder here: {e}; trying again"
                    ));
                }
                return;
            }
        };
        let workspace = &self.worker.workspace;
        let mut projects: BTreeMap<String, Vec<Waiting>> = BTreeMap::new();
        for w in waiting {
            let dir = workspace.join(&w.project);
            if !plain_name(&w.project) || dir.join(".git").exists() {
                continue;
            }
            // A model alone answers it: no folder is needed.
            if matches!(&w.task.pick, Pick::Offered { assignment } if assignment.alone()) {
                self.answer_in(&w.project, url, token);
                continue;
            }
            projects.entry(w.project.clone()).or_default().push(w);
        }
        let me = self.worker.name.as_str();
        for (project, tasks) in projects {
            // Asked already: its answer says where the project is.
            if tasks.iter().any(|w| w.task.question.is_some()) {
                continue;
            }
            let dir = workspace.join(&project);
            let board = RemoteBoard::with_token(url, token.clone(), &project);
            if dir.exists() {
                let why = format!(
                    "{} is there on {}, and is not a git repository",
                    dir.display(),
                    self.worker.name
                );
                for w in &tasks {
                    self.give_back(&board, me, w, &why).await;
                }
                continue;
            }
            let Some(repository) = tasks.iter().find_map(|w| w.task.ticket.repository.clone())
            else {
                self.ask_where(&board, me, &tasks[0]).await;
                continue;
            };
            (self.say)(&format!(
                "cloning {repository} into {} for the tasks of {project}",
                dir.display()
            ));
            if let Err(why) = clone(&repository, &dir).await {
                let why = format!("{} cannot clone {repository}: {why}", self.worker.name);
                let named = tasks
                    .iter()
                    .filter(|w| w.task.ticket.repository.as_deref() == Some(&repository));
                for w in named {
                    self.give_back(&board, me, w, &why).await;
                }
            }
        }
    }

    /// Ask on task `w`, as the worker `me`, where its project is: the worker
    /// has no copy of it, and the task names no repository. The answer
    /// becomes the task's `repository`.
    async fn ask_where(&self, board: &RemoteBoard, me: &str, w: &Waiting) {
        let (id, project) = (w.task.id(), &w.project);
        // Held only for asking: nothing of the task is done here yet.
        match board.claim(id, me, LEASE, true).await {
            Ok(Claim::Taken) => {}
            _ => return,
        }
        let question = format!(
            "The worker {me} has no copy of the project {project}: which repository should it clone? Answer with its git URL or path, such as git@github.com:you/{project}.git."
        );
        let end = End::Ask {
            question,
            reply: String::new(),
            repository: true,
        };
        match board.finish(id, me, end, None).await {
            Ok(()) => (self.say)(&format!(
                "task {id} of {project}: asked which repository to clone"
            )),
            Err(e) => (self.say)(&format!("task {id} of {project}: cannot ask: {e}")),
        }
    }

    /// Give task `w` back, as the worker `me`, saying `why`, for another
    /// worker.
    async fn give_back(&self, board: &RemoteBoard, me: &str, w: &Waiting, why: &str) {
        let (id, project) = (w.task.id(), &w.project);
        match board.give_back(id, me, why).await {
            Ok(blocked) => (self.say)(&format!(
                "gave task {id} of {project} back: {why}{}",
                if blocked {
                    "; no other worker connected that may take it is left, so it is blocked"
                } else {
                    ""
                }
            )),
            Err(e) => (self.say)(&format!("task {id} of {project}: cannot give it back: {e}")),
        }
    }

    /// Give `project`, which the worker has no folder for, a loop of the
    /// tasks of it a model answers alone, when it has none yet. What it keeps
    /// of its runs is in the worker's folder, under `answers/<project>`.
    fn answer_in(&self, project: &str, url: &str, token: &Token) {
        let mut answering = self.answering.lock().unwrap();
        if answering.contains_key(project) {
            return;
        }
        let state = match ensemble_core::state::WorkerDir::this() {
            Ok(worker) => worker.path().join("answers").join(project),
            Err(e) => {
                (self.say)(&format!("{project}: cannot answer its tasks: {e}"));
                return;
            }
        };
        if let Err(e) = std::fs::create_dir_all(&state) {
            (self.say)(&format!("{}: {e}", state.display()));
            return;
        }
        let mut ensemble = Ensemble::new(self.means.clone(), None).with_state(state.clone());
        if let Ok(worker) = ensemble_core::state::WorkerDir::this() {
            ensemble = ensemble.with_records(worker.records());
        }
        let ensemble: &'static Ensemble = Box::leak(Box::new(ensemble));
        let board = RemoteBoard::with_token(url, token.clone(), project);
        let queue: &'static Queue<'static> = Box::leak(Box::new(
            Queue::new(ensemble, Runs::new(&state), board, &self.worker.name)
                .answers_only()
                .with_paused(self.paused.clone()),
        ));
        match ensemble_core::lock::acquire(&state) {
            Ok(lock) => {
                let handle = tokio::spawn(async move {
                    let _lock = lock;
                    queue.work().await;
                });
                self.loops.lock().unwrap().push(handle);
                (self.say)(&format!(
                    "answering the tasks of {project} a model answers alone, with no folder for it"
                ));
            }
            Err(pid) => (self.say)(&format!(
                "{project}: process {pid} answers its tasks; this worker leaves them to it"
            )),
        }
        answering.insert(project.to_string(), Repository { queue });
    }

    /// A repository loop for `dir`, which runs the tasks the hub at
    /// `url` keeps for its project, the folder's name.
    fn start(&self, dir: &Path, url: &str, token: &Token) -> Result<Repository, String> {
        let project = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or("it has no name to keep tasks under")?;
        let mut ensemble = Ensemble::new(self.means.clone(), Some(dir.to_path_buf()));
        if let Ok(worker) = ensemble_core::state::WorkerDir::this() {
            ensemble = ensemble.with_records(worker.records());
        }
        let ensemble: &'static Ensemble = Box::leak(Box::new(ensemble));
        let state = ensemble.state_dir().map_err(|e| e.to_string())?;
        let runs = Runs::new(&state);
        let board = RemoteBoard::with_token(url, token.clone(), &project);
        let queue: &'static Queue<'static> = Box::leak(Box::new(
            Queue::new(ensemble, runs, board, &self.worker.name).with_paused(self.paused.clone()),
        ));
        // One loop per repository: another process that has it runs its
        // tasks.
        match ensemble_core::lock::acquire(&state) {
            Ok(lock) => {
                let handle = tokio::spawn(async move {
                    let _lock = lock;
                    queue.work().await;
                });
                self.loops.lock().unwrap().push(handle);
                (self.say)(&format!(
                    "working on the tasks of {project} in {}",
                    dir.display()
                ));
            }
            Err(pid) => (self.say)(&format!(
                "{}: process {pid} runs its tasks; this worker leaves them to it",
                dir.display()
            )),
        }
        Ok(Repository { queue })
    }
}

/// How often the workspace and the hub are looked at: [`RESCAN`], or the
/// seconds [`RESCAN_VARIABLE`] says.
fn rescan_every() -> Duration {
    std::env::var(RESCAN_VARIABLE)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|s| *s > 0)
        .map_or(RESCAN, Duration::from_secs)
}

/// Whether `project` may be a folder of the workspace: one name, not hidden.
fn plain_name(project: &str) -> bool {
    !project.is_empty() && !project.starts_with('.') && !project.contains(['/', '\\'])
}

/// Clone `repository`, a git URL or path, into `into`, asking nobody for
/// anything: with no terminal to ask on and SSH in batch mode, a repository
/// this computer has no key or password for fails at once, saying why. A
/// clone that fails, or takes longer than [`CLONE_LIMIT`], leaves nothing.
async fn clone(repository: &str, into: &Path) -> Result<(), String> {
    let mut git = tokio::process::Command::new("git");
    git.args(["clone", "--quiet", "--"])
        .arg(repository)
        .arg(into)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    // Whoever set how git reaches SSH keeps it.
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        git.env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=30",
        );
    }
    let failed = match tokio::time::timeout(CLONE_LIMIT, git.output()).await {
        Ok(Ok(out)) if out.status.success() => return Ok(()),
        Ok(Ok(out)) => String::from_utf8_lossy(&out.stderr).trim().to_string(),
        Ok(Err(e)) => format!("cannot run git: {e}"),
        Err(_) => format!("it took more than {}s", CLONE_LIMIT.as_secs()),
    };
    let _ = std::fs::remove_dir_all(into);
    Err(failed)
}

/// The git repositories directly inside `workspace`, by their whole path:
/// the owner's projects. A hidden folder is none.
pub(crate) fn repositories(workspace: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(workspace) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|e| plain_name(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .filter(|dir| dir.join(".git").exists())
        .filter_map(|dir| dir.canonicalize().ok())
        .collect();
    found.sort();
    found
}

/// Read the token of the hub at `url` again, as `ensemble-worker login` kept
/// it, into `token`, which every link to the hub follows. What it did.
pub(crate) fn read_token_again(url: &str, token: &Token) -> Result<String, String> {
    let kept = crate::kept::Tokens::load()?
        .get(url)
        .map(String::from)
        .ok_or_else(|| format!("no token is kept for {url}; `ensemble-worker login {url}`"))?;
    if !token.set(&kept) {
        return Ok(format!("the worker uses this token for {url} already"));
    }
    Ok(format!(
        "signed in to {url} again: the worker uses the new token"
    ))
}

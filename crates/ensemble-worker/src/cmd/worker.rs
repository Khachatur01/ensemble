//! `ensemble-worker …`: this computer's worker, which runs the tasks of your
//! hub on its harnesses and its ANN pool, in the git repositories of its
//! workspace.

use crate::cli::Command;
use crate::{daemon, host_name, kept, means, setup, this_worker, worker_hub};
use ensemble_backends::models::Found;
use ensemble_backends::ops::{Side, WithPool};
use ensemble_config::kept::{Change, Keep, Kept, WithKept};
use ensemble_config::{self as config, AnnPool, AnnPoolSetting, WorkerSettings};
use ensemble_core::state::{self, WorkerDir};
use ensemble_ops::cli::ask;
use ensemble_ops::local;
use ensemble_ops::{Access, Caller, Code, Error, Field, Kind, Registry, Spec, operation};
use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether the running worker is paused, shared live by its loops, its
/// presence link and `settings.pause`, so pausing takes effect without
/// restarting or interrupting runs already going.
#[derive(Clone)]
pub struct Pause {
    flag: Arc<AtomicBool>,
    state: Arc<tokio::sync::watch::Sender<(bool, Option<String>)>>,
}

impl Pause {
    pub fn new(paused: bool, note: Option<String>) -> Self {
        let (tx, _) = tokio::sync::watch::channel((paused, note));
        Pause {
            flag: Arc::new(AtomicBool::new(paused)),
            state: Arc::new(tx),
        }
    }

    pub fn set(&self, paused: bool, note: Option<String>) {
        self.flag.store(paused, Ordering::Relaxed);
        let _ = self.state.send((paused, note));
    }

    pub fn flag(&self) -> Arc<AtomicBool> {
        self.flag.clone()
    }

    pub fn watch(&self) -> tokio::sync::watch::Receiver<(bool, Option<String>)> {
        self.state.subscribe()
    }

    pub fn current(&self) -> (bool, Option<String>) {
        self.state.borrow().clone()
    }
}

pub fn run(command: Command) -> Result<ExitCode, String> {
    match command {
        Command::Setup {
            name,
            workspace,
            yes,
        } => setup(name, workspace, yes),
        Command::Init { force, keep } => init(force, keep),
        Command::Serve => serve(),
        Command::Status => status(),
        Command::Doctor => Ok(if report_doctor(&this_worker()?)? {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }),
        Command::Stats { since, json } => stats(since.as_deref(), json),
        Command::Peers => peers(),
        Command::Completions { shell } => completions(shell),
    }
}

/// `ensemble-worker completions`: the script that completes its commands in
/// `shell`.
fn completions(shell: clap_complete::Shell) -> Result<ExitCode, String> {
    use std::io::Write;
    let mut script = Vec::new();
    clap_complete::generate(
        shell,
        &mut crate::cli::command(&operations()),
        "ensemble-worker",
        &mut script,
    );
    // Piped into `head` or the like, the rest is not wanted: no error.
    let _ = std::io::stdout().write_all(&script);
    Ok(ExitCode::SUCCESS)
}

/// `ensemble-worker init`: make this computer's worker as `setup` does
/// without asking: named for this computer, working for its owner in
/// ~/ensemble, offering nothing. Not when it has one, unless `force`; with
/// `keep`, that is no error: what the NixOS module runs before each start.
fn init(force: bool, keep: bool) -> Result<ExitCode, String> {
    let dir = kept::dir()?;
    let store = kept::settings(&dir);
    if !force && store.read()?.is_some() {
        if keep {
            return Ok(ExitCode::SUCCESS);
        }
        return Err(format!(
            "this computer has a worker already, kept in {}; `ensemble-worker settings show` shows it. --force makes it anew.",
            dir.database().display()
        ));
    }
    let name = host_name().unwrap_or_else(|| "worker".into());
    let settings = setup::starting(&name, setup::WORKSPACE)?;
    store.write(&settings, &Change::by_this_computer("init"))?;
    println!(
        "Made the worker '{name}', working for you in {}, kept in {}. `ensemble-worker login` signs it in to a hub, `ensemble-worker provider add` gives it providers of models, and `ensemble-worker settings show` shows every setting.",
        setup::WORKSPACE,
        dir.database().display()
    );
    Ok(ExitCode::SUCCESS)
}

/// `ensemble-worker status`: the worker, whether it runs, its workspace, its
/// hub and what it runs tasks on.
fn status() -> Result<ExitCode, String> {
    let worker = this_worker()?;
    println!(
        "worker {}: {}",
        worker.name,
        if worker_running() {
            "running"
        } else {
            "not running; start it with `ensemble-worker serve`"
        }
    );
    println!("  version: {}", env!("CARGO_PKG_VERSION"));
    if worker.paused {
        match worker.pause_note.as_deref() {
            Some(note) => println!("  paused: yes ({note})"),
            None => println!("  paused: yes"),
        }
    }
    println!("  file: {}", worker.source.display());
    let projects: Vec<String> = daemon::repositories(&worker.workspace)
        .iter()
        .filter_map(|r| r.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    println!(
        "  workspace: {}, {}",
        worker.workspace.display(),
        if projects.is_empty() {
            "with no git repository yet".to_string()
        } else {
            format!("projects: {}", projects.join(", "))
        }
    );
    match &worker.hub {
        Some(url) => {
            // The hub says whether the token kept for it still works.
            let said = match crate::kept::Tokens::load()?.get(url) {
                None => format!("not signed in: `ensemble-worker login {url}`"),
                Some(token) => {
                    match ensemble_core::runtime::block_on(
                        ensemble_link::Link::new(url, token).hello(),
                    ) {
                        Ok(hello) => format!(
                            "signed in as {} ({}: {})",
                            hello.user,
                            hello.role,
                            hello.permissions.join(", ")
                        ),
                        Err(e) => format!("the hub cannot be used: {e}"),
                    }
                }
            };
            println!("  hub: {url}, {said}");
        }
        None => println!("  hub: none, so no tasks"),
    }
    let pairs = means(&worker, None).pairs();
    println!(
        "  runs tasks on: {}",
        if pairs.is_empty() {
            "nothing yet: add a harness with `ensemble-worker harness add <harness>`".to_string()
        } else {
            pairs
                .iter()
                .map(|p| format!("{} ({})", p.name(), p.tier.as_str()))
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    Ok(ExitCode::SUCCESS)
}

/// `ensemble-worker stats`: what each harness has done on each model, from
/// the worker's record of runs.
fn stats(since: Option<&str>, json: bool) -> Result<ExitCode, String> {
    use ensemble_core::records;
    let since = match since {
        Some(text) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            Some(now.saturating_sub(records::parse_duration(text)?))
        }
        None => None,
    };
    let summaries = records::summarize(&records::read(&WorkerDir::this()?.records()), since);
    if json {
        println!("{}", records::json(&summaries));
    } else {
        print!("{}", records::table(&summaries));
    }
    Ok(ExitCode::SUCCESS)
}

/// `ensemble-worker serve`: run this computer's worker until stopped. With a
/// hub, it runs the tasks the hub keeps for it on its harnesses and its ANN
/// pool, in the repositories of its workspace or those it clones there, and
/// tells the hub it is connected, with what it runs tasks on. A change to
/// its settings has it start again, in this process: running tasks start again
/// from where their work was last pushed.
fn serve() -> Result<ExitCode, String> {
    // A new worker, as `init` makes it, when there is none: what installs
    // it only runs it.
    init(false, true)?;
    local::stop_on_signals();
    if !signed_in()? {
        eprintln!("ensemble: stopped");
        return Ok(ExitCode::SUCCESS);
    }
    let dir = state::worker_dir()?;
    let _lock = ensemble_core::lock::acquire(&dir).map_err(|pid| {
        let name = this_worker().map(|r| r.name).unwrap_or_default();
        format!("serve: process {pid} already runs the worker '{name}'")
    })?;
    loop {
        serve_once(&dir)?;
        if !local::restarting() {
            break;
        }
        eprintln!("ensemble: starting again with its settings as they are now");
    }
    eprintln!("ensemble: stopped");
    Ok(ExitCode::SUCCESS)
}

/// Wait until the hub its settings name has a token, as a worker that starts
/// before anyone signed it in does, such as a service at boot: true once it
/// has, or when it names no hub; false when it is stopped first. It holds
/// nothing meanwhile, so `ensemble-worker login` and `join` run as they would
/// with no worker, and it goes on from the token they keep.
fn signed_in() -> Result<bool, String> {
    const LOOK_EVERY: std::time::Duration = std::time::Duration::from_secs(2);
    let mut said = false;
    loop {
        let worker = this_worker().map_err(|e| format!("serve: {e}"))?;
        let Some(url) = worker.hub else {
            return Ok(true);
        };
        if crate::kept::Tokens::load()?.get(&url).is_some() {
            return Ok(true);
        }
        if !said {
            eprintln!(
                "ensemble: no token for the hub {url} yet: waiting for `ensemble-worker login {url} --user <name>` or `ensemble-worker join {url} <code>`"
            );
            said = true;
        }
        let since = std::time::Instant::now();
        while since.elapsed() < LOOK_EVERY {
            if local::STOP.load(std::sync::atomic::Ordering::Relaxed) {
                return Ok(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

/// The worker, as its settings say now, until it stops or starts again.
fn serve_once(dir: &Path) -> Result<(), String> {
    // Where its harnesses' CLIs are now, before it reads its settings: one
    // gone missing runs no task.
    match WorkerContext::new()
        .and_then(|c| super::harness::refresh_at_start(&c).map_err(|e| e.to_string()))
    {
        Ok(said) => eprintln!("ensemble: the harnesses: {said}"),
        Err(e) => eprintln!("ensemble: the harnesses were not looked for: {e}"),
    }
    let worker = this_worker().map_err(|e| format!("serve: {e}"))?;
    let say = |line: &str| eprintln!("ensemble: {line}");
    // With a hub: its tasks, and the link that says the worker is there.
    // One token for all of it, replaced when `ensemble-worker login` signs in
    // again.
    let hub = match &worker.hub {
        Some(_) => {
            let (url, token) = worker_hub("serve")?;
            Some((url, ensemble_link::Token::new(&token)))
        }
        None => None,
    };
    // The relay, when it shares models or reaches other workers' through the
    // hub, and where its runs reach those.
    let relay = hub
        .as_ref()
        .filter(|_| !worker.llm.shared().is_empty() || !worker.llm.relayed.is_empty())
        .map(|(url, token)| {
            std::sync::Arc::new(crate::relay::Relay::new(url, token.clone(), &worker))
        });
    let loopback = match relay.as_ref().filter(|_| !worker.llm.relayed.is_empty()) {
        Some(relay) => Some(
            ensemble_core::runtime::shared()
                .block_on(ensemble_link::loopback::Loopback::start(
                    worker.llm.routes(),
                    std::sync::Arc::new(crate::relay::RelayOpener(relay.clone())),
                ))
                .map_err(|e| format!("serve: the relay's endpoint: {e}"))?,
        ),
        None => None,
    };
    let relay_at = loopback.as_ref().map(|l| config::RelayAt {
        base_url: l.base_url.clone(),
        key: l.key.clone(),
    });
    let means = std::sync::Arc::new(means(&worker, relay_at.as_ref()));
    // What its providers serve now: a model new to one is kept off, so the
    // running worker need not start again for it.
    std::thread::spawn(|| match WorkerContext::new() {
        Ok(c) => eprintln!(
            "ensemble: the providers: {}",
            ensemble_backends::ops::refresh_all(&c).replace('\n', "; ")
        ),
        Err(e) => eprintln!("ensemble: the providers were not asked: {e}"),
    });
    // What `ensemble-worker …` and the hub's `worker.operate` ask while it runs.
    let operations = Arc::new(operations());
    let pause = Pause::new(worker.paused, worker.pause_note.clone());
    let relink_hub = hub.clone();
    let context = Arc::new(
        WorkerContext::running(
            move || match &relink_hub {
                Some((url, token)) => daemon::read_token_again(url, token),
                None => Err("the worker names no hub".to_string()),
            },
            pause.clone(),
        )
        .map_err(|e| format!("serve: {e}"))?,
    );
    let daemon = daemon::Daemon::new(
        worker.clone(),
        hub.clone(),
        means.clone(),
        operations.clone(),
        context.clone(),
        pause.flag(),
        &say,
    );
    let presence = hub.as_ref().map(|(url, token)| {
        crate::presence::Presence::new(
            url,
            token.clone(),
            worker.clone(),
            means.clone(),
            operations.clone(),
            context.clone(),
            pause.clone(),
        )
    });
    let socket = state::worker_socket(dir);
    let refused = std::sync::Mutex::new(None);
    let served = {
        let stop = &local::STOP;
        let link = async {
            if let Some(presence) = &presence
                && let Err(e) = presence.work(stop, &say).await
            {
                *refused.lock().unwrap() = Some(e);
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        };
        let relaying = async {
            if let Some(relay) = &relay
                && let Err(e) = relay.work(stop, &say).await
            {
                *refused.lock().unwrap() = Some(e);
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        };
        let (served, (), ()) = ensemble_core::runtime::shared()
            .block_on(async { tokio::join!(daemon.serve(&socket), link, relaying) });
        local::STOP.store(true, std::sync::atomic::Ordering::Relaxed);
        served
    };
    served.map_err(|e| format!("serve: {e}"))?;
    if let Some(e) = refused.into_inner().unwrap() {
        return Err(format!("serve: the hub refused this worker: {e}"));
    }
    Ok(())
}

/// What the worker's operations are given: its settings, kept in its
/// database.
pub struct WorkerContext {
    pub(super) settings: Kept<WorkerSettings>,
    /// Its folder.
    pub(super) dir: WorkerDir,
    /// In the running worker: read its hub's token again, and say what it did.
    relink: Option<Box<Relink>>,
    /// In the running worker: update its live pause state without restarting.
    pause: Option<Pause>,
}

type Relink = dyn Fn() -> Result<String, String> + Send + Sync;

/// The worker's settings, in its database, checked as a worker before they are
/// written.
fn worker_settings() -> Result<Kept<WorkerSettings>, String> {
    let dir = kept::dir()?;
    let checked = dir.clone();
    Ok(Kept::new(
        kept::settings(&dir),
        kept::SETTINGS_NAME,
        "`ensemble-worker setup`",
        move |s: &WorkerSettings| kept::resolve(s, &checked).map(|_| ()),
    ))
}

impl WithKept<WorkerSettings> for WorkerContext {
    fn kept(&self) -> Result<&Kept<WorkerSettings>, Error> {
        Ok(&self.settings)
    }
}

/// Its keys are kept sealed in its database ([`crate::kept`]).
impl WithPool for WorkerContext {
    fn can_keep_keys(&self) -> Result<(), Error> {
        kept::keys(&self.dir).ready().map_err(Error::failed)
    }

    fn keep_key(&self, name: &str, key: Option<&str>) -> Result<(), Error> {
        kept::keys(&self.dir).keep(name, key).map_err(Error::failed)
    }

    fn variable(&self, name: &str) -> Option<String> {
        use ensemble_config::Env;
        kept::variables(&self.dir).ok()?.get(name)
    }

    fn kept_pool(&self) -> Result<AnnPoolSetting, Error> {
        Ok(self.settings.read()?.ann_pool)
    }

    /// A change that would leave the worker's settings not loading is
    /// refused.
    fn change_pool(
        &self,
        change: Change,
        edit: &mut dyn FnMut(&mut AnnPoolSetting) -> Result<(), Error>,
    ) -> Result<Option<String>, Error> {
        self.settings.change(change, |s| {
            edit(&mut s.ann_pool)?;
            kept::resolve(s, &self.dir)
                .map(|_| ())
                .map_err(|e| Error::invalid(format!("nothing was changed: {e}")))
        })
    }

    fn pool_changed(&self) -> Option<String> {
        self.settings.changed()
    }

    fn pool(&self) -> Result<AnnPool, Error> {
        Ok(self.worker()?.llm)
    }

    /// Asked of the hub over a link of its own, as `peers` asks.
    fn shared_by(&self, worker: &str) -> Result<Vec<Found>, Error> {
        let (url, token) = worker_hub("provider").map_err(|e| Error::new(Code::Unavailable, e))?;
        let listed = ensemble_core::runtime::block_on(async {
            let mut link = ensemble_link::client::Connection::open(&url, &token).await?;
            let listed = link
                .call(ensemble_link::protocol::WORKERS, serde_json::json!({}))
                .await
                .map_err(|f| f.message());
            link.close().await;
            listed
        })
        .map_err(|e| Error::new(Code::Unavailable, format!("could not ask {url}: {e}")))?;
        let found = listed["workers"]
            .as_array()
            .and_then(|all| all.iter().find(|r| r["worker"] == worker))
            .ok_or_else(|| {
                Error::new(
                    Code::Unavailable,
                    format!("{worker} is not connected to {url} now, or is not yours"),
                )
            })?;
        Ok(crate::relay::shared_models(&found["models"]))
    }
}

impl WorkerContext {
    /// This computer's worker, which does not run: its settings, checked as
    /// a worker before they are written.
    pub fn new() -> Result<Self, String> {
        Ok(WorkerContext {
            settings: worker_settings()?,
            dir: kept::dir()?,
            relink: None,
            pause: None,
        })
    }

    /// Its settings as they are now, with the keys they name.
    fn worker(&self) -> Result<config::Worker, Error> {
        kept::load()
            .map_err(|e| Error::new(Code::Unavailable, e))?
            .ok_or_else(|| {
                Error::not_found("there is no worker yet").hint("`ensemble-worker setup` makes one")
            })
    }

    /// The worker, in the process that runs it, which reads its hub's token
    /// again with `relink` and updates `pause` live.
    pub fn running(
        relink: impl Fn() -> Result<String, String> + Send + Sync + 'static,
        pause: Pause,
    ) -> Result<Self, String> {
        let settings = worker_settings()?.on_change(|| {
            local::restart();
            Some("The running worker starts again with it; running tasks go on from their pushed work.".into())
        });
        Ok(WorkerContext {
            settings,
            dir: kept::dir()?,
            relink: Some(Box::new(relink)),
            pause: Some(pause),
        })
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Login {
    url: String,
    user: Option<String>,
    token: Option<String>,
    password: Option<String>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Join {
    url: String,
    code: String,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Logout {
    url: String,
}

const URL: Field = Field::text("url", "The hub's address, such as wss://hub.example.com.")
    .required()
    .positional();
const LOGIN: &[Field] = &[
    URL,
    Field::text(
        "user",
        "Your account on the hub: your password is asked, or read from stdin.",
    ),
    Field::text("token", "A token made elsewhere, in place of your account."),
    Field::secret("password", "Your password on the hub"),
];
const JOIN: &[Field] = &[
    URL,
    Field::text(
        "code",
        "A join code from `ensemble-hub user join-code` or your account.",
    )
    .required()
    .positional(),
];
const LOGOUT: &[Field] = &[URL];

#[derive(serde::Deserialize, serde::Serialize)]
struct Nothing {}

#[derive(serde::Deserialize, serde::Serialize)]
struct Named {
    name: String,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Workspace {
    path: String,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Import {
    settings: String,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct PauseInput {
    note: Option<String>,
    #[serde(default)]
    off: bool,
}

const NAME: &[Field] = &[Field::text(
    "name",
    "The worker's name, which a hub knows as <you>/<name>: letters, digits, '-', '_' or '.'.",
)
.required()
.positional()];
const WORKSPACE: &[Field] = &[Field::text(
    "path",
    "The folder it works in, of git repositories; ~/ is your home.",
)
.required()
.positional()];
const IMPORT: &[Field] = &[Field::text(
    "settings",
    "Settings as `settings show --json` prints them, whole.",
)
.required()
.positional()];
const PAUSE_FIELDS: &[Field] = &[
    Field::text(
        "note",
        "Why the worker is paused, shown in `workers` and the web UI.",
    )
    .positional(),
    Field::new("off", Kind::Flag, "Resume taking tasks."),
];

/// An operation that changes the worker's settings: `run` given the change it
/// makes, for the audit log.
pub(super) fn changing<I>(
    spec: Spec,
    run: impl Fn(&WorkerContext, I, Change) -> Result<serde_json::Value, Error> + Send + Sync + 'static,
) -> ensemble_ops::Operation<WorkerContext>
where
    I: serde::de::DeserializeOwned + serde::Serialize,
{
    operation(spec, move |c: &WorkerContext, caller: &Caller, input: I| {
        let change = Change::new(caller, &spec, &input);
        run(c, input, change)
    })
}

/// Make `edit` to the worker's settings and keep them with `change`, once
/// they load; say `said`, and what the running worker did with them.
pub(super) fn edit(
    c: &WorkerContext,
    change: Change,
    said: String,
    edit: impl FnOnce(&mut WorkerSettings) -> Result<(), Error>,
) -> Result<serde_json::Value, Error> {
    let note = c.settings.change(change, edit)?;
    Ok(serde_json::json!({ "said": said, "note": note }))
}

/// Every operation of the worker.
pub fn operations() -> Registry<WorkerContext> {
    let owner = Access::Owner;
    let mut all = vec![
        operation(
            Spec {
                name: "settings.show",
                summary: "Show every setting of the worker; its keys are never among them.",
                access: owner,
                input: &[],
            },
            |c: &WorkerContext, _: &Caller, _: Nothing| {
                let s = serde_json::to_value(c.settings.read()?)
                    .map_err(|e| Error::failed(e.to_string()))?;
                Ok(serde_json::json!({ "settings": s }))
            },
        )
        .shown(|out| ensemble_ops::Said {
            out: ensemble_ops::lines(&out["settings"]),
            note: None,
        }),
        operation(
            Spec {
                name: "settings.history",
                summary: "Show who changed the worker's settings, when, and with which operation.",
                access: owner,
                input: &[],
            },
            |c: &WorkerContext, _: &Caller, _: Nothing| {
                let log = ensemble_store::kept::audit(&c.dir.core()).map_err(Error::failed)?;
                let said: Vec<String> = log
                    .iter()
                    .map(|a| format!("{}  {}  {}  {}", a.at, a.who, a.operation, a.input))
                    .collect();
                Ok(serde_json::json!({
                    "said": if said.is_empty() { "no changes yet".to_string() } else { said.join("\n") },
                    "changes": log,
                }))
            },
        ),
        operation(
            Spec {
                name: "settings.import",
                summary: "Replace every setting with settings exported from a worker, once they load.",
                access: owner,
                input: IMPORT,
            },
            |c: &WorkerContext, caller: &Caller, input: Import| {
                let spec = Spec {
                    name: "settings.import",
                    summary: "",
                    access: Access::Owner,
                    input: IMPORT,
                };
                let change = Change::new(caller, &spec, serde_json::json!({}));
                let value: serde_json::Value = serde_json::from_str(&input.settings)
                    .map_err(|e| Error::invalid(format!("not JSON: {e}")).on("settings"))?;
                let settings: WorkerSettings =
                    serde_json::from_value(value.get("settings").cloned().unwrap_or(value))
                        .map_err(|e| {
                            Error::invalid(format!("not the worker's settings: {e}")).on("settings")
                        })?;
                let note = c.settings.keep(&settings, &change)?;
                Ok(
                    serde_json::json!({ "said": "the worker's settings are those imported", "note": note }),
                )
            },
        ),
        changing(
            Spec {
                name: "settings.name",
                summary: "Name the worker, as its hub knows it.",
                access: owner,
                input: NAME,
            },
            |c, input: Named, change| {
                let name = input.name.trim().to_string();
                edit(c, change, format!("the worker is {name}"), |s| {
                    s.name = name.clone();
                    Ok(())
                })
            },
        ),
        changing(
            Spec {
                name: "settings.workspace",
                summary: "Say which folder the worker works in: each git repository in it is a project.",
                access: owner,
                input: WORKSPACE,
            },
            |c, input: Workspace, change| {
                let path = input.path.trim().to_string();
                edit(c, change, format!("the worker works in {path}"), |s| {
                    s.workspace = path.clone();
                    Ok(())
                })
            },
        ),
        changing(
            Spec {
                name: "settings.pause",
                summary: "Pause the worker so it takes no new task, or resume it with --off; runs already going finish, and shared models stay shared.",
                access: owner,
                input: PAUSE_FIELDS,
            },
            |c, input: PauseInput, change| {
                let reason = input
                    .note
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(String::from);
                if input.off && reason.is_some() {
                    return Err(
                        Error::invalid("a resumed worker has no pause note").on("note")
                    );
                }
                let paused = !input.off;
                let pause_note = if paused { reason } else { None };
                c.settings.change_quiet(change, |s| {
                    s.paused = paused;
                    s.pause_note = pause_note.clone();
                    Ok(())
                })?;
                let live_note = if let Some(live) = &c.pause {
                    live.set(paused, pause_note.clone());
                    Some(if paused {
                        "The running worker is paused now; runs already going finish, and shared models stay shared.".to_string()
                    } else {
                        "The running worker takes tasks again.".to_string()
                    })
                } else {
                    None
                };
                let said = match (paused, pause_note.as_deref()) {
                    (true, Some(n)) => format!("the worker is paused ({n})"),
                    (true, None) => "the worker is paused".to_string(),
                    (false, _) => "the worker is not paused".to_string(),
                };
                Ok(serde_json::json!({
                    "paused": paused,
                    "pause_note": pause_note,
                    "said": said,
                    "note": live_note,
                }))
            },
        ),
    ];
    all.extend(ensemble_backends::ops::operations::<WorkerContext>(
        Side::Worker,
        Access::Owner,
    ));
    all.extend(super::harness::operations());
    all.push(changing(
        Spec {
            name: "login",
            summary: "Sign in to a hub (ws:// or wss://) and keep its token for the worker.",
            access: Access::Local,
            input: LOGIN,
        },
        |c, input: Login, change| login(c, input, change),
    ));
    all.push(changing(
        Spec {
            name: "join",
            summary: "Join a hub with a code made for your account, and keep its token for the worker.",
            access: Access::Local,
            input: JOIN,
        },
        |c, input: Join, change| {
            let url = hub_url(&input.url)?;
            let params = serde_json::json!({ "code": input.code.trim(), "client": client_name() });
            let token = sign_in(url, ensemble_link::protocol::JOIN, params)?;
            keep(c, url, &token, change)
        },
    ));
    all.push(changing(
        Spec {
            name: "logout",
            summary: "Forget a hub's token.",
            access: Access::Local,
            input: LOGOUT,
        },
        |c, input: Logout, change| logout(c, &input.url, change),
    ));
    Registry::new(all)
}

/// `login`: sign in to a hub over the link with your account, or take a token
/// made elsewhere, and keep it.
fn login(c: &WorkerContext, input: Login, change: Change) -> Result<serde_json::Value, Error> {
    let url = hub_url(&input.url)?;
    let token = match (&input.user, &input.token) {
        (Some(user), None) => {
            let password = input.password.as_deref().ok_or_else(|| {
                Error::invalid(format!("a password is needed to sign in as {user}")).on("password")
            })?;
            let params = serde_json::json!({
                "name": user, "password": password, "client": client_name(),
            });
            sign_in(url, ensemble_link::protocol::LOGIN, params)?
        }
        (None, Some(t)) => t.clone(),
        _ => {
            return Err(
                Error::invalid("give either `user` (your password is asked) or `token`").on("user"),
            );
        }
    };
    keep(c, url, &token, change)
}

/// `url`, when it is a hub's: a WebSocket's.
fn hub_url(url: &str) -> Result<&str, Error> {
    if url.starts_with("ws://") || url.starts_with("wss://") {
        Ok(url)
    } else {
        Err(Error::invalid(format!(
            "'{url}' is not a hub's URL, such as wss://hub.example.com"
        ))
        .on("url"))
    }
}

/// Sign in to the hub at `url` over a link without a token, asking `method`
/// with `params`: the access token it makes for this computer.
fn sign_in(url: &str, method: &str, params: serde_json::Value) -> Result<String, Error> {
    ensemble_core::runtime::block_on(ensemble_link::client::sign_in(url, method, params)).map_err(
        |failure| match failure {
            ensemble_link::client::Failure::Hub(e) => Error::new(Code::Unauthorized, e),
            ensemble_link::client::Failure::Broken(e) => Error::new(Code::Unavailable, e).on("url"),
        },
    )
}

/// What the worker signs in to a hub as, which the token the hub makes is
/// named after: `worker <name>`, the worker's name or else the computer's.
fn client_name() -> String {
    let name = this_worker()
        .map(|r| r.name)
        .ok()
        .or_else(host_name)
        .unwrap_or_else(|| "this computer".into());
    format!("worker {name}")
}

/// Check the token of the hub at `url`, keep it, and have the worker name
/// the hub.
fn keep(
    c: &WorkerContext,
    url: &str,
    token: &str,
    change: Change,
) -> Result<serde_json::Value, Error> {
    let hello = ensemble_core::runtime::block_on(ensemble_link::Link::new(url, token).hello())
        .map_err(|e| Error::new(Code::Unauthorized, e).on("token"))?;
    let mut tokens = crate::kept::Tokens::load()?;
    tokens.set(url, token);
    tokens.save()?;
    let mut said = vec![format!(
        "signed in to {url} as {} ({}: {})",
        hello.user,
        hello.role,
        hello.permissions.join(", ")
    )];
    // The worker names the hub it uses.
    let settings = c.settings.read().ok();
    if let Some(settings) = settings {
        let named = settings.hub;
        if named.as_deref() == Some(url) {
            // The running worker takes the new token as it is.
            if let Some(relink) = &c.relink {
                said.push(match relink() {
                    Ok(relinked) => format!("The running worker: {relinked}."),
                    Err(e) => e,
                });
            }
        } else {
            let set = c.settings.change(change, |s| {
                s.hub = Some(url.to_string());
                Ok(())
            });
            match set {
                Ok(note) => {
                    said.push(match named {
                        Some(before) => {
                            format!("The worker names this hub now, in place of {before}.")
                        }
                        None => "The worker names this hub now.".into(),
                    });
                    said.extend(note);
                }
                Err(e) => said.push(format!("The worker's hub was not changed: {e}")),
            }
        }
    } else {
        said.push(
            "There is no worker yet: `ensemble-worker setup` makes one; then sign in again, and it names this hub.".into(),
        );
    }
    Ok(serde_json::json!({
        "said": said.join("\n"),
        "user": hello.user,
        "role": hello.role,
        "permissions": hello.permissions,
    }))
}

/// `logout`: forget a hub's token, and have the worker name no hub when it
/// named that one.
fn logout(c: &WorkerContext, url: &str, change: Change) -> Result<serde_json::Value, Error> {
    let mut tokens = crate::kept::Tokens::load()?;
    let mut said = Vec::new();
    if tokens.remove(url) {
        tokens.save()?;
        said.push(format!("signed out of {url}"));
    } else {
        said.push(format!("no token kept for {url}"));
    }
    // A worker that names it would reach no hub: it names none now.
    let names = c
        .settings
        .read()
        .ok()
        .and_then(|s| s.hub)
        .is_some_and(|h| h == url);
    if names {
        let unset = c.settings.change(change, |s| {
            s.hub = None;
            Ok(())
        });
        match unset {
            Ok(note) => {
                said.push("The worker names no hub now.".into());
                said.extend(note);
            }
            Err(e) => said.push(format!("The worker still names it: {e}")),
        }
    }
    Ok(serde_json::json!({ "said": said.join("\n") }))
}

/// Whether this computer's worker runs: it answers on its socket.
fn worker_running() -> bool {
    state::worker_dir().is_ok_and(|dir| {
        std::os::unix::net::UnixStream::connect(state::worker_socket(&dir)).is_ok()
    })
}

/// `ensemble-worker peers`: your workers connected to your worker's hub now.
fn peers() -> Result<ExitCode, String> {
    let (url, token) = worker_hub("peers")?;
    let token = token.as_str();
    let listed = ensemble_core::runtime::block_on(async {
        let mut link = ensemble_link::client::Connection::open(&url, token).await?;
        let listed = link
            .call(ensemble_link::protocol::WORKERS, serde_json::json!({}))
            .await
            .map_err(|f| f.message());
        link.close().await;
        listed
    })?;
    let workers = listed["workers"].as_array().cloned().unwrap_or_default();
    if workers.is_empty() {
        println!("No worker you may use is connected to {url}.");
    }
    for n in workers {
        let names = |key: &str, field: Option<&str>| -> String {
            let all: Vec<&str> = n[key]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| match field {
                            Some(f) => v[f].as_str(),
                            None => v.as_str(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            if all.is_empty() {
                "-".into()
            } else {
                all.join(", ")
            }
        };
        println!(
            "{}\n  harnesses: {}\n  models: {}",
            n["worker"].as_str().unwrap_or("?"),
            names("harnesses", Some("harness")),
            names("models", Some("id"))
        );
        if let Some(version) = n["version"].as_str() {
            println!("  version: {version}");
        }
        if n["paused"] == true {
            match n["pause_note"].as_str() {
                Some(note) => println!("  paused: yes ({note})"),
                None => println!("  paused: yes"),
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `ensemble-worker setup`: find the agent CLIs, write this computer's worker
/// if there is none, and say what it runs tasks on.
fn setup(name: Option<String>, workspace: Option<String>, yes: bool) -> Result<ExitCode, String> {
    let interactive = std::io::stdin().is_terminal() && !yes;
    let found = setup::detect(true);
    println!(
        "Found: claude {}, opencode {}, codex {}{}",
        if found.claude { "yes" } else { "no" },
        if found.opencode { "yes" } else { "no" },
        if found.codex { "yes" } else { "no" },
        if found.servers.is_empty() {
            String::new()
        } else {
            format!(
                ", local model servers: {}",
                found
                    .servers
                    .iter()
                    .map(|(n, u)| format!("{n} ({u})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    );
    if !(found.claude || found.opencode || found.codex) {
        println!(
            "No agent CLI is on PATH: the harnesses claude-code, opencode and codex need theirs installed (`claude`, `opencode`, `codex`); builtin needs none."
        );
    }
    let dir = kept::dir()?;
    let store = kept::settings(&dir);
    if store.read()?.is_some() {
        println!("This computer has a worker already; keeping it.");
    } else {
        let name = match name {
            Some(name) => name,
            None if interactive => ask(
                "What is this computer's worker called? A hub knows it as <you>/<name>.",
                host_name().as_deref(),
            )?,
            None => {
                return Err("setup: name this computer's worker with --name <name>.".into());
            }
        };
        let workspace = match workspace {
            Some(workspace) => workspace,
            None if interactive => ask(
                "Which folder does it work in? Each git repository directly inside it is a project.",
                Some(setup::WORKSPACE),
            )?,
            None => setup::WORKSPACE.to_string(),
        };
        let settings = setup::starting(&name, &workspace)?;
        store.write(&settings, &Change::by_this_computer("setup"))?;
        println!(
            "Made the worker '{name}', working in {workspace}, kept in {}.",
            dir.database().display()
        );
        let installed: Vec<&str> = setup::not_added(&settings.harnesses)
            .into_iter()
            .map(|k| k.as_str())
            .collect();
        println!(
            "It has no harness yet{}: add one with `ensemble-worker harness add <harness> --command <cli> --max-seconds <s> --max-steps <n> --max-concurrent <n>` (builtin takes no command and `--max-tokens <n>`), and nothing runs until you do.",
            if installed.is_empty() {
                String::new()
            } else {
                format!(
                    " (installed here: {}, and builtin, which needs nothing)",
                    installed.join(", ")
                )
            }
        );
    }
    println!();
    let worker = this_worker().map_err(|e| format!("setup: {e}"))?;
    let healthy = report_doctor(&worker)?;
    println!();
    if healthy {
        println!(
            "Done. Clone the repositories its tasks are for into {}, sign in to your hub with `ensemble-worker login <url> --user <name>` or `ensemble-worker join <url> <code>`, and start the worker with `ensemble-worker serve`; keep it running.",
            worker.workspace.display()
        );
        Ok(ExitCode::SUCCESS)
    } else {
        println!(
            "Setup is not finished: fix what is listed above, then run `ensemble-worker setup` again."
        );
        Ok(ExitCode::FAILURE)
    }
}

/// Print what is wrong with `worker`, each with its fix, and say whether
/// nothing was.
fn report_doctor(worker: &config::Worker) -> Result<bool, String> {
    let mut findings = setup::structure(worker, &means(worker, None));
    findings.extend(setup::providers(&worker.llm));
    let mut all_ok = true;
    for f in &findings {
        let label = match f.level {
            setup::Level::Ok => "ok",
            setup::Level::Note => "note",
            setup::Level::Problem => {
                all_ok = false;
                "problem"
            }
        };
        println!("{label}: {}", f.what);
        if let (Some(fix), false) = (&f.fix, f.level == setup::Level::Ok) {
            println!("  fix: {fix}");
        }
    }
    Ok(all_ok)
}

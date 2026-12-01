//! The worker, `ensemble-worker`: this computer's power for the people of a
//! hub. It runs the tasks the hub keeps for its owner on its harnesses and
//! the models of its ANN pool, in the git repositories of its workspace, and
//! serves the hub and its owner's other workers the models it shares.
//!
//! ```text
//!   the hub (ensemble-hub)
//!         ^  the link, a WebSocket the worker opens (ensemble-link)
//!         |
//!   ensemble-worker serve                  (daemon, presence)
//!         |  a repository loop per repository of its workspace (ensemble-tasks: queue)
//!         v
//!   the pair the hub chose for the task   (ensemble-agents: means)
//!         v
//!   claude -p, opencode run, codex exec, builtin
//!                                          (ensemble-agents: external)
//! ```
//!
//! Each harness is a CLI the user already has, started headless in the
//! task's worktree, or `builtin` (a loop in this binary). Ensemble reads what
//! the run does as it works and reports what it changed. A repository loop knows the
//! worker's means and the router and nothing about the CLIs; the adapters in
//! `external` know how each CLI is started and read. `ARCHITECTURE.md` is the
//! map of the whole.
//!
//! The command line (`cli`), and what each group of commands does (`cmd`), is
//! for the person who runs this computer's worker; [`main`] is the
//! executable's. Client agents reach the hub over MCP, and run nothing of
//! Ensemble.

mod cli;
mod cmd;
mod daemon;
pub mod kept;
mod presence;
mod relay;
pub mod setup;

use clap::FromArgMatches;
use cmd::worker::WorkerContext;
use ensemble_agents::means::Means;
use ensemble_config::{self as config, RelayAt};
use ensemble_core::state;
use ensemble_ops::cli::matched;
use ensemble_ops::{Error, Registry};
use std::path::PathBuf;
use std::process::ExitCode;

/// The `ensemble-worker` executable.
pub fn main() -> ExitCode {
    if cfg!(windows) {
        eprintln!(
            "ensemble-worker: Windows is not supported: it starts agent CLIs as process groups and runs gates with `sh -c`. Use WSL."
        );
        return ExitCode::FAILURE;
    }
    let worker = cmd::worker::operations();
    let matches = cli::command(&worker).get_matches();
    match dispatch(&matches, &worker) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("ensemble-worker: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Run what `matches` names: one of the worker's operations, or one of the
/// other commands.
fn dispatch(
    matches: &clap::ArgMatches,
    worker: &Registry<WorkerContext>,
) -> Result<ExitCode, String> {
    if let Some(dir) = matches.get_one::<PathBuf>("config_dir") {
        state::use_root(dir)?;
    }
    if matched(worker, matches).is_some() {
        // The running worker runs it, else this process does.
        let socket = state::worker_socket(&state::worker_dir()?);
        let route = ensemble_ops::local::Route::to(&socket, WorkerContext::new);
        let call = |name: &str, input| {
            route
                .as_ref()
                .map_err(|e| Error::failed(e.clone()))?
                .call(worker, name, input)
        };
        if let Some((name, leaf)) = matched(worker, matches) {
            return ensemble_ops::cli::run(worker, &call, name, leaf);
        }
    }
    let cli = cli::Cli::from_arg_matches(matches).map_err(|e| e.to_string())?;
    cmd::worker::run(cli.command)
}

/// What `worker` has to run tasks on: the harnesses a person added that are
/// found and not known to be logged out, and its ANN pool, its providers
/// reached through the hub at `relay` when it serves them there.
fn means(worker: &config::Worker, relay: Option<&RelayAt>) -> Means {
    let harnesses = worker
        .harnesses
        .each()
        .into_iter()
        .filter(|h| !h.missing && setup::logged_in(h.kind) != Some(false))
        .collect();
    Means::new(harnesses, worker.llm.clone(), worker.llm.backends(relay))
}

/// This computer's worker, from its settings, with the keys they name from
/// the environment or those it keeps.
fn this_worker() -> Result<config::Worker, String> {
    kept::load()?.ok_or_else(|| {
        "this computer has no worker yet; `ensemble-worker setup` or `ensemble-worker init` makes one".to_string()
    })
}

/// The hub server this computer's worker names, and its token.
fn worker_hub(command: &str) -> Result<(String, String), String> {
    let worker = this_worker().map_err(|e| format!("{command}: {e}"))?;
    let url = worker.hub.ok_or_else(|| {
        format!(
            "{command}: this computer's worker names no hub; `ensemble-worker login <url>` names one"
        )
    })?;
    let token = kept::Tokens::load()?
        .get(&url)
        .ok_or_else(|| {
            format!("{command}: no token for the hub {url}. Sign in first: ensemble-worker login {url} --user <name>, or ensemble-worker join {url} <code>")
        })?
        .to_string();
    Ok((url, token))
}

/// This computer's name, offered as the worker's name when setup asks, and
/// the name of its token when it signs in to a hub before it has a worker.
fn host_name() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .ok()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
}

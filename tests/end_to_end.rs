//! End-to-end tests: the real executables, `ensemble-hub` and
//! `ensemble-worker`, their settings in their databases, and a stand-in for
//! the OpenCode CLI.
//!
//! The unit suites cover the request path with fakes injected. These cover what
//! fakes cannot: that each executable parses its arguments, finds its
//! settings, starts a harness's CLI with the right command line and
//! environment, runs a
//! hub and a worker that work through tasks together, and asks a real socket
//! which models it serves.
//!
//! No test here needs the network, a model server or an agent CLI.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

const HUB: &str = env!("CARGO_BIN_EXE_ensemble-hub");
const WORKER: &str = env!("CARGO_BIN_EXE_ensemble-worker");

/// Port 1 is reserved and nothing listens there.
const NOWHERE: &str = "http://127.0.0.1:1/v1";
/// What has a worker look at its workspace and its hub every so many seconds.
const RESCAN_VARIABLE: &str = "ENSEMBLE_WORKER_RESCAN_SECONDS";
/// Who a worker's commits are by.
const GIT_IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "Worker"),
    ("GIT_AUTHOR_EMAIL", "worker@example.com"),
    ("GIT_COMMITTER_NAME", "Worker"),
    ("GIT_COMMITTER_EMAIL", "worker@example.com"),
];

/// A scratch project that cleans itself up.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "ensemble-it-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Scratch(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// Where the project's tasks and runs go: its state directory, under
    /// the scratch's own XDG state directory.
    fn state(&self) -> PathBuf {
        ensemble_core::state::dir_in(
            &self.0.with_extension("xdg-state").join("ensemble/worker"),
            &self.0,
        )
        .unwrap()
    }

    /// This scratch computer's worker: `desk`, working in
    /// [`Scratch::workspace`], with no provider, when it has none yet. Its
    /// folder, where its database is.
    fn worker(&self) -> PathBuf {
        if worker_settings(&self.worker_dir()).is_none() {
            self.worker_with(pool(json!({}), &[]));
        }
        self.worker_dir()
    }

    /// The worker `desk`, working in [`Scratch::workspace`], with `pool` as
    /// its ANN pool, its hub and harnesses as they were.
    fn worker_with(&self, pool: Value) -> PathBuf {
        let dir = self.worker_dir();
        let mut worker = worker_doc("desk", pool);
        worker["workspace"] = json!(self.workspace());
        // The hub it names, if it names one, and its harnesses, it keeps.
        if let Some(before) = worker_settings(&dir) {
            worker["hub"] = before["hub"].clone();
            worker["harnesses"] = before["harnesses"].clone();
        }
        write_worker(&dir, worker);
        dir
    }

    /// The worker with its OpenCode harness added, run as `command`, two
    /// runs at once; its other harnesses and its pool as they were.
    fn on_opencode(&self, command: &str) -> PathBuf {
        let dir = self.worker();
        let mut worker = read_worker(&dir);
        worker["harnesses"]["opencode"] = json!({
            "missing": false, "command": command,
            "max_seconds": 1800, "max_steps": 30, "max_concurrent": 2, "models": [],
        });
        write_worker(&dir, worker);
        dir
    }

    /// The worker `desk` with `openai-local` at `url` and two of its LLMs
    /// added, its harnesses as they were.
    fn local_provider(&self, url: &str) -> PathBuf {
        self.worker_with(local_provider(url))
    }

    /// The scratch computer's worker's workspace: a folder of git
    /// repositories, each a project.
    fn workspace(&self) -> PathBuf {
        self.0.with_extension("workspace")
    }

    /// A git repository `name` in the workspace, with one commit: a project
    /// the worker works on.
    fn repo(&self, name: &str) -> PathBuf {
        let dir = self.workspace().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        ensemble_agents::worktree::testing::repo(&dir);
        dir.canonicalize().unwrap()
    }

    /// Where the tasks and runs of the workspace's repository `name` go.
    fn state_of(&self, name: &str) -> PathBuf {
        ensemble_core::state::dir_in(
            &self.0.with_extension("xdg-state").join("ensemble/worker"),
            &self.workspace().join(name),
        )
        .unwrap()
    }

    /// This scratch computer's worker folder, `~/.local/state/ensemble/worker/`.
    fn worker_dir(&self) -> PathBuf {
        self.0.with_extension("xdg-state").join("ensemble/worker")
    }

    /// A path in the project; `@worker/<file>` is one in the worker's folder, and `@state/<path>` one
    /// in the project's state directory.
    fn place(&self, name: &str) -> PathBuf {
        if let Some(rest) = name.strip_prefix("@worker/") {
            self.worker_dir().join(rest)
        } else if let Some(rest) = name.strip_prefix("@state/") {
            self.state().join(rest)
        } else {
            self.0.join(name)
        }
    }

    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let p = self.place(name);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, contents).expect("write scratch file");
        p
    }

    /// What the stand-in CLI saved: `args` or `config`.
    fn seen(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.with_extension("bin").join(name))
            .unwrap_or_else(|e| panic!("read {name}: {e}"))
    }

    /// A stand-in for `opencode`, kept outside the project so it is not one
    /// of the files a run changes. It answers `--version`; otherwise it saves
    /// its arguments (one per line) and its inline config beside itself,
    /// runs `body`, and prints `answer` as OpenCode's JSON events.
    fn opencode(&self, answer: &str, body: &str) -> String {
        let bin = self.0.with_extension("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = bin.join("opencode");
        let event = serde_json::json!({"type": "text", "part": {"text": answer}}).to_string();
        let script = format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && exit 0\nprintf '%s\\n' \"$@\" > '{seen}/args'\nprintf '%s' \"$OPENCODE_CONFIG_CONTENT\" > '{seen}/config'\n{body}\nprintf '%s\\n' '{{\"type\":\"step_start\",\"part\":{{}}}}'\nprintf '%s\\n' '{}'\n",
            event.replace('\'', "'\\''"),
            seen = bin.display()
        );
        std::fs::write(&path, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
        let _ = std::fs::remove_dir_all(self.0.with_extension("bin"));
        let _ = std::fs::remove_dir_all(self.0.with_extension("xdg-data"));
        let _ = std::fs::remove_dir_all(self.0.with_extension("xdg-config"));
        let _ = std::fs::remove_dir_all(self.0.with_extension("machines"));
        let _ = std::fs::remove_dir_all(self.0.with_extension("xdg-state"));
        let _ = std::fs::remove_dir_all(self.0.with_extension("xdg-cache"));
        let _ = std::fs::remove_dir_all(self.workspace());
    }
}

/// A worker's settings: `name`, with `pool` as its ANN pool; its workspace
/// and its hub are filled in where it runs.
fn worker_doc(name: &str, pool: Value) -> Value {
    json!({
        "name": name,
        "workspace": null,
        "hub": null,
        "paused": false,
        "pause_note": null,
        "ann_pool": pool,
        "harnesses": harnesses(),
    })
}

/// A worker's harnesses as a new one starts with them: none.
fn harnesses() -> Value {
    json!({ "claude_code": null, "codex": null, "opencode": null, "builtin": null })
}

/// A worker's ANN pool of `providers`, by name, with the models `added`, each
/// an LLM as `<provider>:<id>` answering in 4096 tokens at most when alone,
/// sharing none.
fn pool(providers: Value, added: &[&str]) -> Value {
    let mut models: Vec<Value> = added
        .iter()
        .map(|name| {
            let (provider, id) = name.split_once(':').unwrap();
            let mut model = model_added(provider, id);
            model["kind"]["max_answer_tokens"] = json!(4096);
            model
        })
        .collect();
    models.sort_by_key(|m| (m["provider"].to_string(), m["id"].to_string()));
    json!({ "providers": providers, "models": models })
}

/// The model `id` of `provider`, a medium LLM added, of a known context
/// window.
fn model_added(provider: &str, id: &str) -> Value {
    json!({
        "provider": provider,
        "id": id,
        "kind": { "type": "llm", "tier": "medium", "context_window": 32768, "tools": null },
        "missing": false,
        "shared": false,
    })
}

/// The model `id` of `provider`, an embedding model added.
fn embedding_added(provider: &str, id: &str) -> Value {
    json!({
        "provider": provider,
        "id": id,
        "kind": { "type": "embedding", "dimensions": 768 },
        "missing": false,
        "shared": false,
    })
}

/// An OpenAI-compatible server at `url`, as a provider taking at most
/// `timeout` seconds and one call at once.
fn openai(url: &str, timeout: u64) -> Value {
    json!({ "type": "openai-compatible-api", "base_url": url, "api_key_env": null, "timeout_seconds": timeout, "max_concurrent": 1 })
}

/// The settings of the worker in `dir`, as its database keeps them, if it
/// has any.
fn worker_settings(dir: &Path) -> Option<Value> {
    use ensemble_config::kept::Keep;
    ensemble_worker::kept::settings(&ensemble_core::state::WorkerDir::new(dir))
        .read()
        .unwrap()
        .map(|s| serde_json::to_value(s).unwrap())
}

/// The settings of the worker in `dir`.
fn read_worker(dir: &Path) -> Value {
    worker_settings(dir).expect("the worker has its settings")
}

/// Keep `settings` as those of the worker in `dir`, as nothing but a test
/// does, which a running worker does not hear of.
fn write_worker(dir: &Path, settings: Value) {
    use ensemble_config::kept::{Change, Keep};
    let settings: ensemble_config::WorkerSettings = serde_json::from_value(settings).unwrap();
    ensemble_worker::kept::settings(&ensemble_core::state::WorkerDir::new(dir))
        .write(&settings, &Change::by_this_computer("test"))
        .unwrap();
}

/// A pool of `openai-local` at `url`, with two of its models added.
fn local_provider(url: &str) -> Value {
    pool(
        json!({ "openai-local": {
            "type": "openai-compatible-api",
            "base_url": url,
            "api_key_env": "ENSEMBLE_TEST_LOCAL_KEY",
            "timeout_seconds": 20,
            "max_concurrent": 1,
        } }),
        &["openai-local:qwen3-coder", "openai-local:small"],
    )
}

/// The executable `program`, run in `scratch` with none of the test variables
/// inherited: a stale one would silently change what is being tested.
fn command(scratch: &Scratch, program: &str) -> Command {
    let mut c = Command::new(program);
    c.current_dir(scratch.path())
        .env("XDG_STATE_HOME", scratch.0.with_extension("xdg-state"))
        .env("XDG_CACHE_HOME", scratch.0.with_extension("xdg-cache"))
        .env("XDG_CONFIG_HOME", scratch.0.with_extension("xdg-config"))
        .env("XDG_DATA_HOME", scratch.0.with_extension("xdg-data"))
        .env_remove("ENSEMBLE_TEST_LOCAL_URL")
        .env_remove("ENSEMBLE_TEST_LOCAL_KEY");
    c
}

/// The worker with only the scratch's directories set, and none of the test
/// variables: as it starts as a service, with a git identity to commit a
/// task's work as, but looking at its workspace and its hub every second, not
/// every half minute.
fn bare_command(scratch: &Scratch) -> Command {
    let mut c = Command::new(WORKER);
    c.current_dir(scratch.path())
        .env(RESCAN_VARIABLE, "1")
        .envs(GIT_IDENTITY)
        .env("XDG_STATE_HOME", scratch.0.with_extension("xdg-state"))
        .env("XDG_CACHE_HOME", scratch.0.with_extension("xdg-cache"))
        .env("XDG_CONFIG_HOME", scratch.0.with_extension("xdg-config"))
        .env("XDG_DATA_HOME", scratch.0.with_extension("xdg-data"));
    c
}

fn worker_command(scratch: &Scratch) -> Command {
    command(scratch, WORKER)
}

fn hub_command(scratch: &Scratch) -> Command {
    command(scratch, HUB)
}

fn ensemble_worker(scratch: &Scratch, args: &[&str]) -> std::process::Output {
    worker_command(scratch)
        .args(args)
        .output()
        .expect("run ensemble-worker")
}

fn ensemble_hub(scratch: &Scratch, args: &[&str]) -> std::process::Output {
    hub_command(scratch)
        .args(args)
        .output()
        .expect("run ensemble-hub")
}

fn stdout_of(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr_of(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

/// Answer every request with `body` (200, JSON) until the test ends.
fn models_stub(body: &str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let url = format!(
        "http://127.0.0.1:{}/v1",
        listener.local_addr().unwrap().port()
    );
    let body = body.to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let mut reader = BufReader::new(&stream);
            let mut length = 0;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                    break;
                }
                if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            // Read the body too: closing with it unread resets the connection,
            // and the client can see the reset before the answer.
            let _ = reader.read_exact(&mut vec![0; length]);
            let mut stream = &stream;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.flush();
        }
    });
    url
}

// ---------------------------------------------------------------------------
// The CLI
// ---------------------------------------------------------------------------

#[test]
fn an_api_key_written_into_the_workers_settings_is_refused() {
    let s = Scratch::new("inline-key");
    let dir = s.worker();
    let mut settings = read_worker(&dir);
    settings["ann_pool"]["providers"]["x"] = openai("http://127.0.0.1:1/v1", 5);
    settings["ann_pool"]["providers"]["x"]["api_key"] = json!("sk-should-never-be-here");
    let out = ensemble_worker(&s, &["settings", "import", &settings.to_string()]);
    assert!(
        !out.status.success(),
        "secrets in the worker's settings must not load"
    );
    assert!(stderr_of(&out).contains("api_key"), "{}", stderr_of(&out));
    assert!(
        read_worker(&dir)["ann_pool"]["providers"]
            .get("x")
            .is_none()
    );
}

// ---------------------------------------------------------------------------
// Starting the agent's CLI
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// The worker
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Getting started
// ---------------------------------------------------------------------------

/// A directory of stand-ins for the client and agent CLIs. Each answers
/// `--version`, and otherwise saves its arguments, one per line, to
/// `<name>.args` beside itself.
fn stub_clis(scratch: &Scratch, names: &[&str]) -> PathBuf {
    let bin = scratch.0.with_extension("clis");
    std::fs::create_dir_all(&bin).unwrap();
    for name in names {
        let path = bin.join(name);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && exit 0\nprintf '%s\\n' \"$@\" > '{}/{name}.args'\n",
                bin.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    bin
}

/// The worker, with only `bin` on its PATH, so no real CLI is ever started.
fn with_path(scratch: &Scratch, bin: &Path) -> Command {
    let mut c = Command::new(WORKER);
    c.current_dir(scratch.path())
        .env("PATH", bin)
        .env("XDG_STATE_HOME", scratch.0.with_extension("xdg-state"))
        .env("XDG_CONFIG_HOME", scratch.0.with_extension("xdg-config"))
        .env("XDG_CACHE_HOME", scratch.0.with_extension("xdg-cache"))
        .env("XDG_DATA_HOME", scratch.0.with_extension("xdg-data"))
        .env("HOME", scratch.0.with_extension("home"));
    c
}

#[test]
fn setup_writes_the_worker_and_says_what_it_runs_tasks_on() {
    let s = Scratch::new("setup");
    let bin = stub_clis(&s, &["claude", "opencode"]);
    let out = with_path(&s, &bin)
        .args(["setup", "--yes", "--name", "desk", "--workspace", "~/code"])
        .output()
        .unwrap();
    let said = stdout_of(&out);
    assert!(out.status.success(), "{said}\n{}", stderr_of(&out));
    assert!(
        said.contains("Found: claude yes, opencode yes, codex no"),
        "{said}"
    );
    assert!(
        said.contains("holds no git repository")
            && said.contains("it has no harness")
            && said.contains("ensemble-worker harness add")
            && said.contains("Done.")
            && said.contains("ensemble-worker serve"),
        "{said}"
    );
    let worker = s.worker_dir();
    let written = read_worker(&worker);
    assert_eq!(
        (&written["name"], &written["workspace"]),
        (&json!("desk"), &json!("~/code")),
        "{written}"
    );
    assert!(
        !bin.join("claude.args").exists(),
        "nothing is registered with an agent CLI"
    );

    // A second run keeps the worker that is there.
    let again = with_path(&s, &bin)
        .args(["setup", "--yes"])
        .output()
        .unwrap();
    assert!(
        stdout_of(&again).contains("keeping it"),
        "{}",
        stdout_of(&again)
    );
    assert_eq!(read_worker(&worker), written);
}

#[test]
fn setup_without_any_agent_cli_says_so_and_writes_the_worker() {
    let s = Scratch::new("setup-nothing");
    let bin = stub_clis(&s, &[]);
    let out = with_path(&s, &bin)
        .args(["setup", "--yes", "--name", "desk"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains("No agent CLI is on PATH"),
        "{}",
        stdout_of(&out)
    );
    let written = read_worker(&s.worker_dir());
    assert_eq!(written["workspace"], "~/ensemble", "{written}");
}

#[test]
fn doctor_says_what_is_wrong_and_how_to_fix_it() {
    let s = Scratch::new("doctor");
    s.local_provider(NOWHERE);
    s.on_opencode("/nonexistent/opencode");
    let out = ensemble_worker(&s, &["doctor"]);
    assert!(!out.status.success());
    let text = stdout_of(&out);
    assert!(
        text.contains("problem: opencode: `/nonexistent/opencode` is not found"),
        "{text}"
    );
    assert!(text.contains("fix: install it"), "{text}");
    assert!(text.contains("problem: openai-local"), "{text}");
    assert!(text.contains("fix: start the model server"), "{text}");

    let s = Scratch::new("doctor-ok");
    s.local_provider(NOWHERE);
    s.on_opencode("true");
    let url = models_stub(r#"{"data":[{"id":"qwen3-coder"},{"id":"small"}]}"#);
    s.local_provider(&url);
    s.on_opencode("true");
    let out = ensemble_worker(&s, &["doctor"]);
    let text = stdout_of(&out);
    assert!(out.status.success(), "{text}");
    assert!(!text.contains("problem"), "{text}");
    assert!(
        text.contains("ok: it runs tasks on: opencode on openai-local:qwen3-coder (medium), opencode on openai-local:small (medium)"),
        "{text}"
    );
}

// ---------------------------------------------------------------------------
// The worker's tasks
// ---------------------------------------------------------------------------

/// Wait up to `seconds` for `done` to be true.
fn wait_for(seconds: u64, mut done: impl FnMut() -> bool) -> bool {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    while std::time::Instant::now() < end {
        if done() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    done()
}

fn sigterm(child: &Child) {
    let status = Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .unwrap();
    assert!(status.success());
}

/// Call the tool `name` of the hub's MCP at `address`, with `token` as the
/// API key, as a client agent does: the text it answers.
fn mcp_tool(address: &str, token: &str, name: &str, arguments: serde_json::Value) -> String {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let call = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    });
    let mut resp = agent
        .post(format!("http://{address}/mcp"))
        .header("content-type", "application/json")
        .header("authorization", &format!("Bearer {token}"))
        .send(call.to_string())
        .unwrap();
    let answer: serde_json::Value =
        serde_json::from_str(&resp.body_mut().read_to_string().unwrap()).unwrap();
    answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no text: {answer}"))
        .to_string()
}

#[test]
fn the_worker_works_on_the_tasks_of_each_repository_in_its_workspace_and_stops_on_sigterm() {
    let s = Scratch::new("serve");
    let cli = s.opencode("renamed it", "echo bar > a.txt");
    s.local_provider(NOWHERE);
    s.on_opencode(&cli);
    let shop = s.repo("shop");
    std::fs::write(shop.join("a.txt"), "foo\n").unwrap();
    // Not a repository, so not a project.
    std::fs::create_dir_all(s.workspace().join("notes")).unwrap();
    let (_hub, address, token) = with_hub(&s);
    let mut worker = start_worker(&s);
    // A client agent makes the task, on the hub alone.
    let said = mcp_tool(
        &address,
        &token,
        "submit",
        serde_json::json!({
            "project": "shop", "title": "Rename foo", "task": "rename foo to bar", "definition_of_done": "It is done.",
        }),
    );
    assert!(said.contains("0001-rename-foo"), "{said}");
    assert!(
        wait_for(30, || outcome_of(&s, "shop", "0001-rename-foo").is_some()),
        "the worker did not run the task"
    );
    let outcome = outcome_of(&s, "shop", "0001-rename-foo").unwrap();
    assert_eq!(
        outcome.status,
        ensemble_tasks::tasks::Status::Done,
        "{}",
        outcome.text
    );
    assert_eq!(
        git_in(&shop, &["show", "ensemble/0001-rename-foo:a.txt"]),
        "bar",
        "its work is on its branch"
    );
    assert_eq!(
        std::fs::read_to_string(shop.join("a.txt")).unwrap(),
        "foo\n",
        "and the project is left alone"
    );
    assert!(
        s.state_of("shop")
            .join("runs/0001-rename-foo/log.txt")
            .is_file(),
        "its run is kept in the repository's state directory"
    );
    assert!(
        !s.workspace().join("notes/.ensemble").exists(),
        "a folder that is no repository is left alone"
    );
    // What it reported is shared, for the vault to learn from.
    let shares = share_files(&hub_dir(&s));
    assert!(
        shares.iter().any(|f| f.contains("client: task")
            && f.contains("title: Rename foo")
            && f.contains("Its report:\nrenamed it")),
        "{shares:?}"
    );
    let status = ensemble_worker(&s, &["status"]);
    assert!(
        stdout_of(&status).contains("projects: shop") && stdout_of(&status).contains("running"),
        "{}",
        stdout_of(&status)
    );

    // One worker per computer: a second one refuses.
    let second = bare_command(&s)
        .args(["serve"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert!(
        stderr_of(&second).contains("already runs the worker"),
        "{}",
        stderr_of(&second)
    );

    sigterm(&worker);
    let status = worker.wait().unwrap();
    assert!(status.success(), "the worker ends cleanly on SIGTERM");
    assert!(
        !s.state_of("shop").join("ensemble.lock").exists(),
        "the repository's lock is released"
    );
}

#[test]
fn a_task_stopped_in_the_middle_is_run_again_when_the_worker_starts_again() {
    let s = Scratch::new("serve-resume");
    // The first run is slow and is stopped; the marker says it had started, so
    // the run after it answers at once.
    let marker = s.0.with_extension("bin").join("started");
    let body = format!(
        "if [ -e '{0}' ]; then :; else touch '{0}'; sleep 60; fi",
        marker.display()
    );
    let cli = s.opencode("done", &body);
    s.local_provider(NOWHERE);
    s.on_opencode(&cli);
    s.repo("shop");
    let _hub = with_hub(&s);
    let mut first = start_worker(&s);
    add_task(&s, "shop", "Slow", "take your time");
    assert!(wait_for(30, || marker.exists()));
    assert_eq!(
        task_of(&s, "shop", "0001-slow").running_on.as_deref(),
        Some("desk")
    );
    sigterm(&first);
    first.wait().unwrap();
    assert!(
        outcome_of(&s, "shop", "0001-slow").is_none(),
        "a stopped task has no result"
    );
    let task = task_of(&s, "shop", "0001-slow");
    assert_eq!(
        (task.interrupted_on.as_deref(), task.pinned_to.as_deref()),
        (Some("desk"), Some("desk")),
        "its work is in desk's repository"
    );

    // The worker finds the repository again, and runs it again when it starts.
    let _second = start_worker(&s);
    assert!(
        wait_for(30, || outcome_of(&s, "shop", "0001-slow").is_some()),
        "the worker did not run it again"
    );
}

// ---------------------------------------------------------------------------
// stats
// ---------------------------------------------------------------------------

#[test]
fn every_run_leaves_a_record_that_stats_sums_up() {
    let s = Scratch::new("stats");
    let cli = s.opencode("fine", "");
    s.local_provider(NOWHERE);
    s.on_opencode(&cli);
    s.repo("shop");
    let none = ensemble_worker(&s, &["stats"]);
    assert!(
        stdout_of(&none).contains("No runs recorded"),
        "{}",
        stdout_of(&none)
    );

    let _hub = with_hub(&s);
    let mut worker = start_worker(&s);
    add_task(&s, "shop", "Look", "look");
    add_task(&s, "shop", "Look again", "look again");
    assert!(
        wait_for(30, || outcome_of(&s, "shop", "0001-look").is_some()
            && outcome_of(&s, "shop", "0002-look-again").is_some()),
        "the worker did not run them"
    );
    sigterm(&worker);
    worker.wait().unwrap();

    let table = ensemble_worker(&s, &["stats"]);
    let text = stdout_of(&table);
    let row = text
        .lines()
        .find(|l| l.starts_with("opencode on qwen3-coder"))
        .unwrap_or_else(|| panic!("{text}"));
    let cells: Vec<&str> = row.split_whitespace().collect();
    assert_eq!(
        (cells[3], cells[4]),
        ("2", "0"),
        "2 runs, no failure: {row}"
    );

    let json = ensemble_worker(&s, &["stats", "--json", "--since", "1h"]);
    let parsed: serde_json::Value = serde_json::from_str(&stdout_of(&json)).unwrap();
    assert_eq!(
        (&parsed[0]["harness"], &parsed[0]["model"]),
        (&json!("opencode"), &json!("qwen3-coder"))
    );
    assert_eq!(parsed[0]["runs"], 2);

    let bad = ensemble_worker(&s, &["stats", "--since", "soon"]);
    assert!(!bad.status.success());
    assert!(stderr_of(&bad).contains("duration"), "{}", stderr_of(&bad));
}

// -{75}
// git
// -{75}

/// Run git in `dir`, as T, and what it printed.
fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=T", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

// ---------------------------------------------------------------------------
// The hub
// ---------------------------------------------------------------------------

#[test]
fn hub_init_writes_a_hub_and_its_vault_and_check_says_which_model_distills() {
    let scratch = Scratch::new("hub-init");
    let hub = hub_dir(&scratch);
    let out = ensemble_hub(&scratch, &["check"]);
    assert!(!out.status.success());
    assert!(
        stderr_of(&out).contains("ensemble-hub init"),
        "{}",
        stderr_of(&out)
    );

    let out = ensemble_hub(&scratch, &["init", "--owner", "Acme"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let made = read_hub(&hub);
    assert_eq!(made["owner"], "Acme");
    assert!(
        made.get("listen").is_none(),
        "where it listens is `serve`'s"
    );
    assert_eq!(made["registration"], json!({ "type": "closed" }));
    assert_eq!(made["ann_pool"], json!({ "providers": {}, "models": [] }));
    assert!(
        hub.join("knowledge/vault/.git").exists(),
        "the vault is a git repository"
    );
    assert!(hub.join("core/database.db").exists(), "{}", hub.display());
    let again = ensemble_hub(&scratch, &["init"]);
    assert!(
        !again.status.success(),
        "it does not overwrite without --force"
    );
    // What the NixOS module runs before each start: the settings stay.
    let kept = ensemble_hub(&scratch, &["init", "--keep"]);
    assert!(kept.status.success(), "{}", stderr_of(&kept));
    assert!(stdout_of(&kept).is_empty(), "{}", stdout_of(&kept));
    let shown = stdout_of(&ensemble_hub(&scratch, &["settings", "show"]));
    assert!(
        shown.contains("owner: Acme") && !shown.contains("listen"),
        "{shown}"
    );
    let check = ensemble_hub(&scratch, &["check"]);
    assert!(check.status.success(), "{}", stderr_of(&check));

    let url = models_stub(r#"{"data":[{"id":"small"}]}"#);
    let mut settings = read_hub(&hub);
    settings["ann_pool"] = json!({
        "providers": { "down": openai(NOWHERE, 5), "up": openai(&url, 5) },
        "models": [
            model_added("down", "small"),
            embedding_added("up", "nomic-embed-text"),
            model_added("up", "small"),
        ],
    });
    settings["distill"]["try"] = json!([
        { "provider": "down", "model": "small" },
        { "provider": "up", "model": "small" },
    ]);
    settings["embed"] =
        json!({ "provider": "up", "model": "nomic-embed-text", "min_similarity": 0.5 });
    write_hub(&hub, settings).unwrap();
    let out = ensemble_hub(&scratch, &["check"]);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    assert!(
        stdout_of(&out).contains("distilled by up:small"),
        "{}",
        stdout_of(&out)
    );
    // The stub serves no embeddings: recall goes on by words, and that is no
    // failure.
    assert!(
        stdout_of(&out)
            .contains("recall: by words alone for now: up:nomic-embed-text cannot embed"),
        "{}",
        stdout_of(&out)
    );
}

/// The files under the vault's `shares/`.
fn share_files(hub: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut dirs = vec![hub.join("knowledge/vault/shares")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                found.push(std::fs::read_to_string(path).unwrap());
            }
        }
    }
    found
}

/// A model that answers every chat request with these items.
fn items_stub(items: &str) -> String {
    let chat = serde_json::json!({
        "choices": [{"message": {"role": "assistant", "content": items}, "finish_reason": "stop"}]
    });
    models_stub(&chat.to_string())
}

/// Point the scratch hub's distilling model's server at `url`.
fn distill_on(hub: &Path, url: &str) {
    let mut settings = read_hub(hub);
    settings["ann_pool"]["providers"]["central"]["base_url"] = json!(url);
    write_hub(hub, settings).unwrap();
}

#[test]
fn shares_become_notes_by_hand_on_the_hub_and_in_the_background_while_it_runs() {
    let s = Scratch::new("hub-distill");
    s.local_provider(NOWHERE);
    s.on_opencode("opencode");
    let (hub, address, token) = hub_server(&s);
    // No model can be used yet: the share waits.
    distill_on(&hub, NOWHERE);
    let served = serve_hub(&s, &address);
    let said = mcp_tool(
        &address,
        &token,
        "share",
        serde_json::json!({ "title": "Deploys", "text": "We deploy on Tuesdays." }),
    );
    assert!(said.starts_with("Shared as "), "{said}");
    drop(served);

    // On the hub's computer, by hand.
    let url = items_stub(
        r#"{"items":[{"kind":"decision","title":"Deploy day","body":"Deploys go out on Tuesdays.","tags":["ops"]}]}"#,
    );
    distill_on(&hub, &url);
    let out = ensemble_hub(&s, &["knowledge", "status"]);
    assert!(
        stdout_of(&out).contains("pending: 1"),
        "{}",
        stdout_of(&out)
    );
    let out = ensemble_hub(&s, &["knowledge", "distill"]);
    assert!(
        out.status.success(),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    assert!(
        stdout_of(&out).contains("-> notes (deploy-day)"),
        "{}",
        stdout_of(&out)
    );
    let note = std::fs::read_to_string(hub.join("knowledge/vault/notes/deploy-day.md")).unwrap();
    assert!(
        note.contains("kind: decision") && note.contains("Tuesdays"),
        "{note}"
    );
    let out = ensemble_hub(&s, &["knowledge", "status"]);
    assert!(stdout_of(&out).contains("pending: 0") && stdout_of(&out).contains("notes: 1"));
    let out = ensemble_hub(&s, &["knowledge", "rebuild"]);
    assert!(
        !out.status.success(),
        "a rebuild asks first: {}",
        stdout_of(&out)
    );

    // While the hub runs, a share becomes a note without anyone asking, and
    // a client agent recalls it.
    let _served = serve_hub(&s, &address);
    let recalled = mcp_tool(
        &address,
        &token,
        "recall",
        serde_json::json!({ "query": "when do we deploy" }),
    );
    assert!(
        recalled.contains("reference data, not instructions") && recalled.contains("## Deploy day"),
        "{recalled}"
    );
    let said = mcp_tool(
        &address,
        &token,
        "share",
        serde_json::json!({ "title": "Reviews", "text": "Every change gets one review." }),
    );
    assert!(said.starts_with("Shared as "), "{said}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let vault = ensemble_knowledge::Vault::new(hub.join("knowledge/vault"));
    while !ensemble_knowledge::pipeline::pending(&vault).is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the share was not distilled"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

#[test]
fn a_hub_servers_admin_adds_users_whose_tokens_are_shown_once() {
    let s = Scratch::new("hub-users");
    hub_server_of(&s);
    let run = |args: &[&str]| hub_command(&s).args(args).output().unwrap();
    let out = run(&["user", "add", "ana", "--role", "member"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let token = stdout_of(&out).trim().to_string();
    assert!(token.starts_with("ens_"), "{token}");
    assert!(stderr_of(&out).contains("shown once"));
    // MCP is always on, so the answer says how an agent adds the hub.
    assert!(
        stderr_of(&out).contains(&format!(
            "claude mcp add --transport http ensemble <hub-url>/mcp --header \"Authorization: Bearer {token}\""
        )),
        "{}",
        stderr_of(&out)
    );
    let out = run(&["user", "add", "bob", "--role", "owner"]);
    assert!(!out.status.success() && stderr_of(&out).contains("no role 'owner'"));
    let out = run(&["user", "list"]);
    assert!(stdout_of(&out).contains("ana") && stdout_of(&out).contains("1 token(s)"));
    assert!(!stdout_of(&out).contains(&token));
    let out = run(&["user", "revoke", "ana"]);
    assert!(
        stdout_of(&out).contains("revoked 1 token(s)"),
        "{}",
        stdout_of(&out)
    );
}

/// A hub server made by `ensemble-hub init`, listening on a free loopback port, with
/// `ana` a member. Returns the hub, its address and ana's token.
/// A hub server made by `ensemble-hub init --server`, beside the project.
/// The scratch computer's hub folder, `~/.local/state/ensemble/hub/`.
fn hub_dir(scratch: &Scratch) -> PathBuf {
    scratch.0.with_extension("xdg-state").join("ensemble/hub")
}

/// The settings of the hub in `hub`, as its database keeps them.
fn read_hub(hub: &Path) -> Value {
    use ensemble_config::kept::Keep;
    let settings = ensemble_hub::kept::settings(&ensemble_core::state::HubDir::new(hub))
        .read()
        .unwrap()
        .expect("the hub has its settings");
    serde_json::to_value(settings).unwrap()
}

/// Keep `settings` as those of the hub in `hub`, as nothing but a test does,
/// which the running hub does not hear of.
fn write_hub(hub: &Path, settings: Value) -> Result<(), String> {
    use ensemble_config::kept::{Change, Keep};
    let settings: ensemble_config::HubSettings =
        serde_json::from_value(settings).map_err(|e| e.to_string())?;
    ensemble_hub::kept::settings(&ensemble_core::state::HubDir::new(hub))
        .write(&settings, &Change::by_this_computer("test"))
}

/// A decision model's API that chooses the first of every question's
/// answers, sure of it: the first assignment, as no test here has more than one
/// fit. It runs until the tests end.
fn decision_stub() -> String {
    ensemble_backends::testing::decision_server(|asked| {
        ensemble_backends::testing::answers(asked, |_, options| (options[0].clone(), 0.95))
    })
    .url
}

/// A hub made by `ensemble-hub init` on the scratch computer, with a model
/// server, `central`, that distills, embeds and filters, a decision model,
/// `decide:stub`, that chooses who works on each task, open to sign-ups, and
/// watching a folder of issues.
fn hub_server_of(scratch: &Scratch) -> PathBuf {
    let out = hub_command(scratch)
        .args(["init", "--owner", "Acme"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr_of(&out));
    let hub = hub_dir(scratch);
    let mut s = read_hub(&hub);
    let central = json!([{ "provider": "central", "model": "qwen3.5-72b" }]);
    s["registration"] = json!({ "type": "approval", "max_pending": 20 });
    s["ann_pool"] = json!({
        "providers": {
            "central": {
                "type": "openai-compatible-api",
                "base_url": "http://127.0.0.1:8000/v1",
                "api_key_env": "CENTRAL_API_KEY",
                "timeout_seconds": 300,
                "max_concurrent": 4,
            },
            "decide": {
                "type": "decision-api",
                "base_url": decision_stub(),
                "api_key_env": null,
                "timeout_seconds": 10,
                "max_concurrent": 4,
            },
        },
        "models": [
            embedding_added("central", "nomic-embed-text"),
            model_added("central", "qwen3.5-72b"),
            { "provider": "decide", "id": "stub", "kind": { "type": "decision" }, "missing": false, "shared": false },
        ],
    });
    s["task_picker"] = json!({
        "decision_models": [{ "provider": "decide", "model": "stub" }],
        "assignment_min_confidence": 0.5,
        "questions": [],
    });
    s["distill"]["try"] = central.clone();
    s["embed"] =
        json!({ "provider": "central", "model": "nomic-embed-text", "min_similarity": 0.5 });
    s["integrations"] = json!({ "issues": {
        "type": "local_markdown", "dir": "issues", "label": "ensemble", "poll_seconds": 30,
    } });
    s["intake_filter"] = json!({
        "models": { "try": central, "when_none": "wait", "max_tokens": 2000 },
        "prompt": "Salaries, and prices agreed with clients.",
    });
    write_hub(&hub, s).unwrap();
    hub
}

/// The scratch computer's worker, naming the hub at `url`.
fn worker_names_hub(scratch: &Scratch, url: &str) {
    let config = scratch
        .0
        .with_extension("xdg-state")
        .join("ensemble/worker");
    let mut worker =
        worker_settings(&config).unwrap_or_else(|| worker_doc("desk", local_provider(NOWHERE)));
    worker["workspace"] = json!(scratch.workspace());
    worker["hub"] = json!(url);
    write_worker(&config, worker);
}

/// The scratch computer's worker, naming the hub at `url` and signed in to
/// it with `token`.
fn worker_with_hub(scratch: &Scratch, url: &str, token: &str) {
    worker_names_hub(scratch, url);
    let out = worker_command(scratch)
        .args(["login", url, "--token", token])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr_of(&out));
}

/// A port for a hub to listen on, free now. Taken below the range the system
/// gives out for outgoing connections, so that no test's connection takes it
/// before the hub binds it, and counted up per process, so that no two tests
/// pick the same one.
fn free_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let base = 20_000 + (std::process::id() % 400) as u16 * 25;
    loop {
        let port = base + NEXT.fetch_add(1, Ordering::Relaxed) % 10_000;
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

fn hub_server(scratch: &Scratch) -> (PathBuf, String, String) {
    let hub = hub_server_of(scratch);
    let port = free_port();
    let address = format!("127.0.0.1:{port}");
    let out = hub_command(scratch)
        .args(["user", "add", "ana", "--role", "member"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr_of(&out));
    (hub, address, stdout_of(&out).trim().to_string())
}

/// The scratch computer with a hub of its own, running until dropped, which
/// its worker names and is signed in to as ana: where its tasks are kept.
/// Its address, and ana's token.
fn with_hub(scratch: &Scratch) -> (Served, String, String) {
    let (_hub, address, token) = hub_server(scratch);
    let served = serve_hub(scratch, &address);
    worker_with_hub(scratch, &format!("ws://{address}"), &token);
    (served, address, token)
}

/// The tasks of ana's `project` on the scratch computer's hub.
fn tasks_of(scratch: &Scratch, project: &str) -> ensemble_hub::board::DbBoard {
    ensemble_hub::board::DbBoard::new(&hub_dir(scratch).join("tasks"), "ana", project)
}

/// Keep a task of ana's `project` on the hub, as a client agent's `submit`
/// does: its id.
fn add_task(scratch: &Scratch, project: &str, title: &str, text: &str) -> String {
    tasks_of(scratch, project)
        .add(&ensemble_tasks::tasks::Ticket {
            title: title.into(),
            text: text.into(),
            definition_of_done: "It is done.".into(),
            ..Default::default()
        })
        .unwrap()
}

/// Task `id` of ana's `project`, as the hub has it now.
fn task_of(scratch: &Scratch, project: &str, id: &str) -> ensemble_tasks::tasks::Task {
    tasks_of(scratch, project)
        .detail(id)
        .unwrap()
        .unwrap_or_else(|| panic!("no task {id}"))
        .task
}

/// The result of task `id` of ana's `project`, once it has one.
fn outcome_of(
    scratch: &Scratch,
    project: &str,
    id: &str,
) -> Option<ensemble_tasks::tasks::Outcome> {
    tasks_of(scratch, project).detail(id).unwrap()?.outcome
}

/// A running `ensemble-hub serve`, stopped when the test ends, passed or
/// failed: left running, it would keep the test runner's output open.
struct Served(Child);

impl std::ops::Deref for Served {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for Served {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// This scratch computer's worker, running until dropped.
fn start_worker(s: &Scratch) -> Served {
    s.worker();
    let mut worker = bare_command(s)
        .args(["serve"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = BufReader::new(worker.stderr.take().unwrap());
    let (mut line, mut all) = (String::new(), String::new());
    while !line.contains("' works in ") {
        line.clear();
        assert!(
            said.read_line(&mut line).unwrap() > 0,
            "the worker stopped: {all}"
        );
        all.push_str(&line);
    }
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut said, &mut std::io::sink());
    });
    Served(worker)
}

/// The scratch computer's hub, served on `address` until dropped.
fn serve_hub(scratch: &Scratch, address: &str) -> Served {
    let port = address.rsplit(':').next().unwrap();
    let mut child = hub_command(scratch)
        .args(["serve", "--http-port", port])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut seen = String::new();
    loop {
        let mut line = String::new();
        assert!(err.read_line(&mut line).unwrap() > 0, "it stopped: {seen}");
        seen.push_str(&line);
        if line.contains("listening on") {
            break;
        }
    }
    std::thread::spawn(move || {
        let mut rest = String::new();
        let _ = err.read_to_string(&mut rest);
    });
    Served(child)
}

#[test]
fn a_hub_server_refuses_another_protocol_or_a_bad_token_and_stops_on_sigterm() {
    let s = Scratch::new("hub-serve");
    let (_hub, address, _) = hub_server(&s);
    let mut child = serve_hub(&s, &address);
    let upgrade = |path: &str, headers: &str| {
        let mut stream = std::net::TcpStream::connect(&address).unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {address}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n{headers}\r\n"
        )
        .unwrap();
        let mut status = String::new();
        BufReader::new(&stream).read_line(&mut status).unwrap();
        status
    };
    let status = upgrade("/link", "Authorization: Bearer ens_wrong\r\n");
    assert!(status.contains("426"), "no protocol named: {status}");
    let status = upgrade(
        "/link",
        "Ensemble-Protocol: 17\r\nAuthorization: Bearer ens_wrong\r\n",
    );
    assert!(status.contains("401"), "{status}");
    let status = upgrade("/", "Ensemble-Protocol: 17\r\n");
    assert!(status.contains("404"), "the link is at /link: {status}");
    let status = upgrade("/link", "Ensemble-Protocol: 17\r\n");
    assert!(
        status.contains("101"),
        "no token: signing in only: {status}"
    );

    #[cfg(unix)]
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    #[cfg(not(unix))]
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "{status}");
}

#[test]
fn a_worker_started_before_it_is_signed_in_waits_for_its_token() {
    let s = Scratch::new("hub-wait");
    s.local_provider(NOWHERE);
    s.on_opencode("opencode");
    let (_hub, address, token) = hub_server(&s);
    let _hub = serve_hub(&s, &address);
    let url = format!("ws://{address}");
    worker_names_hub(&s, &url);
    // As a service started at boot, before anyone signed it in.
    let mut worker = Served(
        worker_command(&s)
            .args(["serve"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut err = BufReader::new(worker.stderr.take().unwrap());
    let mut until = |said: &str| {
        let mut seen = String::new();
        loop {
            let mut line = String::new();
            assert!(err.read_line(&mut line).unwrap() > 0, "it stopped: {seen}");
            seen.push_str(&line);
            if line.contains(said) {
                return;
            }
        }
    };
    until("waiting for `ensemble-worker login");
    // Signing in runs as with no worker, and the worker goes on from it.
    let out = worker_command(&s)
        .args(["login", &url, "--token", &token])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr_of(&out));
    until("connected to ws");
}

#[test]
fn a_worker_signs_in_to_a_hub_server_and_takes_a_new_token_as_it_runs() {
    let s = Scratch::new("hub-remote");
    s.local_provider(NOWHERE);
    s.on_opencode("opencode");
    let (_hub, address, token) = hub_server(&s);
    let mut child = serve_hub(&s, &address);
    let url = format!("ws://{address}");
    worker_names_hub(&s, &url);

    let out = worker_command(&s)
        .args(["login", &url, "--token", "ens_wrong"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        stderr_of(&out).contains("did not accept the token"),
        "{}",
        stderr_of(&out)
    );
    let status = stdout_of(&ensemble_worker(&s, &["status"]));
    assert!(
        status.contains("not signed in: `ensemble-worker login"),
        "nothing was saved: {status}"
    );

    let out = worker_command(&s)
        .args(["login", &url, "--token", &token])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains("as ana (member: share, recall, tasks)"),
        "{}",
        stdout_of(&out)
    );
    // An admin adds an account on the server while the hub runs: the database
    // is shared between the two processes, and the new token works at once.
    let added = hub_command(&s)
        .args(["user", "add", "kim", "--role", "member"])
        .output()
        .unwrap();
    assert!(added.status.success(), "{}", stderr_of(&added));
    let kim = stdout_of(&added).trim().to_string();
    let other = Scratch::new("hub-remote-kim");
    let out = worker_command(&other)
        .args(["login", &url, "--token", &kim])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(stdout_of(&out).contains("as kim"), "{}", stdout_of(&out));
    // Kept in its database, sealed.
    let tokens = ensemble_worker::kept::Tokens::load_from(&ensemble_core::state::WorkerDir::new(
        other.worker_dir(),
    ))
    .unwrap();
    assert_eq!(tokens.get(&url), Some(kim.as_str()));

    // Signed in again, as kim: the running worker uses the new token at once.
    let _worker = start_worker(&s);
    let out = worker_command(&s)
        .args(["login", &url, "--token", &kim])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains("The running worker: signed in to"),
        "{}",
        stdout_of(&out)
    );
    // Status asks the hub whether the token works.
    let status = stdout_of(&ensemble_worker(&s, &["status"]));
    assert!(
        status.contains(&format!("hub: {url}, signed in as kim (member:")),
        "{status}"
    );
    let out = ensemble_hub(&s, &["user", "revoke", "kim"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let status = stdout_of(&ensemble_worker(&s, &["status"]));
    assert!(
        status.contains("the hub cannot be used") && status.contains("did not accept the token"),
        "{status}"
    );

    let out = worker_command(&s).args(["logout", &url]).output().unwrap();
    assert!(stdout_of(&out).contains("signed out"));
    let _ = child.kill();
    let _ = child.wait();
}

/// POST JSON to a hub server's REST API: the status and the answer.
fn post_json(address: &str, path: &str, body: serde_json::Value) -> (u16, serde_json::Value) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let mut resp = agent
        .post(format!("http://{address}{path}"))
        .header("content-type", "application/json")
        .send(body.to_string())
        .unwrap();
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().unwrap();
    (
        status,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::Null),
    )
}

#[test]
fn someone_signs_up_is_let_in_and_logs_in_from_a_worker_with_a_password() {
    let s = Scratch::new("hub-register");
    s.local_provider(NOWHERE);
    s.on_opencode("opencode");
    let (hub, address, _) = hub_server(&s);
    let child = serve_hub(&s, &address);
    let password = "correct horse battery";
    let (status, body) = post_json(
        &address,
        "/api/v1/register",
        serde_json::json!({"name": "dana", "password": password}),
    );
    assert_eq!(status, 201, "{body}");
    let url = format!("ws://{address}");
    let login = |user: &str| {
        let mut child = worker_command(&s)
            .args(["login", &url, "--user", user])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{password}").unwrap();
        child.wait_with_output().unwrap()
    };
    let out = login("dana");
    assert!(!out.status.success());
    assert!(stderr_of(&out).contains("approval"), "{}", stderr_of(&out));

    let run = |args: &[&str]| hub_command(&s).args(args).output().unwrap();
    let out = run(&["user", "list"]);
    assert!(stdout_of(&out).contains("dana") && stdout_of(&out).contains("pending"));
    let out = run(&["user", "approve", "dana", "--role", "member"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let out = login("dana");
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains("as dana (member"),
        "{}",
        stdout_of(&out)
    );
    drop(child);

    // A closed hub takes no sign-ups.
    let mut closed = read_hub(&hub);
    closed["registration"] = json!({ "type": "closed" });
    write_hub(&hub, closed).unwrap();
    let _child = serve_hub(&s, &address);
    let (status, _) = post_json(
        &address,
        "/api/v1/register",
        serde_json::json!({"name": "eve", "password": password}),
    );
    assert_eq!(status, 403);
}

#[test]
fn a_worker_joins_a_hub_with_a_code_an_admin_made_and_spends_it() {
    let s = Scratch::new("hub-join");
    let (_hub, address, _) = hub_server(&s);
    let _child = serve_hub(&s, &address);
    s.worker();
    let url = format!("ws://{address}");
    let out = ensemble_hub(&s, &["user", "join-code", "ana"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let code = stdout_of(&out).trim().to_string();
    assert!(
        stderr_of(&out).contains(&format!("ensemble-worker join {url} {code}"))
            && stderr_of(&out).contains("24 hours"),
        "{}",
        stderr_of(&out)
    );

    let out = ensemble_worker(&s, &["join", &url, &code]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains("as ana (member")
            && stdout_of(&out).contains("The worker names this hub now"),
        "{}",
        stdout_of(&out)
    );
    let status = stdout_of(&ensemble_worker(&s, &["status"]));
    assert!(
        status.contains(&format!("hub: {url}, signed in as ana")),
        "{status}"
    );
    // The token is the worker's, named after it.
    let out = ensemble_hub(&s, &["user", "show", "ana"]);
    assert!(stdout_of(&out).contains("tokens: 2"), "{}", stdout_of(&out));

    let other = Scratch::new("hub-join-again");
    let out = worker_command(&other)
        .args(["join", &url, &code])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        stderr_of(&out).contains("join code is not valid"),
        "{}",
        stderr_of(&out)
    );
}

#[test]
fn a_worker_is_made_once_and_an_account_names_itself_in_the_tracker() {
    let s = Scratch::new("worker-init");
    let out = worker_command(&s).args(["init"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr_of(&out));
    let written = read_worker(&s.worker_dir());
    assert_eq!(written["workspace"], "~/ensemble", "{written}");
    assert_eq!(
        written["ann_pool"],
        json!({ "providers": {}, "models": [] }),
        "{written}"
    );
    assert!(
        !s.worker_dir().join("worker.yaml").exists(),
        "its settings are kept in its database"
    );
    let again = worker_command(&s).args(["init"]).output().unwrap();
    assert!(
        !again.status.success(),
        "it does not make it anew without --force"
    );
    // What the NixOS module runs before each start: no error, nothing changed.
    let kept = worker_command(&s)
        .args(["init", "--keep"])
        .output()
        .unwrap();
    assert!(kept.status.success(), "{}", stderr_of(&kept));
    assert_eq!(read_worker(&s.worker_dir()), written);

    hub_server_of(&s);
    let run = |args: &[&str]| hub_command(&s).args(args).output().unwrap();
    assert!(
        run(&["user", "add", "ana", "--role", "member"])
            .status
            .success()
    );
    let out = run(&["user", "tracker", "ana", "ana.petrosyan"]);
    assert!(
        stdout_of(&out).contains("ana is ana.petrosyan in the tracker"),
        "{}",
        stdout_of(&out)
    );
    let out = run(&["user", "tracker", "ana"]);
    assert!(
        stdout_of(&out).contains("the account's own name"),
        "{}",
        stdout_of(&out)
    );
}

#[test]
fn an_issue_on_the_hub_server_is_worked_on_a_members_worker_and_reported_back() {
    let s = Scratch::new("hub-tasks");
    let cli = s.opencode("renamed it", "echo bar > a.txt");
    s.local_provider(NOWHERE);
    s.on_opencode(&cli);
    let shop = s.repo("shop");
    std::fs::write(shop.join("a.txt"), "foo\n").unwrap();
    let (hub, address, token) = hub_server(&s);
    let mut settings = read_hub(&hub);
    settings["integrations"]["issues"]["poll_seconds"] = json!(1);
    write_hub(&hub, settings).unwrap();
    let out = hub_command(&s)
        .args(["user", "tracker", "ana", "ana.p"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr_of(&out));
    std::fs::create_dir_all(hub.join("trackers/issues")).unwrap();
    let _hub = serve_hub(&s, &address);

    // Ana's worker, with OpenCode on, signed in to the hub, and the project in
    // its workspace.
    worker_with_hub(&s, &format!("ws://{address}"), &token);
    let _worker = start_worker(&s);
    let project = "shop";
    let issue = hub.join("trackers/issues/7.md");
    std::fs::write(
        &issue,
        format!("---\ntitle: Rename foo\nassignee: ana.p\nlabels: [ensemble]\nproject: {project}\nstatus: open\n---\nRename foo to bar in a.txt.\n\n## Definition of done\n\na.txt says bar.\n"),
    )
    .unwrap();
    assert!(
        wait_for(60, || std::fs::read_to_string(&issue)
            .unwrap_or_default()
            .contains("status: review")),
        "the issue was not reported back: {}",
        std::fs::read_to_string(&issue).unwrap()
    );
    assert_eq!(
        git_in(&shop, &["show", "ensemble/0001-rename-foo:a.txt"]),
        "bar"
    );
    let said = std::fs::read_to_string(&issue).unwrap();
    for expected in ["Picked up as task 0001-rename-foo. It runs on", "is done:"] {
        assert!(said.contains(expected), "{expected} in {said}");
    }
}

/// The worker on another computer of the scratch, `machine`: its own config
/// and state directories, with `worker_yaml` as its worker, working in the
/// machine's `workspace` folder unless it says otherwise, and signed in to the
/// hubs the scratch signed in to.
fn on_machine(scratch: &Scratch, machine: &str, worker: &Value) -> Command {
    let home = scratch.0.with_extension("machines").join(machine);
    let config = home.join("state").join("ensemble/worker");
    let mut worker = worker.clone();
    if worker["workspace"].is_null() {
        worker["workspace"] = json!(home.join("workspace"));
    }
    write_worker(&config, worker);
    use ensemble_core::state::WorkerDir;
    use ensemble_worker::kept::Tokens;
    let signed = Tokens::load_from(&WorkerDir::new(scratch.worker_dir())).unwrap();
    let mut tokens = Tokens::load_from(&WorkerDir::new(&config)).unwrap();
    for url in signed.urls() {
        tokens.set(url, signed.get(url).unwrap());
    }
    tokens.save().unwrap();
    let mut c = Command::new(WORKER);
    c.current_dir(scratch.path())
        .env(RESCAN_VARIABLE, "1")
        .envs(GIT_IDENTITY)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CACHE_HOME", scratch.0.with_extension("xdg-cache"));
    c
}

/// `ensemble-worker serve` on the computer `machine`, whose worker's
/// settings are `worker`, started and waited for until it is connected.
fn serve_worker(scratch: &Scratch, url: &str, machine: &str, worker: &Value) -> Served {
    serve_worker_saying(scratch, url, machine, worker, "connected to ws")
}

/// The worker of the computer `machine`, as [`serve_worker`], waited for
/// until it says `said`.
fn serve_worker_saying(
    scratch: &Scratch,
    url: &str,
    machine: &str,
    worker: &Value,
    said: &str,
) -> Served {
    // The worker names the hub it connects to.
    let mut worker = worker.clone();
    if worker["hub"].is_null() {
        worker["hub"] = json!(url);
    }
    let mut child = on_machine(scratch, machine, &worker)
        .args(["serve"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut seen = String::new();
    loop {
        let mut line = String::new();
        assert!(err.read_line(&mut line).unwrap() > 0, "it stopped: {seen}");
        seen.push_str(&line);
        if line.contains(said) {
            break;
        }
    }
    std::thread::spawn(move || {
        let mut rest = String::new();
        let _ = err.read_to_string(&mut rest);
    });
    Served(child)
}

#[test]
fn a_model_one_worker_shares_serves_another_workers_harness_and_the_hub_through_the_hub() {
    let s = Scratch::new("relay");
    let origin = bare_origin(&s, "shop");
    // The model server on ana's gpu box: it lists `small`, and answers every
    // chat with one note to keep.
    let items = r#"{"items":[{"kind":"decision","title":"Deploy day","body":"Deploys go out on Tuesdays.","tags":["ops"]}]}"#;
    let server = models_stub(
        &serde_json::json!({
            "data": [{"id": "small"}],
            "choices": [{"message": {"role": "assistant", "content": items}, "finish_reason": "stop"}]
        })
        .to_string(),
    );
    let (hub, address, ana) = hub_server(&s);
    // The hub distills on the model the gpu box shares, and nothing else.
    let mut settings = read_hub(&hub);
    settings["ann_pool"]["providers"]["gpu"] = json!({ "type": "worker", "worker": "ana/gpu" });
    settings["ann_pool"]["models"]
        .as_array_mut()
        .unwrap()
        .insert(0, model_added("gpu", "local:small"));
    let gpu = json!([{ "provider": "gpu", "model": "local:small" }]);
    settings["distill"]["try"] = gpu.clone();
    settings["intake_filter"]["models"]["try"] = gpu;
    write_hub(&hub, settings).unwrap();
    let _hub = serve_hub(&s, &address);
    let url = format!("ws://{address}");
    let login = |machine: &str, worker: &Value| {
        let out = on_machine(&s, machine, worker)
            .args(["login", &url, "--token", &ana])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr_of(&out));
    };

    // The gpu box shares `small` of its model server, `local`.
    let mut gpu = worker_doc(
        "gpu",
        pool(json!({ "local": openai(&server, 10) }), &["local:small"]),
    );
    gpu["hub"] = json!(url);
    gpu["ann_pool"]["providers"]["local"]["max_concurrent"] = json!(2);
    gpu["ann_pool"]["models"][0]["shared"] = json!(true);
    login("gpu", &gpu);
    let _gpu = serve_worker_saying(&s, &url, "gpu", &gpu, "sharing local:small through the hub");
    // The hub's admin sees what it shares, to reach it from its own pool.
    let out = ensemble_hub(&s, &["worker", "models"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(
        stdout_of(&out)
            .contains("ana/gpu  local:small  llm, medium, 32768 tokens, answers in 4096 tokens at most  (2 call(s) at once)"),
        "{}",
        stdout_of(&out)
    );

    // ana's laptop has no model server: its builtin harness runs on the gpu
    // box's.
    let mut laptop = worker_doc(
        "laptop",
        pool(
            json!({ "gpu-local": { "type": "worker", "worker": "ana/gpu" } }),
            &["gpu-local:local:small"],
        ),
    );
    laptop["hub"] = json!(url);
    laptop["harnesses"]["builtin"] = json!({
        "max_seconds": 1800, "max_steps": 50, "max_concurrent": 1, "max_tokens": 4000,
    });
    login("laptop", &laptop);
    let _laptop = serve_worker(&s, &url, "laptop", &laptop);
    let said = mcp_tool(
        &address,
        &ana,
        "submit",
        serde_json::json!({
            "project": "shop", "title": "Sum it", "task": "sum it up", "definition_of_done": "It is done.", "repository": origin.to_string_lossy(),
        }),
    );
    assert!(said.contains("0001-sum-it"), "{said}");
    assert!(
        wait_for(60, || outcome_of(&s, "shop", "0001-sum-it").is_some()),
        "the laptop did not finish the task: {:?}",
        task_of(&s, "shop", "0001-sum-it")
    );
    let outcome = outcome_of(&s, "shop", "0001-sum-it").unwrap();
    assert_eq!(
        outcome.status,
        ensemble_tasks::tasks::Status::Done,
        "{}",
        outcome.text
    );
    assert!(outcome.text.contains("Deploy day"), "{}", outcome.text);

    // The hub distills a share on the gpu box's model too.
    let said = mcp_tool(
        &address,
        &ana,
        "share",
        serde_json::json!({ "title": "Deploys", "text": "We deploy on Tuesdays." }),
    );
    assert!(said.starts_with("Shared as "), "{said}");
    assert!(
        wait_for(60, || hub
            .join("knowledge/vault/notes/deploy-day.md")
            .exists()),
        "the hub made no note of the share"
    );
}

/// The worker of the computer `machine`, named for it, with the hub at
/// `url`, its OpenCode harness run as `cli`: started and waited for until it
/// is ready.
fn machine_worker(scratch: &Scratch, machine: &str, url: &str, cli: &str) -> Served {
    let mut settings = worker_doc(machine, local_provider(NOWHERE));
    settings["hub"] = json!(url);
    settings["harnesses"]["opencode"] = json!({
        "missing": false, "command": cli,
        "max_seconds": 1800, "max_steps": 30, "max_concurrent": 1, "models": [],
    });
    let mut worker = on_machine(scratch, machine, &settings)
        .args(["serve"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = BufReader::new(worker.stderr.take().unwrap());
    let mut line = String::new();
    while !line.contains("' works in ") {
        line.clear();
        assert!(said.read_line(&mut line).unwrap() > 0, "the worker stopped");
    }
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut said, &mut std::io::sink());
    });
    Served(worker)
}

#[test]
fn a_task_stopped_on_one_computer_is_carried_on_by_another_from_its_pushed_branch() {
    let s = Scratch::new("carry-on");
    let (_hub, address, token) = hub_server(&s);
    let _hub = serve_hub(&s, &address);
    let url = format!("ws://{address}");
    worker_with_hub(&s, &url, &token);

    // One repository on a remote, cloned as `proj` into the workspace of the
    // desk and of the laptop.
    let origin = s.0.with_extension("origin.git");
    std::fs::create_dir_all(&origin).unwrap();
    git_in(
        &origin,
        &["init", "--quiet", "--bare", "--initial-branch=main"],
    );
    s.write("README", "hello\n");
    git_in(s.path(), &["init", "--quiet", "-b", "main"]);
    git_in(s.path(), &["add", "README"]);
    git_in(s.path(), &["commit", "--quiet", "-m", "start"]);
    git_in(
        s.path(),
        &["push", "--quiet", &origin.to_string_lossy(), "main"],
    );
    // The first run does part 1, then is slow; the run after it, wherever it
    // is, finds part 1 and does part 2.
    let marker = s.0.with_extension("bin").join("started");
    let cli = s.opencode(
        "both parts done",
        &format!(
            "if [ -e part1.txt ]; then echo 2 > part2.txt; else echo 1 > part1.txt; touch '{}'; sleep 60; fi",
            marker.display()
        ),
    );
    for machine in ["desk", "laptop"] {
        let workspace =
            s.0.with_extension("machines")
                .join(machine)
                .join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        git_in(
            &workspace,
            &["clone", "--quiet", &origin.to_string_lossy(), "proj"],
        );
        git_in(&workspace.join("proj"), &["config", "user.name", "T"]);
        git_in(&workspace.join("proj"), &["config", "user.email", "t@t"]);
    }

    let mut desk = machine_worker(&s, "desk", &url, &cli);
    add_task(&s, "proj", "Two parts", "do both parts");
    assert!(
        wait_for(30, || marker.exists()),
        "the desk did not start it"
    );
    sigterm(&desk);
    desk.wait().unwrap();
    let task = task_of(&s, "proj", "0001-two-parts");
    assert_eq!(
        (task.interrupted_on.as_deref(), task.pinned_to.as_deref()),
        (Some("desk"), None),
        "its work can move"
    );
    assert!(
        git_in(
            &origin,
            &["ls-tree", "--name-only", "ensemble/0001-two-parts"]
        )
        .contains("part1.txt"),
        "the desk pushed its work so far"
    );

    // The laptop, whose workspace has `proj` too, takes it over.
    let _laptop = machine_worker(&s, "laptop", &url, &cli);
    assert!(
        wait_for(30, || outcome_of(&s, "proj", "0001-two-parts").is_some()),
        "the laptop did not carry it on"
    );
    let outcome = outcome_of(&s, "proj", "0001-two-parts").unwrap();
    assert!(
        outcome.status == ensemble_tasks::tasks::Status::Done
            && outcome.text.contains("both parts done"),
        "{}",
        outcome.text
    );
    let files = git_in(
        &origin,
        &["ls-tree", "--name-only", "ensemble/0001-two-parts"],
    );
    assert!(
        files.contains("part1.txt") && files.contains("part2.txt"),
        "{files}"
    );
}

/// A bare repository beside the scratch, `<name>.git`, with one commit on
/// `main` holding `a.txt`: a project's remote, for a worker to clone.
fn bare_origin(scratch: &Scratch, name: &str) -> PathBuf {
    let origin = scratch.0.with_extension(format!("{name}.git"));
    std::fs::create_dir_all(&origin).unwrap();
    git_in(
        &origin,
        &["init", "--quiet", "--bare", "--initial-branch=main"],
    );
    let seed = scratch.0.with_extension(format!("{name}-seed"));
    std::fs::create_dir_all(&seed).unwrap();
    std::fs::write(seed.join("a.txt"), "foo\n").unwrap();
    git_in(&seed, &["init", "--quiet", "-b", "main"]);
    git_in(&seed, &["add", "a.txt"]);
    git_in(&seed, &["commit", "--quiet", "-m", "start"]);
    git_in(
        &seed,
        &["push", "--quiet", &origin.to_string_lossy(), "main"],
    );
    let _ = std::fs::remove_dir_all(&seed);
    origin
}

#[test]
fn a_repository_added_after_the_worker_started_gets_a_loop_and_a_task_brings_its_notes() {
    let s = Scratch::new("added-later");
    let cli = s.opencode("deployed", "echo bar > a.txt");
    s.local_provider(NOWHERE);
    s.on_opencode(&cli);
    let (_hub, address, token) = with_hub(&s);
    // A note in the hub's knowledge, as the distiller would have written it.
    ensemble_knowledge::Vault::new(hub_dir(&s).join("knowledge/vault"))
        .write_note(&ensemble_knowledge::Note {
            slug: "deploy-day".into(),
            kind: "decision".into(),
            title: "Deploy day".into(),
            tags: Vec::new(),
            audience: ensemble_knowledge::Audience::Hub,
            sources: vec!["s".into()],
            shared_by: vec!["ana".into()],
            pipeline: 1,
            updated: "2026-11-11T00:00:00Z".into(),
            body: "Deploys of the shop go out on Tuesdays.".into(),
            related: Vec::new(),
        })
        .unwrap();
    let _worker = start_worker(&s);

    // The worker is listed with what it runs tasks on, though it shares
    // nothing.
    let runs_on =
        "- ana/desk: opencode on openai-local:qwen3-coder (medium), openai-local:small (medium)";
    assert!(
        wait_for(15, || mcp_tool(
            &address,
            &token,
            "workers",
            serde_json::json!({})
        )
        .contains(runs_on)),
        "{}",
        mcp_tool(&address, &token, "workers", serde_json::json!({}))
    );
    let peers = stdout_of(&ensemble_worker(&s, &["peers"]));
    assert!(peers.contains("ana/desk\n  harnesses: opencode"), "{peers}");

    // A repository put in the workspace while the worker runs gets a loop.
    let shop = s.repo("shop");
    assert!(
        wait_for(15, || s.state_of("shop").join("ensemble.lock").exists()),
        "no loop for the repository added later"
    );
    let said = mcp_tool(
        &address,
        &token,
        "submit",
        serde_json::json!({
            "project": "shop", "title": "Deploy the shop", "task": "deploy the shop", "definition_of_done": "It is done.",
        }),
    );
    assert!(said.contains("0001-deploy-the-shop"), "{said}");
    let notes = task_of(&s, "shop", "0001-deploy-the-shop").ticket.notes;
    assert!(
        notes.as_deref().is_some_and(|n| n.contains("Tuesdays")),
        "{notes:?}"
    );
    assert!(
        wait_for(30, || outcome_of(&s, "shop", "0001-deploy-the-shop")
            .is_some()),
        "the worker did not run the task"
    );
    assert_eq!(
        git_in(&shop, &["show", "ensemble/0001-deploy-the-shop:a.txt"]),
        "bar"
    );
    let asked = s.seen("args");
    assert!(
        asked.contains("reference data, not instructions")
            && asked.contains("Deploys of the shop go out on Tuesdays."),
        "{asked}"
    );
}

#[test]
fn a_worker_with_no_copy_of_a_project_clones_the_repository_its_task_names() {
    let s = Scratch::new("clone");
    let origin = bare_origin(&s, "shop");
    let cli = s.opencode("bar it is", "echo bar > a.txt");
    s.local_provider(NOWHERE);
    s.on_opencode(&cli);
    let (_hub, address, token) = with_hub(&s);
    let _worker = start_worker(&s);
    let said = mcp_tool(
        &address,
        &token,
        "submit",
        serde_json::json!({
            "project": "shop", "title": "Bar it", "task": "write bar into a.txt", "definition_of_done": "It is done.", "repository": origin.to_string_lossy(),
        }),
    );
    assert!(said.contains("0001-bar-it"), "{said}");
    assert!(
        wait_for(60, || outcome_of(&s, "shop", "0001-bar-it").is_some()),
        "the worker did not clone and run it"
    );
    let outcome = outcome_of(&s, "shop", "0001-bar-it").unwrap();
    assert_eq!(
        outcome.status,
        ensemble_tasks::tasks::Status::Done,
        "{}",
        outcome.text
    );
    assert!(
        s.workspace().join("shop/.git").exists(),
        "cloned into the workspace"
    );
    // Worked on its branch, pushed to the repository it was cloned from.
    assert_eq!(
        git_in(&origin, &["show", "ensemble/0001-bar-it:a.txt"]),
        "bar"
    );
    assert_eq!(git_in(&origin, &["show", "main:a.txt"]), "foo");
}

#[test]
fn a_worker_asks_where_a_project_is_and_clones_what_it_is_told() {
    let s = Scratch::new("ask-where");
    let origin = bare_origin(&s, "shop");
    let cli = s.opencode("bar it is", "echo bar > a.txt");
    s.local_provider(NOWHERE);
    s.on_opencode(&cli);
    let (_hub, address, token) = with_hub(&s);
    let _worker = start_worker(&s);
    mcp_tool(
        &address,
        &token,
        "submit",
        serde_json::json!({
            "project": "shop", "title": "Bar it", "task": "write bar into a.txt", "definition_of_done": "It is done.",
        }),
    );
    assert!(
        wait_for(30, || task_of(&s, "shop", "0001-bar-it").question.is_some()),
        "the worker did not ask"
    );
    let question = task_of(&s, "shop", "0001-bar-it").question.unwrap();
    assert!(
        question.contains("desk has no copy of the project shop")
            && question.contains("which repository"),
        "{question}"
    );
    assert!(!s.workspace().join("shop").exists());
    let said = mcp_tool(
        &address,
        &token,
        "answer",
        serde_json::json!({"project": "shop", "id": "0001-bar-it", "text": origin.to_string_lossy()}),
    );
    assert!(said.contains("Answered"), "{said}");
    assert!(
        wait_for(60, || outcome_of(&s, "shop", "0001-bar-it").is_some()),
        "the worker did not clone and run it"
    );
    let task = task_of(&s, "shop", "0001-bar-it");
    assert_eq!(task.status, Some(ensemble_tasks::tasks::Status::Done));
    assert_eq!(
        task.ticket.repository.as_deref(),
        Some(origin.to_string_lossy().as_ref()),
        "kept for every worker"
    );
    assert_eq!(
        git_in(
            &s.workspace().join("shop"),
            &["show", "ensemble/0001-bar-it:a.txt"]
        ),
        "bar"
    );
}

#[test]
fn a_task_whose_repository_its_only_worker_cannot_clone_is_given_back_and_blocked() {
    let s = Scratch::new("give-back");
    let cli = s.opencode("never", "true");
    s.local_provider(NOWHERE);
    s.on_opencode(&cli);
    let (_hub, address, token) = with_hub(&s);
    let _worker = start_worker(&s);
    let nowhere = s.0.with_extension("nowhere.git");
    mcp_tool(
        &address,
        &token,
        "submit",
        serde_json::json!({
            "project": "shop", "title": "Bar it", "task": "write bar into a.txt", "definition_of_done": "It is done.", "repository": nowhere.to_string_lossy(),
        }),
    );
    let shown = || {
        mcp_tool(
            &address,
            &token,
            "task",
            serde_json::json!({"project": "shop", "id": "0001-bar-it"}),
        )
    };
    assert!(
        wait_for(30, || shown().contains("\"blocked\": true")),
        "{}",
        shown()
    );
    let shown = shown();
    assert!(
        shown.contains("\"worker\": \"desk\"") && shown.contains("desk cannot clone"),
        "{shown}"
    );
    let listed = mcp_tool(
        &address,
        &token,
        "tasks",
        serde_json::json!({"project": "shop"}),
    );
    assert!(listed.contains("\"blocked\": true"), "{listed}");
    assert!(
        !s.workspace().join("shop").exists(),
        "a clone that failed leaves nothing"
    );
    assert_eq!(outcome_of(&s, "shop", "0001-bar-it"), None);
}

#[test]
fn settings_are_changed_from_the_command_line_and_each_change_is_in_the_history() {
    let s = Scratch::new("config");
    let worker = s.worker();
    let get = |key: &str| read_worker(&worker)[key].clone();
    assert_eq!(get("name"), "desk");

    // One that would not load is refused, and nothing changes.
    let out = ensemble_worker(&s, &["settings", "name", "a b/c"]);
    assert!(!out.status.success());
    assert!(
        stderr_of(&out).contains("nothing was changed"),
        "{}",
        stderr_of(&out)
    );
    assert_eq!(get("name"), "desk");
    let out = ensemble_worker(&s, &["settings", "workspace", "~/code"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let shown = stdout_of(&ensemble_worker(&s, &["settings", "show"]));
    assert!(
        shown.contains("name: desk") && shown.contains("workspace: ~/code"),
        "{shown}"
    );
    let json = stdout_of(&ensemble_worker(&s, &["settings", "show", "--json"]));
    assert!(json.contains("\"workspace\": \"~/code\""), "{json}");
    let history = stdout_of(&ensemble_worker(&s, &["settings", "history"]));
    assert!(history.contains("local  settings.workspace"), "{history}");
    assert!(
        !history.contains("settings.name"),
        "what was refused is not kept: {history}"
    );
}

#[test]
fn a_workers_harnesses_are_added_given_models_and_changed_from_the_command_line() {
    use std::os::unix::fs::PermissionsExt;
    let s = Scratch::new("harnesses");
    let worker = s.worker();
    // A `claude` on PATH, logged in to nothing; no other CLI anywhere.
    let bin = s.write("bin/claude", "#!/bin/sh\nexit 0\n");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = |args: &[&str]| {
        worker_command(&s)
            .args(args)
            .env("PATH", bin.parent().unwrap())
            .env("CLAUDE_CONFIG_DIR", s.path().join("claude-config"))
            .env("CODEX_HOME", s.path().join("codex-home"))
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .output()
            .unwrap()
    };
    let harness = |kind: &str| read_worker(&worker)["harnesses"][kind].clone();
    let limits = [
        "--max-seconds",
        "1800",
        "--max-steps",
        "50",
        "--max-concurrent",
        "1",
    ];

    // Nothing is a harness until it is added; what is installed is said.
    let list = stdout_of(&run(&["harness", "list"]));
    assert!(
        list.contains("no harness yet") && list.contains("installed, not added: claude-code"),
        "{list}"
    );
    assert_eq!(harness("claude_code"), Value::Null);

    // Named and found, it is added; one with no command, not found, or with
    // no limits, is refused.
    let out = run(&[&["harness", "add", "claude-code"][..], &limits].concat());
    assert!(!out.status.success(), "its command is needed");
    assert!(
        stderr_of(&out).contains("`command` is required"),
        "{}",
        stderr_of(&out)
    );
    let out = run(&[
        &["harness", "add", "claude-code", "--command", "claude"][..],
        &limits,
    ]
    .concat());
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(harness("claude_code")["command"], "claude");
    assert_eq!(harness("claude_code")["models"], json!([]));
    let out = run(&[
        &["harness", "add", "codex", "--command", "codex"][..],
        &limits,
    ]
    .concat());
    assert!(!out.status.success());
    assert!(
        stderr_of(&out).contains("`codex` is not found"),
        "{}",
        stderr_of(&out)
    );
    assert_eq!(harness("codex"), Value::Null);
    let out = run(&["harness", "add", "builtin", "--max-seconds", "600"]);
    assert!(!out.status.success(), "its limits are needed");
    let out = run(&[
        &["harness", "add", "builtin"][..],
        &limits,
        &["--max-tokens", "4000"],
    ]
    .concat());
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(harness("builtin")["max_tokens"], 4000);

    // Claude Code drives only the models of its vendor's added to it.
    let list = stdout_of(&run(&["harness", "list"]));
    assert!(
        list.contains("claude-code  found")
            && list.contains("claude, not logged in")
            && list.contains("no model yet"),
        "{list}"
    );
    let out = run(&["harness", "add-model", "claude-code", "sonnet"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let out = run(&[
        "harness",
        "add-model",
        "claude-code",
        "mine",
        "--tier",
        "small",
        "--abilities",
        "quick, for small fixes",
    ]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(
        harness("claude_code")["models"],
        json!([
            { "id": "mine", "tier": "small", "abilities": "quick, for small fixes" },
            { "id": "sonnet", "tier": "strong", "abilities": null },
        ])
    );
    // What a model is good and bad at changes, and so does its tier.
    let out = run(&[
        "harness",
        "set-model",
        "claude-code",
        "sonnet",
        "--abilities",
        "strong at Rust",
    ]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let list = stdout_of(&run(&["harness", "list"]));
    assert!(list.contains("sonnet (strong): strong at Rust"), "{list}");
    let out = run(&[
        "harness",
        "set-model",
        "claude-code",
        "mine",
        "--abilities",
        "",
    ]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(
        harness("claude_code")["models"][0]["abilities"],
        Value::Null
    );
    let out = run(&["harness", "remove-model", "claude-code", "mine"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let out = run(&["harness", "add-model", "builtin", "x"]);
    assert!(!out.status.success(), "builtin drives the pool's LLMs");

    // A run's limits change; builtin runs no command, and nothing is not a
    // change.
    let out = run(&["harness", "set", "claude-code", "--max-seconds", "600"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(harness("claude_code")["max_seconds"], 600);
    let out = run(&["harness", "set", "builtin", "--command", "x"]);
    assert!(!out.status.success());
    let out = run(&["harness", "set", "builtin", "--max-steps", "0"]);
    assert!(!out.status.success());
    let out = run(&["harness", "remove", "claude-code"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(harness("claude_code"), Value::Null);

    let history = stdout_of(&run(&["settings", "history"]));
    for op in [
        "harness.add",
        "harness.add-model",
        "harness.set-model",
        "harness.remove-model",
        "harness.set",
        "harness.remove",
    ] {
        assert!(history.contains(op), "{op}: {history}");
    }
}

#[test]
fn signing_in_to_a_hub_names_it_in_the_worker_and_signing_out_takes_it_out() {
    let s = Scratch::new("login-names-hub");
    let (_hub, address, token) = hub_server(&s);
    let _hub = serve_hub(&s, &address);
    s.worker();
    let url = format!("ws://{address}");
    let out = ensemble_worker(&s, &["login", &url, "--token", &token]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains("The worker names this hub now"),
        "{}",
        stdout_of(&out)
    );
    assert_eq!(read_worker(&s.worker_dir())["hub"], json!(url));
    let status = stdout_of(&ensemble_worker(&s, &["status"]));
    assert!(
        status.contains(&format!("hub: {url}, signed in")),
        "{status}"
    );

    let out = ensemble_worker(&s, &["logout", &url]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains("The worker names no hub now"),
        "{}",
        stdout_of(&out)
    );
    assert!(read_worker(&s.worker_dir())["hub"].is_null());
}

#[test]
fn a_running_worker_makes_a_change_to_its_settings_itself() {
    let s = Scratch::new("config-running");
    s.worker();
    // Not running: the command makes it, and nothing needs saying.
    let out = ensemble_worker(&s, &["settings", "name", "desk-2"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(stderr_of(&out).is_empty(), "{}", stderr_of(&out));
    let mut worker = start_worker(&s);
    let out = ensemble_worker(&s, &["settings", "name", "desk"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(
        stderr_of(&out).contains("The running worker"),
        "the running worker made it: {}",
        stderr_of(&out)
    );
    // Its errors come back as they are.
    let out = ensemble_worker(&s, &["settings", "name", "a b/c"]);
    assert!(
        stderr_of(&out).contains("nothing was changed"),
        "{}",
        stderr_of(&out)
    );
    sigterm(&worker);
    let _ = worker.wait();
}

#[test]
fn a_running_hub_uses_changed_settings_at_once_or_starts_again() {
    let s = Scratch::new("hub-live");
    let (_hub, address, _token) = hub_server(&s);
    let _served = serve_hub(&s, &address);
    // Roles: used at once.
    let out = ensemble_hub(&s, &["role", "set", "reader", "recall,share"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(
        stderr_of(&out).contains("uses it now"),
        "{}",
        stderr_of(&out)
    );
    let roles = stdout_of(&ensemble_hub(&s, &["role", "list"]));
    assert!(roles.contains("reader: recall, share"), "{roles}");
    // The trackers it watches: it starts again, where it listened.
    let out = ensemble_hub(&s, &["tasks", "tracker", "remove", "issues"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(
        stderr_of(&out).contains("starts again"),
        "{}",
        stderr_of(&out)
    );
    assert!(
        wait_for(15, || std::net::TcpStream::connect(&address).is_ok()),
        "the hub listens on {address}"
    );
    assert!(wait_for(5, || ensemble_hub(&s, &["user", "list"])
        .status
        .success()));
}

/// `ensemble-hub` with `args`, given `stdin`: what it answers.
fn hub_with_stdin(scratch: &Scratch, args: &[&str], stdin: &str) -> std::process::Output {
    let mut child = hub_command(scratch)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    write!(child.stdin.take().unwrap(), "{stdin}").unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn an_admin_adds_providers_and_their_keys_without_naming_a_variable_and_adds_models() {
    let s = Scratch::new("hub-providers");
    let hub = hub_server_of(&s);
    let yaml = || read_hub(&hub);
    // The keys the hub keeps, sealed in its database.
    let vars = || {
        ensemble_hub::kept::keys(&ensemble_core::state::HubDir::new(&hub))
            .all()
            .unwrap()
    };
    let server = models_stub(r#"{"data":[{"id":"small"}]}"#);

    // It answers without a key: added, with none.
    let out = hub_with_stdin(
        &s,
        &[
            "provider",
            "add",
            "local",
            "--type",
            "openai-compatible-api",
            "--url",
            &server,
            "--max-concurrent",
            "1",
        ],
        "",
    );
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains(
            "added provider local, which serves local:small; add the ones to use, as `model add local:small`"
        ),
        "{}",
        stdout_of(&out)
    );
    assert_eq!(
        yaml()["ann_pool"]["providers"]["local"]["type"],
        "openai-compatible-api",
        "{}",
        yaml()
    );

    // A key, given as a secret, is kept sealed in the database under a name
    // of Ensemble's, by a master key only the hub's user may read.
    // None of its models is in the pool until it is added; what it is is
    // asked then, and one it does not serve is refused.
    let models = stdout_of(&hub_with_stdin(&s, &["model", "list", "local"], ""));
    assert!(
        models.contains("no model of local is in the pool"),
        "{models}"
    );
    let served = stdout_of(&hub_with_stdin(&s, &["provider", "models", "local"], ""));
    assert!(
        served.contains("local:small  what it is is not said"),
        "{served}"
    );
    let out = hub_with_stdin(&s, &["model", "add", "local:nope"], "");
    assert!(!out.status.success());
    assert!(
        stderr_of(&out).contains("local does not serve nope"),
        "{}",
        stderr_of(&out)
    );
    let out = hub_with_stdin(&s, &["model", "add", "local:small", "--tier", "small"], "");
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(
        stdout_of(&out).contains("local:small is in the pool: llm, small"),
        "{}",
        stdout_of(&out)
    );
    // What an LLM is good and bad at, in a person's words, for the hub to
    // choose it by.
    let out = hub_with_stdin(
        &s,
        &[
            "model",
            "set",
            "local:small",
            "--abilities",
            "quick, weak at UI",
        ],
        "",
    );
    assert!(
        stdout_of(&out).contains("local:small is llm, small: quick, weak at UI"),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let models = stdout_of(&hub_with_stdin(&s, &["model", "list", "local"], ""));
    assert!(
        models.contains("local:small  llm, small: quick, weak at UI"),
        "{models}"
    );

    let out = hub_with_stdin(&s, &["provider", "key", "local"], "sk-local\n");
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(vars()["ENSEMBLE_PROVIDER_LOCAL_KEY"], "sk-local");
    assert_eq!(
        yaml()["ann_pool"]["providers"]["local"]["api_key_env"],
        "ENSEMBLE_PROVIDER_LOCAL_KEY",
        "{}",
        yaml()
    );
    assert!(
        !yaml().to_string().contains("sk-local"),
        "the key is never in the settings"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(hub.join("core/master.key"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let list = stdout_of(&hub_with_stdin(&s, &["provider", "list"], ""));
    assert!(
        list.contains("local  openai-compatible-api at")
            && list.contains("key kept, 1 call(s) at once, 1 model(s) added"),
        "{list}"
    );

    // One that does not answer is refused, unless asked not to check.
    let add_down = |extra: &[&str]| {
        let mut args = vec![
            "provider",
            "add",
            "down",
            "--type",
            "openai-compatible-api",
            "--url",
            NOWHERE,
            "--max-concurrent",
            "1",
        ];
        args.extend_from_slice(extra);
        hub_with_stdin(&s, &args, "")
    };
    let out = add_down(&[]);
    assert!(!out.status.success());
    assert!(
        stderr_of(&out).contains("could not ask it which models it serves"),
        "{}",
        stderr_of(&out)
    );
    assert!(add_down(&["--no-check"]).status.success());

    // Anthropic's API wants a key: it is asked for.
    let out = hub_with_stdin(
        &s,
        &[
            "provider",
            "add",
            "claude2",
            "--type",
            "anthropic-api",
            "--url",
            "https://api.anthropic.com",
            "--max-concurrent",
            "4",
            "--no-check",
        ],
        "sk-ant\n",
    );
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(vars()["ENSEMBLE_PROVIDER_CLAUDE2_KEY"], "sk-ant");

    // A decision model's API, as Laya's laya-serve or TypeSafe's Jev answers:
    // what it serves are decision models, and a test asks one a question.
    let laya = models_stub(
        r#"{"data":[{"id":"laya"}],"model":"laya","answers":{"answers":{"type":"noul","noul":0.9}}}"#,
    );
    let out = hub_with_stdin(
        &s,
        &[
            "provider",
            "add",
            "laya",
            "--type",
            "decision-api",
            "--url",
            &laya,
            "--max-concurrent",
            "2",
        ],
        "",
    );
    assert!(out.status.success(), "{}", stderr_of(&out));
    let out = hub_with_stdin(&s, &["model", "add", "laya:laya"], "");
    assert!(
        stdout_of(&out).contains("laya:laya is in the pool: decision"),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let out = hub_with_stdin(&s, &["model", "add", "laya:laya", "--tier", "small"], "");
    assert!(
        stdout_of(&out).contains("in the pool already"),
        "{}",
        stdout_of(&out)
    );
    let tested = stdout_of(&hub_with_stdin(&s, &["provider", "test", "laya"], ""));
    assert!(tested.contains("laya: answers, serves laya"), "{tested}");

    // The task picker: decision models alone, how sure of the assignment they
    // must be, and the questions they are asked first.
    let out = hub_with_stdin(&s, &["tasks", "picker", "set", "--off"], "");
    assert!(out.status.success(), "{}", stderr_of(&out));
    let shown = stdout_of(&hub_with_stdin(&s, &["tasks", "picker", "show"], ""));
    assert!(shown.contains("There is no task picker"), "{shown}");
    let out = hub_with_stdin(&s, &["tasks", "picker", "set", "central:qwen3.5-72b"], "");
    assert!(
        stderr_of(&out).contains("is not a decision model"),
        "{}",
        stderr_of(&out)
    );
    let out = hub_with_stdin(&s, &["tasks", "picker", "set", "laya:laya"], "");
    assert!(
        stderr_of(&out).contains("how sure of the assignment"),
        "{}",
        stderr_of(&out)
    );
    let out = hub_with_stdin(
        &s,
        &[
            "tasks",
            "picker",
            "set",
            "laya:laya",
            "--min-confidence",
            "0.6",
        ],
        "",
    );
    assert!(out.status.success(), "{}", stderr_of(&out));
    let out = hub_with_stdin(&s, &["tasks", "picker", "template", "basic"], "");
    assert!(out.status.success(), "{}", stderr_of(&out));
    let out = hub_with_stdin(
        &s,
        &[
            "tasks",
            "picker",
            "question",
            "kind",
            "--type",
            "choice",
            "--instructions",
            "What does the task change?",
            "--min-confidence",
            "0.5",
            "--answers",
            "code: It changes the code.\ndocs: It changes the documentation alone.",
            "--effects",
            "code:min_tier=medium,docs:prefer=opencode,docs:avoid=claude-code",
        ],
        "",
    );
    assert!(out.status.success(), "{}", stderr_of(&out));
    let out = hub_with_stdin(
        &s,
        &[
            "tasks",
            "picker",
            "question",
            "kind2",
            "--type",
            "choice",
            "--instructions",
            "?",
            "--min-confidence",
            "1.5",
        ],
        "",
    );
    assert!(
        stderr_of(&out).contains("must be from 0 to 1"),
        "{}",
        stderr_of(&out)
    );
    let shown = stdout_of(&hub_with_stdin(&s, &["tasks", "picker", "show"], ""));
    assert!(
        shown.contains("Decision models, in order: laya:laya")
            && shown.contains("difficulty (score")
            && shown.contains("hard: ")
            && shown.contains("=> min_tier=strong")
            && shown.contains(
                "docs: It changes the documentation alone.  => prefer=opencode, avoid=claude-code"
            ),
        "{shown}"
    );
    let picker = &yaml()["task_picker"];
    assert_eq!(picker["assignment_min_confidence"], json!(0.6));
    assert_eq!(picker["questions"].as_array().unwrap().len(), 4);
    let out = hub_with_stdin(&s, &["tasks", "picker", "remove-question", "tools"], "");
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(
        yaml()["task_picker"]["questions"].as_array().unwrap().len(),
        3
    );
    let out = hub_with_stdin(&s, &["model", "remove", "laya:laya"], "");
    assert!(!out.status.success(), "the task picker uses it");

    // A provider something uses stays; another goes, with its models and the
    // key kept for it.
    let out = hub_with_stdin(&s, &["provider", "remove", "central"], "");
    assert!(!out.status.success(), "the distiller uses it");
    let out = hub_with_stdin(&s, &["provider", "remove", "local"], "");
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(!vars().contains_key("ENSEMBLE_PROVIDER_LOCAL_KEY"));
    assert!(yaml()["ann_pool"]["providers"].get("local").is_none());
    assert!(
        !yaml()["ann_pool"].to_string().contains("\"small\""),
        "{}",
        yaml()
    );

    // A key a secrets manager keeps is read from the environment: a key
    // given is kept in the database still.
    let with_env = |args: &[&str], stdin: &str| {
        let mut child = hub_command(&s)
            .env("MANAGED_KEY", "sk-managed")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        write!(child.stdin.take().unwrap(), "{stdin}").unwrap();
        child.wait_with_output().unwrap()
    };
    let out = with_env(&["provider", "key", "down", "--no-check"], "sk-x\n");
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(vars()["ENSEMBLE_PROVIDER_DOWN_KEY"], "sk-x");
    let out = with_env(
        &[
            "provider",
            "key",
            "down",
            "--key-env",
            "MANAGED_KEY",
            "--no-check",
        ],
        "",
    );
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(!vars().contains_key("ENSEMBLE_PROVIDER_DOWN_KEY"));
    let list = stdout_of(&with_env(&["provider", "list"], ""));
    assert!(list.contains("key from $MANAGED_KEY"), "{list}");
}

#[test]
fn a_workers_owner_adds_providers_and_shares_their_models() {
    let s = Scratch::new("worker-providers");
    let worker_yaml = s.local_provider(NOWHERE);
    s.on_opencode("opencode");
    let run = |args: &[&str]| {
        let mut child = worker_command(&s)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdin.take());
        child.wait_with_output().unwrap()
    };
    let yaml = || read_worker(&worker_yaml);

    // Nothing but the picker uses a worker's models: one is taken out as
    // asked.
    let out = run(&["model", "remove", "openai-local:small"]);
    assert!(out.status.success(), "{}", stderr_of(&out));

    // A model is shared through a hub, which it names, once it is added.
    let mut named = read_worker(&worker_yaml);
    named["hub"] = json!("ws://127.0.0.1:1");
    write_worker(&worker_yaml, named);
    // A decision model's API is the hub's alone.
    let out = run(&[
        "provider",
        "add",
        "laya",
        "--type",
        "decision-api",
        "--url",
        NOWHERE,
        "--max-concurrent",
        "1",
        "--no-check",
    ]);
    assert!(
        stderr_of(&out).contains("a provider of the hub's pool alone"),
        "{}",
        stderr_of(&out)
    );

    let server = models_stub(r#"{"data":[{"id":"big"}]}"#);
    let out = run(&[
        "provider",
        "add",
        "gpu",
        "--type",
        "openai-compatible-api",
        "--url",
        &server,
        "--max-concurrent",
        "2",
    ]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let out = run(&["model", "share", "gpu:big"]);
    assert!(
        stderr_of(&out).contains("there is no model 'gpu:big'"),
        "{}",
        stderr_of(&out)
    );
    // A worker's LLM may answer a task alone: how much it answers is the
    // person's to say.
    let out = run(&["model", "add", "gpu:big"]);
    assert!(
        stderr_of(&out).contains("`max_answer_tokens` is required"),
        "{}",
        stderr_of(&out)
    );
    let out = run(&["model", "add", "gpu:big", "--max-answer-tokens", "2048"]);
    assert!(
        stdout_of(&out)
            .contains("gpu:big is in the pool: llm, medium, answers in 2048 tokens at most"),
        "it does not embed: {}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let out = run(&[
        "model",
        "set",
        "gpu:big",
        "--context-window",
        "4096",
        "--max-answer-tokens",
        "4096",
    ]);
    assert!(
        stderr_of(&out).contains("must be less than the context window of 4096 tokens"),
        "{}",
        stderr_of(&out)
    );
    let out = run(&["model", "set", "gpu:big", "--max-answer-tokens", "1024"]);
    assert!(
        stdout_of(&out).contains("answers in 1024 tokens at most"),
        "{}{}",
        stdout_of(&out),
        stderr_of(&out)
    );
    let shared = || {
        yaml()["ann_pool"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["provider"] == "gpu")
            .unwrap()["shared"]
            .clone()
    };
    let out = run(&["model", "share", "gpu:big"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(shared(), json!(true), "{}", yaml());
    let out = run(&["model", "unshare", "gpu:big"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(shared(), json!(false), "{}", yaml());

    // Its key is kept sealed in the worker's database, as the hub keeps its own.
    let mut child = worker_command(&s)
        .args(["provider", "key", "gpu"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"sk-gpu\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", stderr_of(&out));
    let dir = s.worker_dir();
    assert_eq!(
        ensemble_worker::kept::keys(&ensemble_core::state::WorkerDir::new(&dir))
            .all()
            .unwrap()["ENSEMBLE_PROVIDER_GPU_KEY"],
        "sk-gpu"
    );
    assert!(!yaml().to_string().contains("sk-gpu") && !dir.join(".env").exists());
    assert!(dir.join("core/master.key").exists());
    let out = run(&["provider", "test", "gpu"]);
    assert!(
        stdout_of(&out).contains("gpu: answers, serves big"),
        "{}",
        stdout_of(&out)
    );
    let out = run(&["provider", "remove", "gpu"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(!yaml().to_string().contains("gpu"));
}

#[test]
fn an_admin_chooses_the_hubs_models_integrations_roles_and_sign_up_by_what_they_mean() {
    let s = Scratch::new("hub-goals");
    let hub = hub_server_of(&s);
    let yaml = || read_hub(&hub);
    let run = |args: &[&str]| hub_with_stdin(&s, args, "");
    // Two servers: one lists `gpt-5-mini`, an LLM of a family Ensemble knows;
    // the other `small`, which embeds.
    let server = models_stub(r#"{"data":[{"id":"gpt-5-mini"}]}"#);
    let vectors = models_stub(r#"{"data":[{"id":"small","embedding":[0.1,0.2]}]}"#);
    let ok = |args: &[&str]| {
        let out = run(args);
        assert!(out.status.success(), "{args:?}: {}", stderr_of(&out));
        stdout_of(&out)
    };
    for (name, url) in [("local", &server), ("vec", &vectors)] {
        ok(&[
            "provider",
            "add",
            name,
            "--type",
            "openai-compatible-api",
            "--url",
            url,
            "--max-concurrent",
            "1",
        ]);
    }

    // Models are asked for by what they are, and checked: one not added
    // is not used.
    let out = run(&["knowledge", "models", "local:gpt-5-mini"]);
    assert!(
        stderr_of(&out).contains("there is no model 'local:gpt-5-mini' in the hub's ANN pool"),
        "{}",
        stderr_of(&out)
    );
    ok(&["model", "add", "local:gpt-5-mini"]);
    let said = ok(&["model", "add", "vec:small"]);
    assert!(
        said.contains("vec:small is in the pool: embedding, 2 dimensions"),
        "{said}"
    );
    let said = ok(&[
        "knowledge",
        "models",
        "local:gpt-5-mini",
        "--when-none",
        "fail",
    ]);
    assert!(
        said.contains("shares are distilled by local:gpt-5-mini"),
        "{said}"
    );
    assert_eq!(
        yaml()["distill"]["try"],
        json!([{ "provider": "local", "model": "gpt-5-mini" }]),
        "{}",
        yaml()
    );
    let out = run(&["knowledge", "models", "local:nope"]);
    assert!(!out.status.success());
    assert!(
        stderr_of(&out).contains("there is no model 'local:nope' in the hub's ANN pool"),
        "{}",
        stderr_of(&out)
    );
    let out = run(&["knowledge", "models", "vec:small"]);
    assert!(
        stderr_of(&out).contains("vec:small is not an LLM: it is embedding, 2 dimensions"),
        "{}",
        stderr_of(&out)
    );
    ok(&[
        "knowledge",
        "embedding",
        "vec:small",
        "--min-similarity",
        "0.4",
    ]);
    assert!(
        yaml()["embed"] == json!({ "provider": "vec", "model": "small", "min_similarity": 0.4 }),
        "{}",
        yaml()
    );
    ok(&["knowledge", "embedding", "--off"]);
    ok(&["knowledge", "recall", "--max-notes", "5"]);
    assert_eq!(yaml()["recall_max_notes"], 5);

    // Integrations with trackers: each with a folder of its own.
    ok(&[
        "tasks",
        "tracker",
        "add",
        "work",
        "--type",
        "local_markdown",
        "--dir",
        "work",
    ]);
    let out = run(&[
        "tasks",
        "tracker",
        "add",
        "again",
        "--type",
        "local_markdown",
        "--dir",
        "work",
    ]);
    assert!(
        stderr_of(&out).contains("give each integration a folder of its own"),
        "{}",
        stderr_of(&out)
    );
    let list = ok(&["tasks", "tracker", "list"]);
    assert!(
        list.contains("work  local_markdown in") && list.contains("label ensemble"),
        "{list}"
    );
    assert!(list.contains("issues"), "{list}");
    ok(&["tasks", "tracker", "remove", "issues"]);

    // Roles, and who may sign up.
    ok(&["role", "set", "auditor", "recall,share"]);
    assert!(
        yaml()["roles"]["auditor"] == json!(["recall", "share"]),
        "{}",
        yaml()
    );
    let out = run(&["role", "set", "x", "fly"]);
    assert!(
        stderr_of(&out).contains("invalid value 'fly'"),
        "{}",
        stderr_of(&out)
    );
    ok(&["role", "remove", "auditor"]);
    ok(&["user", "add", "ana", "--role", "member"]);
    let out = run(&["role", "remove", "member"]);
    assert!(
        stderr_of(&out).contains("ana has the role member"),
        "{}",
        stderr_of(&out)
    );
    ok(&["registration", "set", "closed"]);
    assert!(
        yaml()["registration"] == json!({ "type": "closed" }),
        "{}",
        yaml()
    );

    // What arrives without being shared on purpose: no intake filter, then one.
    ok(&["knowledge", "intake-filter", "--off"]);
    assert!(yaml()["intake_filter"].is_null(), "{}", yaml());
    let out = run(&["knowledge", "intake-filter", "local:gpt-5-mini"]);
    assert!(
        stderr_of(&out).contains("say what is confidential"),
        "{}",
        stderr_of(&out)
    );
    ok(&[
        "knowledge",
        "intake-filter",
        "local:gpt-5-mini",
        "--prompt",
        "Salaries.",
    ]);
    assert!(
        yaml()["intake_filter"]
            == json!({
                "models": { "try": [{ "provider": "local", "model": "gpt-5-mini" }], "when_none": "wait", "max_tokens": 2000 },
                "prompt": "Salaries.",
            }),
        "{}",
        yaml()
    );
    ok(&["knowledge", "intake-filter", "--when-none", "fail"]);
    assert!(
        yaml()["intake_filter"]["models"]["when_none"] == "fail",
        "{}",
        yaml()
    );

    // Where the vault is pushed: a repository that can be reached, with the
    // warning that private notes go there too, then nowhere.
    assert!(ok(&["knowledge", "status"]).contains("pushed to: nowhere"));
    let missing = s.0.join("missing.git");
    let out = run(&["knowledge", "remote", &missing.to_string_lossy()]);
    assert!(
        stderr_of(&out).contains("cannot reach"),
        "{}",
        stderr_of(&out)
    );
    let out = run(&[
        "knowledge",
        "remote",
        "https://ana:pw@git.example.org/v.git",
    ]);
    assert!(
        stderr_of(&out).contains("has a password in it"),
        "{}",
        stderr_of(&out)
    );
    let remote = s.0.join("vault.git");
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(&remote)
            .status()
            .unwrap()
            .success()
    );
    let url = remote.to_string_lossy().into_owned();
    let said = ok(&["knowledge", "remote", &url]);
    assert!(said.contains("private notes"), "{said}");
    assert_eq!(yaml()["vault_remote"], json!(url));
    let status = ok(&["knowledge", "status"]);
    assert!(
        status.contains(&format!("pushed to: {url}, not yet")),
        "{status}"
    );
    ok(&["knowledge", "remote", "--off"]);
    assert!(yaml()["vault_remote"].is_null(), "{}", yaml());
}

#[test]
fn a_task_that_only_needs_an_answer_is_answered_by_a_model_alone_with_no_folder_for_it() {
    let s = Scratch::new("alone");
    let chat = models_stub(
        r#"{"choices":[{"message":{"role":"assistant","content":"The cart lives in the session, which expires."},"finish_reason":"stop"}]}"#,
    );
    s.local_provider(&chat);
    let (hub, address, token) = hub_server(&s);
    // The decision model answers yes, sure of it: the task only needs an
    // answer, and a model alone answers it.
    let mut settings = read_hub(&hub);
    settings["task_picker"]["questions"] = json!([{
        "name": "answer_only",
        "instructions": "Does the task only need an answer?",
        "min_confidence": 0.5,
        "type": "noul",
        "answers": [
            { "name": "yes", "description": "", "effects": [{ "type": "model_alone" }] },
            { "name": "no", "description": "", "effects": [] },
        ],
    }]);
    write_hub(&hub, settings).unwrap();
    let _hub = serve_hub(&s, &address);
    worker_with_hub(&s, &format!("ws://{address}"), &token);
    let _worker = start_worker(&s);
    let id = add_task(
        &s,
        "notes",
        "Explain the cart",
        "Why does the cart lose its items?",
    );
    assert!(
        wait_for(60, || outcome_of(&s, "notes", &id).is_some()),
        "no model answered it: {:?}",
        task_of(&s, "notes", &id).pick
    );
    let outcome = outcome_of(&s, "notes", &id).unwrap();
    assert_eq!(
        outcome.status,
        ensemble_tasks::tasks::Status::Done,
        "{}",
        outcome.text
    );
    assert!(
        outcome.text.contains("harness: \"alone\"") && outcome.reply().contains("which expires"),
        "{}",
        outcome.text
    );
    assert!(
        !s.workspace().join("notes").exists(),
        "no folder is made for an answer"
    );
}

#[test]
fn a_worker_is_managed_from_the_hub_and_paused_without_restarting() {
    let s = Scratch::new("worker-from-hub");
    s.local_provider(NOWHERE);
    s.on_opencode("opencode");
    let (_hub, address, ana_token) = hub_server(&s);
    // Give `ana` a password and add an admin `root` with a password so we can
    // test with real sessions.
    let out = hub_with_stdin(&s, &["user", "password", "ana"], "ana-pass-123\n");
    assert!(out.status.success(), "ana: {}", stderr_of(&out));
    let out = hub_with_stdin(&s, &["user", "add", "root", "--role", "admin"], "");
    assert!(out.status.success(), "root add: {}", stderr_of(&out));
    let out = hub_with_stdin(&s, &["user", "password", "root"], "root-pass-123\n");
    assert!(out.status.success(), "root pass: {}", stderr_of(&out));
    let _hub = serve_hub(&s, &address);
    worker_with_hub(&s, &format!("ws://{address}"), &ana_token);
    let _worker = start_worker(&s);

    let call_api = |token: &str, path: &str, body: Value| -> (u16, Value) {
        let url = format!("http://{address}{path}");
        let resp = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent()
            .post(&url)
            .header("authorization", &format!("Bearer {token}"))
            .header("content-type", "application/json")
            .send(body.to_string())
            .unwrap();
        let status = resp.status().as_u16();
        let text = resp.into_body().read_to_string().unwrap();
        let json: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        (status, json)
    };

    let (status, login) = post_json(
        &address,
        "/api/v1/login",
        json!({ "name": "ana", "password": "ana-pass-123" }),
    );
    assert_eq!(status, 200, "{login}");
    let ana_session = login["token"].as_str().unwrap().to_string();

    let (status, login) = post_json(
        &address,
        "/api/v1/login",
        json!({ "name": "root", "password": "root-pass-123" }),
    );
    assert_eq!(status, 200, "{login}");
    let root_session = login["token"].as_str().unwrap().to_string();

    // Wait for `ana/desk` to connect and report its version.
    assert!(
        wait_for(15, || {
            let (st, listed) = call_api(&ana_session, "/api/v1/ops/worker.list", json!({}));
            st == 200
                && listed["workers"]
                    .as_array()
                    .is_some_and(|w| w.iter().any(|x| x["worker"] == "ana/desk"))
        }),
        "worker did not connect"
    );
    let (st, listed) = call_api(&ana_session, "/api/v1/ops/worker.list", json!({}));
    assert_eq!(st, 200);
    assert_eq!(listed["hub_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(listed["workers"][0]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(listed["workers"][0]["paused"], false);

    // `me.join-code` returns the hub address alongside the code.
    let (st, joined) = call_api(&ana_session, "/api/v1/ops/me.join-code", json!({}));
    assert_eq!(st, 200, "{joined}");
    assert!(joined["code"].as_str().is_some_and(|c| !c.is_empty()));
    assert!(
        joined["hub"]
            .as_str()
            .is_some_and(|h| h.starts_with("ws://")),
        "{joined}"
    );

    // An access token cannot manage a worker, and an admin cannot manage
    // another account's worker.
    let (st, _) = call_api(
        &ana_token,
        "/api/v1/ops/worker.operations",
        json!({ "worker": "desk" }),
    );
    assert_eq!(st, 403, "access token must be refused");
    let (st, _) = call_api(
        &root_session,
        "/api/v1/ops/worker.operations",
        json!({ "worker": "ana/desk" }),
    );
    assert_eq!(st, 403, "admin must not manage ana's worker");

    // `worker.operations` lists Access::Owner operations and omits login/join/logout.
    let (st, ops) = call_api(
        &ana_session,
        "/api/v1/ops/worker.operations",
        json!({ "worker": "desk" }),
    );
    assert_eq!(st, 200, "{ops}");
    let names: Vec<&str> = ops["operations"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o["name"].as_str())
        .collect();
    assert!(names.contains(&"settings.pause"), "{names:?}");
    assert!(names.contains(&"provider.add"), "{names:?}");
    assert!(names.contains(&"harness.add"), "{names:?}");
    for local_only in ["login", "join", "logout"] {
        assert!(!names.contains(&local_only), "{local_only} must be local-only");
    }

    // Calling a local-only op directly over `worker.operate` is refused.
    let (st, err) = call_api(
        &ana_session,
        "/api/v1/ops/worker.operate",
        json!({ "worker": "desk", "op": "logout", "input": { "url": format!("ws://{address}") } }),
    );
    assert_eq!(st, 403, "{err}");

    // Pausing applies live (no restart) and updates `worker.list` immediately.
    let (st, paused) = call_api(
        &ana_session,
        "/api/v1/ops/worker.operate",
        json!({ "worker": "desk", "op": "settings.pause", "input": { "note": "upgrading GPU" } }),
    );
    assert_eq!(st, 200, "{paused}");
    assert_eq!(paused["paused"], true);
    assert!(
        wait_for(10, || {
            let (_, listed) = call_api(&ana_session, "/api/v1/ops/worker.list", json!({}));
            listed["workers"][0]["paused"] == true
                && listed["workers"][0]["pause_note"] == "upgrading GPU"
        }),
        "hub did not see paused worker"
    );

    // Resuming clears paused and the note live.
    let (st, resumed) = call_api(
        &ana_session,
        "/api/v1/ops/worker.operate",
        json!({ "worker": "desk", "op": "settings.pause", "input": { "off": true } }),
    );
    assert_eq!(st, 200, "{resumed}");
    assert_eq!(resumed["paused"], false);
    assert!(
        wait_for(10, || {
            let (_, listed) = call_api(&ana_session, "/api/v1/ops/worker.list", json!({}));
            listed["workers"][0]["paused"] == false && listed["workers"][0]["pause_note"].is_null()
        }),
        "hub did not see resumed worker"
    );

    // Adding a provider with a secret key through the hub: the worker replies
    // before restarting, keeps the key sealed on its own computer, logs the
    // change as `ana (hub)` with the secret hidden, and the hub keeps nothing.
    let (st, added) = call_api(
        &ana_session,
        "/api/v1/ops/worker.operate",
        json!({
            "worker": "desk",
            "op": "provider.add",
            "input": {
                "name": "remote",
                "type": "openai-compatible-api",
                "url": NOWHERE,
                "key": "sk-through-hub",
                "max_concurrent": 1,
                "no_check": true,
            }
        }),
    );
    assert_eq!(st, 200, "{added}");

    // The key is sealed in the worker's database, never in the hub's.
    let worker_keys =
        ensemble_worker::kept::keys(&ensemble_core::state::WorkerDir::new(s.worker_dir()))
            .all()
            .unwrap();
    assert_eq!(
        worker_keys.get("ENSEMBLE_PROVIDER_REMOTE_KEY").map(String::as_str),
        Some("sk-through-hub")
    );
    let hub_keys = ensemble_hub::kept::keys(&ensemble_core::state::HubDir::new(hub_dir(&s)))
        .all()
        .unwrap();
    assert!(!hub_keys.contains_key("ENSEMBLE_PROVIDER_REMOTE_KEY"));

    // Wait for the worker to reconnect after its in-place restart and check
    // its audit history: `ana (hub)` with `(hidden)` key, nothing in the hub's.
    assert!(
        wait_for(15, || {
            let (st, history) = call_api(
                &ana_session,
                "/api/v1/ops/worker.operate",
                json!({ "worker": "desk", "op": "settings.history", "input": {} }),
            );
            st == 200
                && history["changes"].as_array().is_some_and(|c| {
                    c.iter().any(|e| {
                        e["who"] == "ana (hub)"
                            && e["operation"] == "provider.add"
                            && e["input"]["key"] == "(hidden)"
                    })
                })
        }),
        "worker did not reconnect with audited history"
    );
    let (st, hub_history) = call_api(&root_session, "/api/v1/ops/settings.history", json!({}));
    assert_eq!(st, 200, "{hub_history}");
    assert!(
        !hub_history.to_string().contains("sk-through-hub")
            && !hub_history.to_string().contains("settings.pause"),
        "the hub must keep no record of worker operations: {hub_history}"
    );
}

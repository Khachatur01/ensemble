//! One connected worker machine, managed from the web UI over its link: its
//! settings, pause state, harnesses, ANN pool (providers and models, including
//! sharing) and audit history. The hub keeps none of it; every form is made
//! from what `worker.operations` says the worker offers, and runs through
//! `worker.operate`.

use crate::Route;
use crate::api::{self, Failure};
use crate::form::{Catalog, OpForm, Pick, When};
use crate::lookup::use_op;
use crate::pages::{assignment, label, loaded, runs, text, value, when};
use dioxus::prelude::*;
use serde_json::{Value, json};

/// Provider types a worker's ANN pool takes.
const WORKER_PROVIDER_TYPES: &[(&str, &str)] = &[
    ("openai-compatible-api", "OpenAI-compatible server"),
    ("anthropic-api", "Anthropic's API"),
    (
        "worker",
        "Another worker of yours, whose shared models are reached through the hub",
    ),
];

/// Operations rendered in the structured sections of this page; any other
/// operation the worker advertises appears under "Other operations".
const SHOWN: &[&str] = &[
    "settings.show",
    "settings.history",
    "settings.name",
    "settings.workspace",
    "settings.pause",
    "harness.list",
    "harness.add",
    "harness.remove",
    "harness.set",
    "harness.add-model",
    "harness.remove-model",
    "harness.set-model",
    "harness.refresh",
    "provider.list",
    "provider.add",
    "provider.remove",
    "provider.test",
    "provider.key",
    "provider.refresh",
    "provider.models",
    "model.list",
    "model.add",
    "model.remove",
    "model.set",
    "model.share",
    "model.unshare",
];

#[component]
pub fn WorkerPage(name: String) -> Element {
    let mut workers = use_op("worker.list");
    let worker_for_ops = name.clone();
    let mut ops: Catalog = use_resource(move || {
        let w = worker_for_ops.clone();
        async move { api::op("worker.operations", json!({ "worker": w })).await }
    });
    let worker_for_settings = name.clone();
    let mut settings = use_resource(move || {
        let w = worker_for_settings.clone();
        async move { api::worker_op(&w, "settings.show", json!({})).await }
    });
    let worker_for_harnesses = name.clone();
    let mut harnesses = use_resource(move || {
        let w = worker_for_harnesses.clone();
        async move { api::worker_op(&w, "harness.list", json!({})).await }
    });
    let worker_for_providers = name.clone();
    let mut providers = use_resource(move || {
        let w = worker_for_providers.clone();
        async move { api::worker_op(&w, "provider.list", json!({})).await }
    });
    let worker_for_models = name.clone();
    let mut models = use_resource(move || {
        let w = worker_for_models.clone();
        async move { api::worker_op(&w, "model.list", json!({})).await }
    });
    let worker_for_history = name.clone();
    let mut history = use_resource(move || {
        let w = worker_for_history.clone();
        async move { api::worker_op(&w, "settings.history", json!({})).await }
    });

    let mut refresh = move || {
        workers.restart();
        ops.restart();
        settings.restart();
        harnesses.restart();
        providers.restart();
        models.restart();
        history.restart();
    };

    // Find this worker in the hub's live presence list.
    let presence = match &*workers.read() {
        Some(Ok(out)) => {
            let hub_version = text(out, "hub_version");
            let found = out["workers"]
                .as_array()
                .and_then(|list| {
                    list.iter().find(|w| {
                        let full = text(w, "worker");
                        full == name || full.split_once('/').is_some_and(|(_, n)| n == name)
                    })
                })
                .cloned();
            Some((hub_version, found))
        }
        _ => None,
    };

    rsx! {
        p { class: "crumbs", Link { to: Route::Workers {}, "Workers" } " / {name}" }
        div { class: "head",
            h1 { "{name}" }
            button { class: "small plain", onclick: move |_| refresh(), "Refresh" }
        }
        if let Some((hub_version, None)) = &presence {
            section { class: "panel notice",
                h2 { "Not connected" }
                p {
                    "The worker '{name}' is not connected to the hub now. Its settings, keys and logins live on its computer alone: start it there with "
                    code { "ensemble-worker serve" }
                    ", or change it there with "
                    code { "ensemble-worker" }
                    "."
                }
                if !hub_version.is_empty() {
                    p { class: "muted", "Hub version: v{hub_version}." }
                }
            }
        } else {
            if let Some((hub_version, Some(live))) = &presence {
                {
                    let version = text(live, "version");
                    let differs = !version.is_empty() && !hub_version.is_empty() && version != *hub_version;
                    let paused = live["paused"] == true;
                    let pause_note = text(live, "pause_note");
                    let shared = live["models"].as_array().cloned().unwrap_or_default();
                    rsx! {
                        dl { class: "facts",
                            dt { "Worker" } dd { "{text(live, \"worker\")}" }
                            dt { "Version" }
                            dd {
                                if version.is_empty() { "unknown" } else { "v{version}" }
                                if differs {
                                    " — "
                                    span { class: "state pending", "differs from hub v{hub_version}" }
                                }
                            }
                            dt { "Status" }
                            dd {
                                if paused {
                                    span { class: "state pending", "paused" }
                                    if !pause_note.is_empty() {
                                        " ({pause_note})"
                                    }
                                } else {
                                    span { class: "state active", "active" }
                                }
                            }
                        }
                        if live["harnesses"].as_array().is_some_and(|h| !h.is_empty())
                            || live["alone"].as_array().is_some_and(|a| !a.is_empty())
                            || !shared.is_empty()
                        {
                            section { class: "card",
                                h2 { "Running now" }
                                ul {
                                    for h in live["harnesses"].as_array().cloned().unwrap_or_default() {
                                        li { key: "{text(&h, \"harness\")}",
                                            strong { "{text(&h, \"harness\")}" }
                                            {runs(live, &h)}
                                            " on "
                                            {h["models"].as_array().cloned().unwrap_or_default().iter().map(assignment).collect::<Vec<_>>().join(", ")}
                                        }
                                    }
                                    if let Some(alone) = live["alone"].as_array().filter(|a| !a.is_empty()) {
                                        li {
                                            strong { "answering alone" }
                                            ": "
                                            {alone.iter().map(assignment).collect::<Vec<_>>().join(", ")}
                                        }
                                    }
                                    if !shared.is_empty() {
                                        li {
                                            strong { "sharing models" }
                                            ": "
                                            {shared.iter().map(|m| format!("{}:{}", text(m, "provider"), text(m, "id"))).collect::<Vec<_>>().join(", ")}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            {loaded(&ops.read(), |listed| {
                let extra_ops: Vec<Value> = listed["operations"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|o| {
                        o["name"]
                            .as_str()
                            .is_some_and(|n| !SHOWN.contains(&n))
                    })
                    .cloned()
                    .collect();
                rsx! {
                    PausePanel {
                        worker: name.clone(),
                        catalog: ops,
                        settings: settings.read().clone(),
                        on_changed: move |_| refresh(),
                    }
                    GeneralPanel {
                        worker: name.clone(),
                        catalog: ops,
                        settings: settings.read().clone(),
                        on_changed: move |_| refresh(),
                    }
                    HarnessesPanel {
                        worker: name.clone(),
                        catalog: ops,
                        harnesses: harnesses.read().clone(),
                        on_changed: move |_| refresh(),
                    }
                    PoolPanel {
                        worker: name.clone(),
                        catalog: ops,
                        providers: providers.read().clone(),
                        models: models.read().clone(),
                        on_changed: move |_| refresh(),
                    }
                    HistoryPanel {
                        history: history.read().clone(),
                    }
                    if !extra_ops.is_empty() {
                        details {
                            summary { "Other operations ({extra_ops.len()})" }
                            for op in extra_ops {
                                {
                                    let op_name = text(&op, "name");
                                    rsx! {
                                        section { class: "panel", key: "{op_name}",
                                            h3 { "{op_name}" }
                                            OpForm {
                                                op: op_name,
                                                catalog: Some(ops),
                                                worker: Some(name.clone()),
                                                summary: true,
                                                on_done: move |_| refresh(),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            })}
        }
    }
}

#[component]
fn PausePanel(
    worker: String,
    catalog: Catalog,
    settings: Option<Result<Value, Failure>>,
    on_changed: EventHandler<()>,
) -> Element {
    let (paused, note) = match &settings {
        Some(Ok(out)) => (
            out["settings"]["paused"] == true,
            text(&out["settings"], "pause_note"),
        ),
        _ => (false, String::new()),
    };
    rsx! {
        section { class: "panel",
            h2 { "Pause" }
            p { class: "muted",
                "While paused, this worker takes no new task and the task picker chooses none of its assignments; runs already going finish, and the models it shares stay shared."
            }
            if paused {
                p { class: "notice",
                    if note.is_empty() {
                        "This worker is paused."
                    } else {
                        "This worker is paused: {note}"
                    }
                }
                div { class: "columns",
                    div {
                        OpForm {
                            op: "settings.pause",
                            catalog: Some(catalog),
                            worker: Some(worker.clone()),
                            fixed: vec![("off".into(), json!(true)), ("note".into(), Value::Null)],
                            submit: "Resume taking tasks",
                            on_done: move |_| on_changed.call(()),
                        }
                    }
                    div {
                        OpForm {
                            op: "settings.pause",
                            catalog: Some(catalog),
                            worker: Some(worker.clone()),
                            fixed: vec![("off".into(), json!(false))],
                            values: vec![value("note", note)],
                            labels: vec![label("note", "update pause note")],
                            submit: "Save note",
                            saved: true,
                            on_done: move |_| on_changed.call(()),
                        }
                    }
                }
            } else {
                OpForm {
                    op: "settings.pause",
                    catalog: Some(catalog),
                    worker: Some(worker),
                    fixed: vec![("off".into(), json!(false))],
                    labels: vec![label("note", "note (optional)")],
                    submit: "Pause worker",
                    on_done: move |_| on_changed.call(()),
                }
            }
        }
    }
}

#[component]
fn GeneralPanel(
    worker: String,
    catalog: Catalog,
    settings: Option<Result<Value, Failure>>,
    on_changed: EventHandler<()>,
) -> Element {
    let nav = navigator();
    let (current_name, workspace) = match &settings {
        Some(Ok(out)) => (
            text(&out["settings"], "name"),
            text(&out["settings"], "workspace"),
        ),
        _ => (worker.clone(), String::new()),
    };
    rsx! {
        section { class: "panel",
            h2 { "General" }
            p { class: "muted",
                "Changing name or workspace restarts the worker in place; running tasks resume from their pushed branch."
            }
            div { class: "columns",
                div {
                    h3 { "Name" }
                    OpForm {
                        key: "name-{current_name}",
                        op: "settings.name",
                        catalog: Some(catalog),
                        worker: Some(worker.clone()),
                        values: vec![value("name", current_name)],
                        submit: "Save name",
                        on_done: move |_| {
                            nav.push(Route::Workers {});
                        },
                    }
                }
                div {
                    h3 { "Workspace" }
                    OpForm {
                        key: "ws-{workspace}",
                        op: "settings.workspace",
                        catalog: Some(catalog),
                        worker: Some(worker),
                        values: vec![value("path", workspace)],
                        labels: vec![label("path", "workspace folder")],
                        submit: "Save workspace",
                        saved: true,
                        on_done: move |_| on_changed.call(()),
                    }
                }
            }
        }
    }
}

#[component]
fn HarnessesPanel(
    worker: String,
    catalog: Catalog,
    harnesses: Option<Result<Value, Failure>>,
    on_changed: EventHandler<()>,
) -> Element {
    let mut refresh_busy = use_signal(|| false);
    let mut refresh_msg = use_signal(|| None::<String>);
    let mut refresh_err = use_signal(|| None::<Failure>);
    let do_refresh = {
        let w = worker.clone();
        move |_| {
            let w = w.clone();
            spawn(async move {
                refresh_busy.set(true);
                refresh_err.set(None);
                match api::worker_op(&w, "harness.refresh", json!({})).await {
                    Ok(out) => {
                        refresh_msg.set(Some(text(&out, "said")));
                        on_changed.call(());
                    }
                    Err(e) => refresh_err.set(Some(e)),
                }
                refresh_busy.set(false);
            });
        }
    };
    let added = match &harnesses {
        Some(Ok(out)) => out["harnesses"].as_array().cloned().unwrap_or_default(),
        _ => Vec::new(),
    };
    let installed = match &harnesses {
        Some(Ok(out)) => out["installed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    rsx! {
        section { class: "panel",
            div { class: "head",
                h2 { "Harnesses" }
                button { class: "small plain", disabled: refresh_busy(), onclick: do_refresh,
                    if refresh_busy() { "Checking…" } else { "Refresh CLIs" }
                }
            }
            p { class: "muted",
                "Subscription logins for Claude Code and Codex are made on the worker's computer, in its terminal ("
                code { "claude" }
                " or "
                code { "codex login" }
                ")."
            }
            if let Some(msg) = refresh_msg.read().as_ref() {
                p { class: "muted", "{msg}" }
            }
            if let Some(e) = refresh_err.read().as_ref() {
                p { class: "error", "{e}" }
            }
            if !installed.is_empty() {
                p { class: "muted", "Installed on this computer and not added yet: {installed.join(\", \")}." }
            }
            if added.is_empty() {
                p { class: "muted", "No harness added yet." }
            } else {
                for h in added {
                    {
                        let kind = text(&h, "harness");
                        let missing = h["missing"] == true;
                        let cmd = text(&h, "command");
                        let own_models = matches!(kind.as_str(), "claude-code" | "codex");
                        let h_models = h["models"].as_array().cloned().unwrap_or_default();
                        rsx! {
                            div { class: "card", key: "{kind}",
                                div { class: "head",
                                    h3 {
                                        "{kind}"
                                        if missing {
                                            " "
                                            span { class: "state pending", "missing" }
                                        }
                                    }
                                    OpForm {
                                        op: "harness.remove",
                                        catalog: Some(catalog),
                                        worker: Some(worker.clone()),
                                        fixed: vec![("harness".into(), json!(kind))],
                                        submit: "Remove",
                                        danger: true,
                                        confirm: "Remove harness {kind}?",
                                        on_done: move |_| on_changed.call(()),
                                    }
                                }
                                p { class: "muted",
                                    if !cmd.is_empty() { "command: {cmd} · " }
                                    "max {text(&h, \"max_seconds\")}s · {text(&h, \"max_steps\")} steps · {text(&h, \"max_concurrent\")} at once"
                                    if !text(&h, "max_tokens").is_empty() {
                                        " · {text(&h, \"max_tokens\")} tokens/call"
                                    }
                                }
                                if own_models {
                                    if h_models.is_empty() {
                                        p { class: "muted", "No model added to {kind} yet: add one below so the task picker can choose it." }
                                    } else {
                                        ul {
                                            for m in h_models {
                                                {
                                                    let mid = text(&m, "id");
                                                    let tier = text(&m, "tier");
                                                    let abilities = text(&m, "abilities");
                                                    rsx! {
                                                        li { key: "{mid}",
                                                            strong { "{mid}" }
                                                            " ({tier})"
                                                            if !abilities.is_empty() { ": {abilities}" }
                                                            " "
                                                            OpForm {
                                                                op: "harness.remove-model",
                                                                catalog: Some(catalog),
                                                                worker: Some(worker.clone()),
                                                                fixed: vec![("harness".into(), json!(kind)), ("model".into(), json!(mid))],
                                                                submit: "Remove",
                                                                danger: true,
                                                                confirm: "Remove {mid} from {kind}?",
                                                                on_done: move |_| on_changed.call(()),
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    details {
                                        summary { "Add or edit a model of {kind}" }
                                        div { class: "columns",
                                            OpForm {
                                                op: "harness.add-model",
                                                catalog: Some(catalog),
                                                worker: Some(worker.clone()),
                                                fixed: vec![("harness".into(), json!(kind))],
                                                submit: "Add model",
                                                clear: true,
                                                on_done: move |_| on_changed.call(()),
                                            }
                                            OpForm {
                                                op: "harness.set-model",
                                                catalog: Some(catalog),
                                                worker: Some(worker.clone()),
                                                fixed: vec![("harness".into(), json!(kind))],
                                                submit: "Update model",
                                                clear: true,
                                                on_done: move |_| on_changed.call(()),
                                            }
                                        }
                                    }
                                }
                                details {
                                    summary { "Change limits of {kind}" }
                                    OpForm {
                                        op: "harness.set",
                                        catalog: Some(catalog),
                                        worker: Some(worker.clone()),
                                        fixed: vec![("harness".into(), json!(kind))],
                                        values: vec![
                                            value("command", cmd),
                                            value("max_seconds", text(&h, "max_seconds")),
                                            value("max_steps", text(&h, "max_steps")),
                                            value("max_concurrent", text(&h, "max_concurrent")),
                                            value("max_tokens", text(&h, "max_tokens")),
                                        ],
                                        submit: "Save limits",
                                        saved: true,
                                        on_done: move |_| on_changed.call(()),
                                    }
                                }
                            }
                        }
                    }
                }
            }
            details {
                summary { "Add a harness" }
                OpForm {
                    op: "harness.add",
                    catalog: Some(catalog),
                    worker: Some(worker),
                    when: vec![
                        When::new("command", "harness", &["claude-code", "codex", "opencode"]),
                        When::new("max_tokens", "harness", &["builtin"]),
                    ],
                    values: vec![
                        value("max_seconds", "1800"),
                        value("max_steps", "50"),
                        value("max_concurrent", "1"),
                    ],
                    submit: "Add harness",
                    clear: true,
                    on_done: move |_| on_changed.call(()),
                }
            }
        }
    }
}

#[component]
fn PoolPanel(
    worker: String,
    catalog: Catalog,
    providers: Option<Result<Value, Failure>>,
    models: Option<Result<Value, Failure>>,
    on_changed: EventHandler<()>,
) -> Element {
    let provider_list = match &providers {
        Some(Ok(out)) => out["providers"].as_array().cloned().unwrap_or_default(),
        _ => Vec::new(),
    };
    let model_list = match &models {
        Some(Ok(out)) => out["models"].as_array().cloned().unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut tested = use_signal(|| None::<(String, Result<String, Failure>)>);
    let mut discovered = use_signal(Vec::<String>::new);
    let mut discover_err = use_signal(|| None::<Failure>);
    let mut discover_provider = use_signal(String::new);

    let load_provider_models = {
        let w = worker.clone();
        move |_| {
            let p = discover_provider.read().trim().to_string();
            if p.is_empty() {
                return;
            }
            let w = w.clone();
            spawn(async move {
                discover_err.set(None);
                match api::worker_op(&w, "provider.models", json!({ "name": p })).await {
                    Ok(out) => {
                        let names = out["models"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|m| m["name"].as_str().map(String::from))
                            .collect();
                        discovered.set(names);
                    }
                    Err(e) => discover_err.set(Some(e)),
                }
            });
        }
    };

    rsx! {
        section { class: "panel",
            h2 { "ANN pool: providers" }
            p { class: "muted",
                "Keys typed here pass through the hub on their way to this worker, which keeps them sealed by its master.key; the hub never keeps or logs them. To keep a key off the hub altogether, set it on the computer or in its environment and name its variable in "
                code { "key_env" }
                "."
            }
            if provider_list.is_empty() {
                p { class: "muted", "No provider added yet." }
            } else {
                table {
                    thead { tr { th { "Name" } th { "Type" } th { "Target" } th {} } }
                    tbody {
                        for p in provider_list.clone() {
                            {
                                let pname = text(&p, "name");
                                let ptype = text(&p, "type");
                                let target = {
                                    let u = text(&p, "url");
                                    if u.is_empty() { text(&p, "worker") } else { u }
                                };
                                let test_w = worker.clone();
                                let test_p = pname.clone();
                                rsx! {
                                    tr { key: "{pname}",
                                        td { strong { "{pname}" } }
                                        td { "{ptype}" }
                                        td { "{target}" }
                                        td { class: "end",
                                            button {
                                                class: "link",
                                                onclick: move |_| {
                                                    let (w, p) = (test_w.clone(), test_p.clone());
                                                    spawn(async move {
                                                        let res = api::worker_op(&w, "provider.test", json!({ "name": p }))
                                                            .await
                                                            .map(|v| text(&v, "said"));
                                                        tested.set(Some((p, res)));
                                                    });
                                                },
                                                "Test"
                                            }
                                            " "
                                            OpForm {
                                                op: "provider.remove",
                                                catalog: Some(catalog),
                                                worker: Some(worker.clone()),
                                                fixed: vec![("name".into(), json!(pname))],
                                                submit: "Remove",
                                                danger: true,
                                                confirm: "Remove provider {pname}?",
                                                on_done: move |_| on_changed.call(()),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some((pname, res)) = tested.read().as_ref() {
                    match res {
                        Ok(said) => rsx! { p { class: "muted", "{pname}: {said}" } },
                        Err(e) => rsx! { p { class: "error", "{pname}: {e}" } },
                    }
                }
            }
            details {
                summary { "Add a provider" }
                OpForm {
                    op: "provider.add",
                    catalog: Some(catalog),
                    worker: Some(worker.clone()),
                    picks: vec![Pick::named("type", WORKER_PROVIDER_TYPES)],
                    when: vec![
                        When::new("url", "type", &["openai-compatible-api", "anthropic-api"]),
                        When::new("key", "type", &["openai-compatible-api", "anthropic-api"]),
                        When::new("key_env", "type", &["openai-compatible-api", "anthropic-api"]),
                        When::new("timeout_seconds", "type", &["openai-compatible-api", "anthropic-api"]),
                        When::new("max_concurrent", "type", &["openai-compatible-api", "anthropic-api"]),
                        When::new("worker", "type", &["worker"]),
                    ],
                    more: vec!["key_env".into(), "timeout_seconds".into()],
                    submit: "Add provider",
                    clear: true,
                    on_done: move |_| on_changed.call(()),
                }
            }
            if !provider_list.is_empty() {
                details {
                    summary { "Change a provider's key" }
                    OpForm {
                        op: "provider.key",
                        catalog: Some(catalog),
                        worker: Some(worker.clone()),
                        picks: vec![Pick::only(
                            "name",
                            provider_list.iter().map(|p| text(p, "name")),
                        )],
                        submit: "Save key",
                        clear: true,
                        on_done: move |_| on_changed.call(()),
                    }
                }
            }
        }
        section { class: "panel",
            h2 { "ANN pool: models" }
            if model_list.is_empty() {
                p { class: "muted", "No model added to this worker's pool yet." }
            } else {
                table {
                    thead { tr { th { "Model" } th { "Kind" } th { "Shared" } th {} } }
                    tbody {
                        for m in model_list {
                            {
                                let mname = text(&m, "name");
                                let kind = text(&m, "type");
                                let tier = text(&m, "tier");
                                let abilities = text(&m, "abilities");
                                let shared = m["shared"] == true;
                                let missing = m["missing"] == true;
                                rsx! {
                                    tr { key: "{mname}",
                                        td {
                                            strong { "{mname}" }
                                            if missing {
                                                " "
                                                span { class: "state pending", "missing" }
                                            }
                                            if !abilities.is_empty() {
                                                div { class: "muted", "{abilities}" }
                                            }
                                        }
                                        td {
                                            if tier.is_empty() { "{kind}" } else { "{kind} ({tier})" }
                                        }
                                        td {
                                            if shared { "yes" } else { "no" }
                                        }
                                        td { class: "end",
                                            OpForm {
                                                op: if shared { "model.unshare" } else { "model.share" },
                                                catalog: Some(catalog),
                                                worker: Some(worker.clone()),
                                                fixed: vec![("model".into(), json!(mname))],
                                                submit: if shared { "Unshare" } else { "Share" },
                                                on_done: move |_| on_changed.call(()),
                                            }
                                            OpForm {
                                                op: "model.remove",
                                                catalog: Some(catalog),
                                                worker: Some(worker.clone()),
                                                fixed: vec![("model".into(), json!(mname))],
                                                submit: "Remove",
                                                danger: true,
                                                confirm: "Remove model {mname}?",
                                                on_done: move |_| on_changed.call(()),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if !provider_list.is_empty() {
                details {
                    summary { "Add a model" }
                    div { class: "row",
                        select {
                            value: "{discover_provider}",
                            onchange: move |e: FormEvent| discover_provider.set(e.value()),
                            option { value: "", "Pick a provider to list its models…" }
                            for p in provider_list {
                                option { value: "{text(&p, \"name\")}", "{text(&p, \"name\")}" }
                            }
                        }
                        button { class: "small plain", onclick: load_provider_models, "List models" }
                    }
                    if let Some(e) = discover_err.read().as_ref() {
                        p { class: "error", "{e}" }
                    }
                    OpForm {
                        op: "model.add",
                        catalog: Some(catalog),
                        worker: Some(worker.clone()),
                        picks: if discovered.read().is_empty() {
                            Vec::new()
                        } else {
                            vec![Pick::suggest("model", discovered.read().clone())]
                        },
                        more: vec!["context_window".into(), "tools".into()],
                        submit: "Add model",
                        clear: true,
                        on_done: move |_| on_changed.call(()),
                    }
                }
                details {
                    summary { "Edit a model (tier, abilities, max answer tokens)" }
                    OpForm {
                        op: "model.set",
                        catalog: Some(catalog),
                        worker: Some(worker),
                        submit: "Save model",
                        clear: true,
                        on_done: move |_| on_changed.call(()),
                    }
                }
            }
        }
    }
}

#[component]
fn HistoryPanel(history: Option<Result<Value, Failure>>) -> Element {
    rsx! {
        details {
            summary { "Settings history (kept on this worker)" }
            match history {
                Some(Ok(out)) => {
                    let changes = out["changes"].as_array().cloned().unwrap_or_default();
                    if changes.is_empty() {
                        rsx! { p { class: "muted", "No changes yet." } }
                    } else {
                        rsx! {
                            table {
                                thead { tr { th { "When" } th { "Who" } th { "Operation" } th { "Input" } } }
                                tbody {
                                    for c in changes.into_iter().rev() {
                                        tr {
                                            td { "{when(&text(&c, \"at\"))}" }
                                            td { "{text(&c, \"who\")}" }
                                            td { code { "{text(&c, \"operation\")}" } }
                                            td { code { "{c[\"input\"]}" } }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Some(Err(e)) => rsx! { p { class: "error", "{e}" } },
                None => rsx! { p { class: "loading", "Loading…" } },
            }
        }
    }
}

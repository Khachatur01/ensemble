//! The app's pages but the settings ([`crate::settings`]). Each reads and
//! changes the hub through its operations ([`api`]); the forms are made from
//! them ([`OpForm`]), with what to pick from read from the hub ([`lookup`]).

use crate::api::{self, Failure};
use crate::form::{Json, OpForm, Pick, may_run};
use crate::lookup::{self, use_op};
use crate::{Me, Route};
use dioxus::prelude::*;
use serde_json::{Value, json};

/// What an operation's answer is shown as while it loads, once it failed,
/// and once it came.
pub fn loaded(
    answer: &Option<Result<Value, Failure>>,
    show: impl FnOnce(&Value) -> Element,
) -> Element {
    match answer {
        None => rsx! { p { class: "loading", "Loading…" } },
        Some(Err(e)) => rsx! { p { class: "error", "{e}" } },
        Some(Ok(value)) => show(value),
    }
}

/// A text field of a value, or empty.
pub fn text(value: &Value, key: &str) -> String {
    match &value[key] {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// A field's name and its value, as a form starts with it.
pub fn value(field: &str, value: impl ToString) -> (String, String) {
    (field.to_string(), value.to_string())
}

/// A field's name and the words a form shows for it.
pub fn label(field: &str, label: &str) -> (String, String) {
    (field.to_string(), label.to_string())
}

/// A time as the hub writes it, as a person reads it: `2026-11-23 08:03`.
pub fn when(at: &str) -> String {
    at.get(..16).unwrap_or(at).replace('T', " ")
}

pub fn me() -> Me {
    use_context::<Signal<Option<Me>>>()
        .read()
        .clone()
        .unwrap_or(Me(Value::Null))
}

#[component]
pub fn Login() -> Element {
    let mut session = use_context::<Signal<Option<Me>>>();
    let mut name = use_signal(String::new);
    let mut password = use_signal(String::new);
    let mut failure = use_signal(|| None::<Failure>);
    let mut busy = use_signal(|| false);
    let nav = navigator();
    let submit = move |e: FormEvent| {
        e.prevent_default();
        if name.read().trim().is_empty() || password.read().is_empty() {
            failure.set(Some(Failure {
                status: 400,
                message: "Type your name and password.".into(),
                field: None,
            }));
            return;
        }
        spawn(async move {
            busy.set(true);
            failure.set(None);
            match api::sign_in(name.read().trim(), &password.read()).await {
                Ok(_) => match api::me().await {
                    Ok(value) => {
                        session.set(Some(Me(value)));
                        nav.replace(Route::Home {});
                    }
                    Err(e) => failure.set(Some(e)),
                },
                Err(e) => failure.set(Some(e)),
            }
            busy.set(false);
        });
    };
    rsx! {
        main { class: "login",
            h1 { "Ensemble" }
            form { class: "op", onsubmit: submit,
                label { class: "field",
                    span { class: "name", "Name" }
                    input {
                        autocomplete: "username",
                        autofocus: true,
                        value: "{name}",
                        oninput: move |e| name.set(e.value()),
                    }
                }
                label { class: "field",
                    span { class: "name", "Password" }
                    input {
                        r#type: "password",
                        autocomplete: "current-password",
                        value: "{password}",
                        oninput: move |e| password.set(e.value()),
                    }
                }
                div { class: "actions",
                    button { r#type: "submit", disabled: busy(),
                        if busy() { "Signing in…" } else { "Sign in" }
                    }
                }
                if let Some(f) = failure.read().as_ref() {
                    p { class: "error", "{f}" }
                }
            }
            p { class: "muted",
                "Need an account? "
                Link { to: Route::Register {}, "Sign up" }
                ". No password yet? An admin sets one with "
                code { "ensemble-hub user password <name>" }
                "."
            }
        }
    }
}

#[component]
pub fn Register() -> Element {
    let mut name = use_signal(String::new);
    let mut password = use_signal(String::new);
    let mut again = use_signal(String::new);
    let mut failure = use_signal(|| None::<Failure>);
    let mut registered = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);
    let submit = move |e: FormEvent| {
        e.prevent_default();
        let account = name.read().trim().to_string();
        let pw = password.read().clone();
        if account.is_empty() || pw.is_empty() {
            failure.set(Some(Failure {
                status: 400,
                message: "Type a name and a password.".into(),
                field: None,
            }));
            return;
        }
        if pw != *again.read() {
            failure.set(Some(Failure {
                status: 400,
                message: "The two passwords typed differ.".into(),
                field: None,
            }));
            return;
        }
        spawn(async move {
            busy.set(true);
            failure.set(None);
            match api::register(&account, &pw).await {
                Ok(_) => {
                    registered.set(Some(account));
                    password.set(String::new());
                    again.set(String::new());
                }
                Err(e) => failure.set(Some(e)),
            }
            busy.set(false);
        });
    };
    rsx! {
        main { class: "login",
            h1 { "Sign up" }
            if let Some(account) = registered.read().as_ref() {
                div { class: "notice",
                    p {
                        strong { "{account}" }
                        " is registered and waiting for an admin's approval."
                    }
                    p {
                        "Once approved, "
                        Link { to: Route::Login {}, "sign in here" }
                        "."
                    }
                }
            } else {
                p { class: "muted",
                    "New accounts wait for an admin's approval before they can sign in."
                }
                form { class: "op", onsubmit: submit,
                    label { class: "field",
                        span { class: "name", "Name" }
                        input {
                            autocomplete: "username",
                            autofocus: true,
                            value: "{name}",
                            oninput: move |e| name.set(e.value()),
                        }
                    }
                    label { class: "field",
                        span { class: "name", "Password" }
                        input {
                            r#type: "password",
                            autocomplete: "new-password",
                            value: "{password}",
                            oninput: move |e| password.set(e.value()),
                        }
                    }
                    label { class: "field",
                        span { class: "name", "Password again" }
                        input {
                            r#type: "password",
                            autocomplete: "new-password",
                            value: "{again}",
                            oninput: move |e| again.set(e.value()),
                        }
                    }
                    div { class: "actions",
                        button { r#type: "submit", disabled: busy(),
                            if busy() { "Signing up…" } else { "Sign up" }
                        }
                    }
                    if let Some(f) = failure.read().as_ref() {
                        p { class: "error", "{f}" }
                    }
                }
                p { class: "muted",
                    "Already have an account? "
                    Link { to: Route::Login {}, "Sign in" }
                    "."
                }
            }
        }
    }
}

#[component]
pub fn Home() -> Element {
    let me = me();
    let permissions = lookup::strings(&me.0["permissions"]);
    rsx! {
        h1 { "Hello, {me.name()}" }
        p { class: "muted", "Role {text(&me.0, \"role\")}; you may: {permissions.join(\", \")}." }
        div { class: "cards",
            if me.can("tasks") {
                Link { class: "card", to: Route::Projects {},
                    h2 { "Tasks" }
                    p { "What your workers work on, by project." }
                }
                Link { class: "card", to: Route::Workers {},
                    h2 { "Workers" }
                    p { "The workers connected now that work for you, and what each runs tasks on." }
                }
            }
            if me.can("recall") || me.can("share") {
                Link { class: "card", to: Route::Knowledge {},
                    h2 { "Knowledge" }
                    p { "Browse notes and their graph, recall a topic, share what is worth keeping, or clear the review queue." }
                }
            }
            Link { class: "card", to: Route::People {},
                h2 { "People" }
                p { "Active accounts, what each works on, and verified outside accounts." }
            }
            Link { class: "card", to: Route::Account {},
                h2 { "Account" }
                p { "Your profile, linked outside accounts, tokens, join codes and password." }
            }
            if me.can("admin") {
                Link { class: "card", to: Route::Users {},
                    h2 { "Users" }
                    p { "Accounts, sign-ups and outside identities." }
                }
                Link { class: "card", to: Route::Settings {},
                    h2 { "Settings" }
                    p { "The hub, roles, models, the knowledge base, tracker integrations, connectors and the task picker." }
                }
            }
        }
    }
}

/// The fields of a new task seldom needed, folded away.
fn task_more() -> Vec<String> {
    [
        "repository",
        "context",
        "goal",
        "constraints",
        "files",
        "after",
        "gate",
        "gate_timeout_seconds",
        "gate_attempts",
    ]
    .map(String::from)
    .to_vec()
}

/// The words a task's form shows for its fields.
fn task_labels() -> Vec<(String, String)> {
    vec![
        label("task", "what to do"),
        label("definition_of_done", "definition of done"),
        label("gate", "gate: a command its work must pass"),
        label("gate_timeout_seconds", "gate time limit, in seconds"),
        label("gate_attempts", "gate attempts"),
    ]
}

/// The words the form of a task's gate shows for its fields.
fn gate_labels() -> Vec<(String, String)> {
    vec![
        label("gate", "command, such as cargo test (empty: no gate)"),
        label("gate_timeout_seconds", "time limit, in seconds"),
        label("gate_attempts", "runs to pass it"),
    ]
}

/// How many runs go on on a worker's `harness`, of how many it takes:
/// ` (1 of 2 running)`.
pub(crate) fn runs(worker: &Value, harness: &Value) -> String {
    let name = text(harness, "harness");
    let going = worker["busy"]["harnesses"][&name].as_u64().unwrap_or(0);
    match harness["max_concurrent"].as_u64() {
        Some(most) => format!(" ({going} of {most} running)"),
        None => String::new(),
    }
}

/// A model a harness drives: `local:qwen3.5:9b (medium): strong at Rust`.
pub(crate) fn assignment(model: &Value) -> String {
    let said = format!("{} ({})", text(model, "model"), text(model, "tier"));
    match model["abilities"].as_str() {
        Some(abilities) => format!("{said}: {abilities}"),
        None => said,
    }
}

#[component]
pub fn Projects() -> Element {
    let mut projects = use_op("task.projects");
    let known = lookup::projects(&projects);
    rsx! {
        h1 { "Tasks" }
        {loaded(&projects.read(), |out| {
            let list = out["projects"].as_array().cloned().unwrap_or_default();
            rsx! {
                if list.is_empty() {
                    p { class: "muted", "No tasks yet: make the first below." }
                }
                ul { class: "list",
                    for p in list {
                        li { key: "{text(&p, \"project\")}",
                            Link {
                                to: Route::ProjectTasks { project: text(&p, "project") },
                                "{text(&p, \"project\")}"
                            }
                            span { class: "muted", " {text(&p, \"tasks\")} task(s)" }
                        }
                    }
                }
            }
        })}
        h2 { "New task" }
        OpForm {
            op: "task.create",
            picks: vec![Pick::suggest("project", known)],
            more: task_more(),
            labels: task_labels(),
            submit: "Make the task",
            clear: true,
            on_done: move |_| projects.restart(),
        }
        details {
            summary { "What the task picker has learned from your choices" }
            PickerLearningPanel {}
        }
    }
}

/// Summary and recent history of what the task picker has learned for the
/// signed-in account, with controls to forget individual entries or clear all.
#[component]
pub fn PickerLearningPanel() -> Element {
    let mut learned = use_op("tasks.picker.learning");
    let mut err = use_signal(|| None::<Failure>);
    let mut confirming_clear = use_signal(|| false);
    rsx! {
        section { class: "panel",
            div { class: "head",
                h3 { "Learned from your choices" }
                button { class: "small plain", onclick: move |_| learned.restart(), "Refresh" }
            }
            p { class: "muted",
                "Manual choices when the decision model is unsure, together with finished task outcomes, are fed back into your future task picker prompts (including model-alone vs harness preferences). Kept strictly per account."
            }
            if let Some(e) = err.read().as_ref() {
                p { class: "error", "{e}" }
            }
            {loaded(&learned.read(), |out| {
                let total = out["total"].as_u64().unwrap_or(0);
                let person = out["person_choices"].as_u64().unwrap_or(0);
                let done = out["done"].as_u64().unwrap_or(0);
                let failed = out["failed"].as_u64().unwrap_or(0);
                let alone = out["alone_count"].as_u64().unwrap_or(0);
                let harness = out["harness_count"].as_u64().unwrap_or(0);
                let agreement = out["agreement_rate"]
                    .as_f64()
                    .map(|r| format!("{:.0}%", r * 100.0));
                let track = out["track_record"].as_array().cloned().unwrap_or_default();
                let recent = out["recent"].as_array().cloned().unwrap_or_default();
                if total == 0 {
                    return rsx! { p { class: "muted", "No choices or outcomes recorded yet." } };
                }
                rsx! {
                    p { class: "muted small",
                        "{total} recorded · {person} manual choice(s) · {done} done · {failed} failed · {alone} model-alone · {harness} harness"
                        if let Some(rate) = agreement { " · picker agreement: {rate}" }
                    }
                    if !track.is_empty() {
                        h4 { "Track record by assignment" }
                        table {
                            thead { tr { th { "Harness" } th { "Model" } th { "Done" } th { "Failed" } th { "Chosen by you" } } }
                            tbody {
                                for row in track {
                                    tr { key: "{text(&row, \"harness\")}/{text(&row, \"model\")}",
                                        td {
                                            if text(&row, "harness") == ALONE {
                                                "model alone"
                                            } else {
                                                "{text(&row, \"harness\")}"
                                            }
                                        }
                                        td { code { "{text(&row, \"model\")}" } }
                                        td { "{row[\"done\"]}" }
                                        td { "{row[\"failed\"]}" }
                                        td { "{row[\"person_choices\"]}" }
                                    }
                                }
                            }
                        }
                    }
                    if !recent.is_empty() {
                        h4 { "Recent examples" }
                        table {
                            thead { tr { th { "When" } th { "Task" } th { "Assignment" } th { "Source" } th { "Outcome" } th {} } }
                            tbody {
                                for ex in recent {
                                    {
                                        let id = ex["id"].as_i64().unwrap_or(0);
                                        let h = text(&ex, "harness");
                                        let m = text(&ex, "model");
                                        let shown_a = if h == ALONE {
                                            format!("{m} (alone)")
                                        } else {
                                            format!("{h} / {m}")
                                        };
                                        rsx! {
                                            tr { key: "{id}",
                                                td { class: "muted small", "{when(&text(&ex, \"at\"))}" }
                                                td {
                                                    strong { "{text(&ex, \"title\")}" }
                                                    span { class: "muted small", " ({text(&ex, \"project\")})" }
                                                }
                                                td { code { "{shown_a}" } }
                                                td { class: "muted small", "{text(&ex, \"source\")}" }
                                                td { span { class: "state {text(&ex, \"outcome\")}", "{text(&ex, \"outcome\")}" } }
                                                td { class: "end",
                                                    button {
                                                        class: "link danger",
                                                        onclick: move |_| {
                                                            spawn(async move {
                                                                err.set(None);
                                                                match api::op("tasks.picker.forget", json!({ "id": id })).await {
                                                                    Ok(_) => learned.restart(),
                                                                    Err(e) => err.set(Some(e)),
                                                                }
                                                            });
                                                        },
                                                        "Forget"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "actions",
                        if confirming_clear() {
                            span { class: "muted", "Forget all {total} learned examples? " }
                            button {
                                class: "danger",
                                onclick: move |_| {
                                    spawn(async move {
                                        err.set(None);
                                        match api::op("tasks.picker.forget", json!({ "all": true })).await {
                                            Ok(_) => {
                                                confirming_clear.set(false);
                                                learned.restart();
                                            }
                                            Err(e) => err.set(Some(e)),
                                        }
                                    });
                                },
                                "Yes, clear all"
                            }
                            " "
                            button { class: "plain", onclick: move |_| confirming_clear.set(false), "Cancel" }
                        } else {
                            button { class: "plain danger", onclick: move |_| confirming_clear.set(true), "Clear learned examples" }
                        }
                    }
                }
            })}
        }
    }
}

/// A task's state, in a word.
fn status(task: &Value) -> String {
    if task["blocked"] == true {
        return "blocked".into();
    }
    if task["gate_unconfirmed"] == true {
        return "confirm its gate".into();
    }
    if !task["question"].is_null() {
        return "asks".into();
    }
    if !task["running_on"].is_null() {
        return "running".into();
    }
    match (task["status"].as_str(), task["pick"]["state"].as_str()) {
        (Some(s), _) => s.to_string(),
        (None, Some("needs_choice")) => "choose its assignment".into(),
        (None, Some("offered")) => "offered".into(),
        _ => "waiting".into(),
    }
}

/// The harness of an assignment that is a model alone, answering in one reply.
const ALONE: &str = "alone";

/// Where choosing the assignment of a task that has not ended stands, in words.
fn pick_said(task: &Value) -> Option<String> {
    let pick = &task["pick"];
    let assignment = |w: &Value| {
        if text(w, "harness") == ALONE {
            format!("{} alone on {}", text(w, "model"), text(w, "worker"))
        } else {
            format!(
                "{} on {} on {}",
                text(w, "harness"),
                text(w, "model"),
                text(w, "worker")
            )
        }
    };
    Some(match pick["state"].as_str()? {
        "undecided" => match pick["why"].as_str() {
            Some(why) => format!("Its assignment is not chosen yet: {why}."),
            None => "The hub's decision model is to choose its assignment.".into(),
        },
        "decided" => "Its assignment is chosen; it waits for one to be free.".into(),
        "offered" => format!("It is offered to {}.", assignment(&pick["assignment"])),
        "needs_choice" => format!(
            "The decision model was not sure ({}): choose its assignment.",
            text(pick, "why")
        ),
        _ => return None,
    })
}

/// Is the task over, so nothing more is done to it?
fn finished(task: &Value) -> bool {
    matches!(status(task).as_str(), "done" | "failed" | "cancelled")
}

#[component]
pub fn ProjectTasks(project: String) -> Element {
    let shown = project.clone();
    let mut tasks = use_resource(move || {
        let project = shown.clone();
        async move { api::op("task.list", json!({ "project": project })).await }
    });
    rsx! {
        p { class: "crumbs", Link { to: Route::Projects {}, "Tasks" } " / {project}" }
        h1 { "{project}" }
        {loaded(&tasks.read(), |out| {
            let list = out["tasks"].as_array().cloned().unwrap_or_default();
            rsx! {
                table {
                    thead { tr { th { "Task" } th { "Title" } th { "State" } } }
                    tbody {
                        for task in list {
                            tr { key: "{text(&task[\"ticket\"], \"id\")}",
                                td {
                                    Link {
                                        to: Route::TaskPage {
                                            project: project.clone(),
                                            id: text(&task["ticket"], "id"),
                                        },
                                        "{text(&task[\"ticket\"], \"id\")}"
                                    }
                                }
                                td { "{text(&task[\"ticket\"], \"title\")}" }
                                td { span { class: "state {status(&task)}", "{status(&task)}" } }
                            }
                        }
                    }
                }
            }
        })}
        h2 { "New task in {project}" }
        OpForm {
            op: "task.create",
            fixed: vec![("project".to_string(), json!(project))],
            more: task_more(),
            labels: task_labels(),
            submit: "Make the task",
            clear: true,
            on_done: move |_| tasks.restart(),
        }
    }
}

#[component]
pub fn TaskPage(project: String, id: String) -> Element {
    let (p, i) = (project.clone(), id.clone());
    let mut task = use_resource(move || {
        let (project, id) = (p.clone(), i.clone());
        async move { api::op("task.show", json!({ "project": project, "id": id })).await }
    });
    let on_task = vec![
        ("project".to_string(), json!(project)),
        ("id".to_string(), json!(id)),
    ];
    let nav = navigator();
    let gone = project.clone();
    rsx! {
        p { class: "crumbs",
            Link { to: Route::Projects {}, "Tasks" }
            " / "
            Link { to: Route::ProjectTasks { project: project.clone() }, "{project}" }
            " / {id}"
        }
        {loaded(&task.read(), |out| {
            let detail = &out["task"];
            let shown = if detail["task"].is_null() { detail } else { &detail["task"] };
            let ticket = &shown["ticket"];
            let question = text(shown, "question");
            let over = finished(shown);
            let gate_said = match ticket["gate"]["command"].as_str() {
                Some(command) => format!("Its work must pass `{command}`."),
                None => "None: its work is done when the run says so.".into(),
            };
            let unconfirmed = shown["gate_unconfirmed"] == true;
            let picked = if over || !shown["running_on"].is_null() { None } else { pick_said(shown) };
            let choosing = shown["pick"]["state"] == "needs_choice";
            let ranked: Vec<(String, String, String, String)> = shown["decision"]["ranked"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| {
                    let w = &r["assignment"];
                    (
                        text(w, "worker"),
                        text(w, "harness"),
                        text(w, "model"),
                        format!("{:.2}", r["probability"].as_f64().unwrap_or(0.0)),
                    )
                })
                .collect();
            let moves: Vec<String> = shown["moves"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|m| format!("{} gave it to {} on {}, as {}.", text(m, "from"), text(m, "to"), text(m, "at"), text(m, "was")))
                .collect();
            rsx! {
                h1 { "{text(ticket, \"title\")}" }
                p { class: "muted",
                    span { class: "state {status(shown)}", "{status(shown)}" }
                    " {id}"
                }
                for moved in moves {
                    p { class: "muted", "{moved}" }
                }
                if let Some(said) = picked.filter(|_| !choosing) {
                    p { class: "muted", "{said}" }
                }
                if choosing {
                    section { class: "panel notice",
                        p { {pick_said(shown).unwrap_or_default()} }
                        p { class: "muted small", "Your choice is saved so the task picker learns from it." }
                        table {
                            thead { tr { th { "Worker" } th { "Harness" } th { "Model" } th { "Likely" } th {} } }
                            tbody {
                                for (worker, harness, model, p) in ranked {
                                    tr { key: "{worker}/{harness}/{model}",
                                        td { "{worker}" }
                                        td { if harness == ALONE { "none: the model alone" } else { "{harness}" } }
                                        td { code { "{model}" } }
                                        td { "{p}" }
                                        td { class: "end",
                                            OpForm {
                                                op: "task.choose",
                                                fixed: {
                                                    let mut f = on_task.clone();
                                                    f.push(("worker".to_string(), json!(worker)));
                                                    f.push(("harness".to_string(), json!(harness)));
                                                    f.push(("model".to_string(), json!(model)));
                                                    f
                                                },
                                                submit: "Choose",
                                                quiet: true,
                                                on_done: move |_| task.restart(),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if unconfirmed {
                    section { class: "panel notice",
                        p {
                            strong { "Someone else wrote its gate. " }
                            "Your workers run `{text(&ticket[\"gate\"], \"command\")}` on your computers once you confirm it; change or clear it below instead if you would rather."
                        }
                        OpForm {
                            op: "task.confirm-gate",
                            fixed: on_task.clone(),
                            submit: "Confirm the gate",
                            on_done: move |_| task.restart(),
                        }
                    }
                }
                if !question.is_empty() {
                    section { class: "panel notice",
                        p { strong { "It asks: " } "{question}" }
                        OpForm {
                            op: "task.answer",
                            fixed: on_task.clone(),
                            labels: vec![label("text", "your answer")],
                            submit: "Answer",
                            on_done: move |_| task.restart(),
                        }
                    }
                }
                pre { class: "text", "{text(ticket, \"text\")}" }
                if shown["decision"].is_object() {
                    details {
                        summary {
                            "Picker decision"
                            if !text(&shown["decision"], "by").is_empty() {
                                " ({text(&shown[\"decision\"], \"by\")})"
                            }
                            if shown["decision"]["picked_by_person"].is_object() {
                                " · chosen by person"
                            }
                        }
                        {
                            let d = &shown["decision"];
                            let ans = d["answers"].as_array().cloned().unwrap_or_default();
                            rsx! {
                                if !ans.is_empty() {
                                    ul { class: "list",
                                        for a in ans {
                                            {
                                                let prob = a["probability"]
                                                    .as_f64()
                                                    .map(|p| format!("{p:.2}"))
                                                    .unwrap_or_default();
                                                rsx! {
                                                    li { key: "{text(&a, \"question\")}",
                                                        strong { "{text(&a, \"question\")}" }
                                                        ": {text(&a, \"answer\")} "
                                                        span { class: "muted small", "({prob})" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if !over {
                    div { class: "columns",
                        section { class: "panel",
                            h2 { "Its gate" }
                            p { class: "muted", "{gate_said}" }
                            OpForm {
                                op: "task.gate",
                                fixed: on_task.clone(),
                                labels: gate_labels(),
                                values: vec![
                                    value("gate", text(&ticket["gate"], "command")),
                                    value("gate_timeout_seconds", text(&ticket["gate"], "timeout_seconds")),
                                    value("gate_attempts", text(&ticket["gate"], "attempts")),
                                ],
                                submit: "Save the gate",
                                on_done: move |_| task.restart(),
                            }
                        }
                        section { class: "panel",
                            h2 { "Give it to someone" }
                            p { class: "muted", "Their workers take it, once they confirm its gate. Not while it runs." }
                            OpForm {
                                op: "task.reassign",
                                fixed: on_task.clone(),
                                labels: vec![label("to", "their account's name")],
                                submit: "Give the task",
                                confirm: "Give {id} away? It becomes theirs, and leaves your tasks.",
                                on_done: move |_| { nav.push(Route::ProjectTasks { project: gone.clone() }); },
                            }
                        }
                        section { class: "panel",
                            h2 { "Cancel it" }
                            p { class: "muted", "Before it starts; or its worker stops it." }
                            OpForm {
                                op: "task.cancel",
                                fixed: on_task.clone(),
                                submit: "Cancel the task",
                                danger: true,
                                confirm: "Cancel {id}? A run working on it stops.",
                                on_done: move |_| task.restart(),
                            }
                        }
                    }
                }
                details {
                    summary { "Everything the hub keeps of it" }
                    Json { value: detail.clone() }
                }
            }
        })}
    }
}

#[component]
pub fn Workers() -> Element {
    let mut workers = use_op("worker.list");
    let me = me();
    let mut joining = use_signal(|| None::<Value>);
    let mut join_error = use_signal(|| None::<Failure>);
    let mut making = use_signal(|| false);
    let make_code = move |_| {
        spawn(async move {
            making.set(true);
            join_error.set(None);
            match api::op("me.join-code", json!({})).await {
                Ok(out) => joining.set(Some(out)),
                Err(e) => join_error.set(Some(e)),
            }
            making.set(false);
        });
    };
    let hub_ws = |out: &Value| -> String {
        match api::browser_ws() {
            Some(ws) if ws.starts_with("wss://") => ws,
            Some(ws) => {
                let from_hub = text(out, "hub");
                if from_hub.is_empty() { ws } else { from_hub }
            }
            None => text(out, "hub"),
        }
    };
    rsx! {
        div { class: "head",
            h1 { "Workers" }
            button { class: "small plain", onclick: move |_| workers.restart(), "Refresh" }
        }
        p { class: "muted",
            "Only your workers connected now are listed: the hub keeps none of a worker's settings or keys, and a disconnected worker must be started or changed on its computer."
        }
        {loaded(&workers.read(), |out| {
            let hub_version = text(out, "hub_version");
            let list = out["workers"].as_array().cloned().unwrap_or_default();
            rsx! {
                if list.is_empty() {
                    p { class: "muted",
                        "No worker that works for you is connected yet. Use \"Add a worker machine\" below to connect one."
                    }
                }
                for worker in list {
                    {
                        let full = text(&worker, "worker");
                        let short = full.split_once('/').map_or(full.as_str(), |(_, n)| n).to_string();
                        let version = text(&worker, "version");
                        let differs = !version.is_empty() && !hub_version.is_empty() && version != hub_version;
                        let paused = worker["paused"] == true;
                        let pause_note = text(&worker, "pause_note");
                        let shared = worker["models"].as_array().cloned().unwrap_or_default();
                        rsx! {
                            section { class: "card", key: "{full}",
                                div { class: "head",
                                    h2 {
                                        Link { to: Route::WorkerPage { name: short.clone() }, "{full}" }
                                    }
                                    span { class: "muted",
                                        if !version.is_empty() {
                                            "v{version}"
                                        }
                                        if differs {
                                            " (hub is v{hub_version})"
                                        }
                                        if paused {
                                            " · "
                                            span { class: "state pending", "paused" }
                                        }
                                    }
                                }
                                if paused {
                                    p { class: "notice",
                                        if pause_note.is_empty() {
                                            "Paused: takes no new task. Runs already going finish, and shared models stay shared."
                                        } else {
                                            "Paused ({pause_note}): takes no new task. Runs already going finish, and shared models stay shared."
                                        }
                                    }
                                }
                                if worker["harnesses"].as_array().is_none_or(|h| h.is_empty())
                                    && worker["alone"].as_array().is_none_or(|a| a.is_empty())
                                {
                                    p { class: "muted", "It runs no task: it has no harness with a model it can drive, and no LLM in its ANN pool." }
                                }
                                ul {
                                    for harness in worker["harnesses"].as_array().cloned().unwrap_or_default() {
                                        li { key: "{text(&harness, \"harness\")}",
                                            strong { "{text(&harness, \"harness\")}" }
                                            {runs(&worker, &harness)}
                                            " on "
                                            {harness["models"].as_array().cloned().unwrap_or_default().iter().map(assignment).collect::<Vec<_>>().join(", ")}
                                        }
                                    }
                                    if let Some(alone) = worker["alone"].as_array().filter(|a| !a.is_empty()) {
                                        li {
                                            strong { "answering alone" }
                                            ", for a task that only needs an answer: "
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
                                p {
                                    Link { to: Route::WorkerPage { name: short }, "Manage this worker" }
                                }
                            }
                        }
                    }
                }
            }
        })}
        section { class: "panel",
            h2 { "Add a worker machine" }
            p { class: "muted",
                "Makes a single-use join code for your account, shown once and good for 24 hours. The hub keeps only its hash and nothing of the computer."
            }
            button { disabled: making(), onclick: make_code,
                if making() { "Making code…" } else { "Add a worker machine" }
            }
            if let Some(e) = join_error.read().as_ref() {
                p { class: "error", "{e}" }
            }
            if let Some(out) = joining.read().as_ref() {
                {
                    let code = text(out, "code");
                    let url = hub_ws(out);
                    let user = me.name();
                    let cli = format!("ensemble-worker join {url} {code}\nensemble-worker serve");
                    let nixos = format!(
                        "services.ensemble.worker = {{\n  enable = true;\n  user = \"{user}\";\n}};\n# Then, as {user}:\n# ensemble-worker join {url} {code}"
                    );
                    let hm = format!(
                        "services.ensemble.worker.enable = true;\n# Then:\n# ensemble-worker join {url} {code}"
                    );
                    rsx! {
                        div { class: "notice",
                            p { strong { "Join code (shown once): " } code { "{code}" } }
                            p { "Run on the computer:" }
                            pre { class: "text", "{cli}" }
                            details {
                                summary { "Or with the NixOS module" }
                                pre { class: "text", "{nixos}" }
                            }
                            details {
                                summary { "Or with the Home Manager module" }
                                pre { class: "text", "{hm}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn Account() -> Element {
    let me = me();
    let mut tokens = use_op("me.tokens");
    let mine = lookup::strings(&me.0["permissions"]);
    rsx! {
        h1 { "{me.name()}" }
        p { class: "muted",
            "Role {text(&me.0, \"role\")}; in the tracker, {text(&me.0, \"tracker_name\")}."
        }
        crate::people::MyProfileAndIdentities {}
        h2 { "Access tokens" }
        p { class: "muted",
            "For your agents (as the API key of the hub's MCP), workers and scripts. Each is shown once."
        }
        {loaded(&tokens.read(), |out| {
            let list = out["tokens"].as_array().cloned().unwrap_or_default();
            rsx! {
                table {
                    thead { tr { th { "Name" } th { "May" } th { "Made" } th { "Expires" } th {} } }
                    tbody {
                        for token in list {
                            TokenRow { key: "{text(&token, \"id\")}", token: token.clone(), on_revoked: move |_| tokens.restart() }
                        }
                    }
                }
            }
        })}
        div { class: "columns",
            section { class: "panel",
                h3 { "New token" }
                OpForm {
                    op: "me.token",
                    picks: vec![Pick::only("scopes", mine.clone())],
                    labels: vec![
                        label("scopes", "may (none: all your role may)"),
                        label("expires_days", "expires in days"),
                    ],
                    submit: "Make a token",
                    clear: true,
                    on_done: move |_| tokens.restart(),
                }
            }
            section { class: "panel",
                h3 { "Join code" }
                p { class: "muted", "Signs one client in, such as a worker, within 24 hours." }
                OpForm { op: "me.join-code", submit: "Make a join code" }
            }
        }
        div { class: "columns",
            section { class: "panel",
                h3 { "Password" }
                OpForm {
                    op: "me.password",
                    repeat: vec!["new".to_string()],
                    labels: vec![label("current", "current password"), label("new", "new password")],
                    submit: "Change the password",
                    clear: true,
                }
            }
            section { class: "panel",
                h3 { "Tracker name" }
                OpForm {
                    op: "me.tracker",
                    values: vec![value("tracker_user", text(&me.0, "tracker_user"))],
                    labels: vec![label("tracker_user", "you in the tracker")],
                    submit: "Save",
                    saved: true,
                }
            }
        }
    }
}

#[component]
fn TokenRow(token: Value, on_revoked: EventHandler<()>) -> Element {
    let id = text(&token, "id");
    let name = text(&token, "name");
    let mut failure = use_signal(|| None::<Failure>);
    let mut asking = use_signal(|| false);
    let revoke = move |_| {
        let id = id.clone();
        spawn(async move {
            match api::op("me.revoke", json!({ "id": id })).await {
                Ok(_) => on_revoked.call(()),
                Err(e) => failure.set(Some(e)),
            }
        });
    };
    let scopes = token["scopes"]
        .as_array()
        .map(|s| {
            s.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_else(|| "all its role may".into());
    let expires = match text(&token, "expires") {
        e if e.is_empty() => "never".to_string(),
        e => when(&e),
    };
    rsx! {
        tr {
            td { "{name}" }
            td { "{scopes}" }
            td { "{when(&text(&token, \"made\"))}" }
            td { "{expires}" }
            td { class: "end",
                if asking() {
                    span { class: "muted", "Revoke {name}? " }
                    button { class: "link danger", onclick: revoke, "Yes" }
                    " "
                    button { class: "link", onclick: move |_| asking.set(false), "No" }
                } else {
                    button { class: "link danger", onclick: move |_| asking.set(true), "Revoke" }
                }
                if let Some(f) = failure.read().as_ref() {
                    span { class: "error", " {f}" }
                }
            }
        }
    }
}

#[component]
pub fn Users() -> Element {
    let mut users = use_op("user.list");
    let roles = use_op("role.list");
    let known = lookup::roles(&roles);
    rsx! {
        h1 { "Users" }
        {loaded(&users.read(), |out| {
            let list = out["users"].as_array().cloned().unwrap_or_default();
            let waiting: Vec<Value> = list.iter().filter(|u| u["status"] == "pending").cloned().collect();
            rsx! {
                if !waiting.is_empty() {
                    section { class: "panel notice",
                        h2 { "Sign-ups waiting" }
                        for user in waiting {
                            Waiting {
                                key: "{text(&user, \"name\")}",
                                name: text(&user, "name"),
                                roles: known.clone(),
                                on_done: move |_| users.restart(),
                            }
                        }
                    }
                }
                table {
                    thead { tr { th { "Name" } th { "Role" } th { "Status" } th { "Tokens" } th { "Since" } } }
                    tbody {
                        for user in list {
                            tr { key: "{text(&user, \"name\")}",
                                td { Link { to: Route::UserPage { name: text(&user, "name") }, "{text(&user, \"name\")}" } }
                                td { "{text(&user, \"role\")}" }
                                td { span { class: "state {text(&user, \"status\")}", "{text(&user, \"status\")}" } }
                                td { "{text(&user, \"tokens\")}" }
                                td { "{when(&text(&user, \"registered\"))}" }
                            }
                        }
                    }
                }
            }
        })}
        section { class: "panel",
            h2 { "Add a user" }
            OpForm {
                op: "user.add",
                picks: vec![lookup::role_pick("role", &known)],
                repeat: vec!["password".to_string()],
                submit: "Add",
                clear: true,
                on_done: move |_| users.restart(),
            }
            p { class: "muted",
                "What each role may do is in "
                Link { to: Route::SettingsPage { section: "roles".into() }, "Settings, Roles" }
                "."
            }
        }
    }
}

/// A sign-up waiting for an admin: let in with a role, or turned down.
#[component]
fn Waiting(name: String, roles: Vec<(String, Vec<String>)>, on_done: EventHandler<()>) -> Element {
    let named = vec![("name".to_string(), json!(name))];
    rsx! {
        div { class: "columns",
            div {
                h3 { "{name}" }
                OpForm {
                    op: "user.approve",
                    fixed: named.clone(),
                    picks: vec![lookup::role_pick("role", &roles)],
                    submit: "Let in",
                    on_done: move |_| on_done.call(()),
                }
            }
            div {
                h3 { "\u{a0}" }
                OpForm {
                    op: "user.remove",
                    fixed: named.clone(),
                    submit: "Turn down",
                    danger: true,
                    confirm: "Turn down {name}'s sign-up?",
                    on_done: move |_| on_done.call(()),
                }
            }
        }
    }
}

#[component]
pub fn UserPage(name: String) -> Element {
    let shown = name.clone();
    let mut user = use_resource(move || {
        let name = shown.clone();
        async move { api::op("user.show", json!({ "name": name })).await }
    });
    let roles = use_op("role.list");
    let known = lookup::roles(&roles);
    let catalog = use_context::<crate::form::Catalog>();
    let nav = navigator();
    let me = me();
    let named = vec![("name".to_string(), json!(name))];
    let yourself = me.name() == name;
    rsx! {
        p { class: "crumbs", Link { to: Route::Users {}, "Users" } " / {name}" }
        h1 { "{name}" }
        {loaded(&user.read(), |out| {
            let pending = out["status"] == "pending";
            let tracker = match text(out, "tracker_user") {
                t if t.is_empty() => format!("{} (its own name)", text(out, "tracker_name")),
                t => t,
            };
            rsx! {
                dl { class: "facts",
                    dt { "Role" } dd { "{text(out, \"role\")}" }
                    dt { "Status" } dd { span { class: "state {text(out, \"status\")}", "{text(out, \"status\")}" } }
                    dt { "Since" } dd { "{when(&text(out, \"registered\"))}" }
                    dt { "Password" } dd { if out["has_password"] == true { "set" } else { "none: signs in with a token" } }
                    dt { "Tokens" } dd { "{text(out, \"tokens\")}" }
                    dt { "In the tracker" } dd { "{tracker}" }
                    if !text(out, "display_name").is_empty() {
                        dt { "Display name" } dd { "{text(out, \"display_name\")}" }
                    }
                    if !text(out, "about").is_empty() {
                        dt { "Works on" } dd { "{text(out, \"about\")}" }
                    }
                }
                if !pending {
                    crate::people::AdminPersonPanel {
                        name: name.clone(),
                        out: out.clone(),
                        on_changed: move |_| user.restart(),
                    }
                }
                div { class: "grid",
                    if pending {
                        section { class: "panel",
                            h3 { "Let in" }
                            OpForm {
                                op: "user.approve",
                                fixed: named.clone(),
                                picks: vec![lookup::role_pick("role", &known)],
                                submit: "Let in",
                                on_done: move |_| user.restart(),
                            }
                        }
                    } else {
                        section { class: "panel",
                            h3 { "Role" }
                            OpForm {
                                op: "user.role",
                                fixed: named.clone(),
                                picks: vec![lookup::role_pick("role", &known)],
                                values: vec![value("role", text(out, "role"))],
                                submit: "Change the role",
                                confirm: if yourself { Some("Change your own role? You may lose what lets you change it back.".to_string()) } else { None },
                                saved: true,
                                on_done: move |_| user.restart(),
                            }
                        }
                        section { class: "panel",
                            h3 { "Password" }
                            OpForm {
                                op: "user.password",
                                fixed: named.clone(),
                                repeat: vec!["password".to_string()],
                                labels: vec![label("password", "new password")],
                                submit: "Set the password",
                                clear: true,
                                saved: true,
                                on_done: move |_| user.restart(),
                            }
                        }
                        section { class: "panel",
                            h3 { "Name in the tracker" }
                            OpForm {
                                op: "user.tracker",
                                fixed: named.clone(),
                                values: vec![value("tracker_user", text(out, "tracker_user"))],
                                labels: vec![label("tracker_user", "name in the tracker")],
                                submit: "Save",
                                saved: true,
                                on_done: move |_| user.restart(),
                            }
                        }
                        section { class: "panel",
                            h3 { "Sign a client in" }
                            p { class: "muted", "A token, or a join code for a worker. Each is shown once." }
                            OpForm { op: "user.token", fixed: named.clone(), submit: "Make a token", on_done: move |_| user.restart() }
                            OpForm { op: "user.join-code", fixed: named.clone(), submit: "Make a join code" }
                        }
                    }
                }
                section { class: "panel danger-zone",
                    h3 { "Danger zone" }
                    div { class: "columns",
                        if !pending {
                            OpForm {
                                op: "user.revoke",
                                fixed: named.clone(),
                                submit: "Revoke every token",
                                danger: true,
                                confirm: "Revoke all {name}'s tokens? Their agents and workers are signed out.",
                                on_done: move |_| user.restart(),
                            }
                        }
                        if may_run(&catalog, "user.remove") {
                            OpForm {
                                op: "user.remove",
                                fixed: named.clone(),
                                submit: if pending { "Turn down" } else { "Remove the account" },
                                danger: true,
                                confirm: if yourself {
                                    "Remove your own account? You are signed out for good.".to_string()
                                } else {
                                    format!("Remove {name}? This cannot be undone.")
                                },
                                quiet: true,
                                on_done: move |_| { nav.push(Route::Users {}); },
                            }
                        }
                    }
                }
            }
        })}
    }
}

//! The hub's settings, a section each, with what each is now: the hub and
//! its logins and sign-ups, the roles, the ANN pool (its providers and their
//! models), the knowledge base's models and intake filter, the task
//! tracker's integrations and task picker, and who changed what.
//! Each change is an operation's form, filled in with the setting as it is.
//! An operation of the settings no section shows has a page of its own, so a
//! new one is reached before a section shows it.

use crate::Route;
use crate::api::{self, Failure};
use crate::form::{Catalog, Json, OpForm, Pick, When};
use crate::lookup::{self, PERMISSIONS, use_op};
use crate::pages::{label, loaded, text, value, when};
use dioxus::prelude::*;
use serde_json::{Value, json};

/// The sections, by their paths, with their titles.
const SECTIONS: &[(&str, &str)] = &[
    ("general", "Hub and logins"),
    ("roles", "Roles"),
    ("models", "Models"),
    ("knowledge", "Knowledge base"),
    ("integrations", "Tracker integrations"),
    ("connectors", "Connectors"),
    ("picker", "Task picker"),
    ("history", "History"),
    ("other", "Other operations"),
];

/// The operations a section shows, or another page does.
const SHOWN: &[&str] = &[
    "settings.show",
    "settings.history",
    "settings.owner",
    "settings.sessions",
    "settings.lockout",
    "registration.set",
    "role.list",
    "role.set",
    "role.remove",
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
    "worker.models",
    "worker.list",
    "worker.operations",
    "worker.operate",
    "knowledge.models",
    "knowledge.embedding",
    "knowledge.recall",
    "knowledge.share",
    "knowledge.find",
    "knowledge.notes",
    "knowledge.note",
    "knowledge.reviews",
    "knowledge.review",
    "knowledge.review-dismiss",
    "knowledge.intake-filter",
    "knowledge.try-intake",
    "knowledge.remote",
    "tasks.tracker.list",
    "tasks.tracker.add",
    "tasks.tracker.remove",
    "tasks.picker.show",
    "tasks.picker.set",
    "tasks.picker.question",
    "tasks.picker.remove-question",
    "tasks.picker.template",
    "tasks.picker.learning",
    "tasks.picker.forget",
    "connector.list",
    "connector.add",
    "connector.set",
    "connector.secret",
    "connector.remove",
    "connector.available",
    "connector.notify",
    "connector.notices",
    "people.list",
    "people.show",
    "people.profile",
    "people.identity.add",
    "people.identity.confirm",
    "people.identity.remove",
];

/// The groups of operations that are settings.
const GROUPS: &[&str] = &[
    "settings",
    "registration",
    "role",
    "model",
    "worker",
    "knowledge",
    "provider",
    "tasks",
    "connector",
];

/// The hub's settings, as `settings.show` says, for every section: a type of
/// its own, as the context of the page, apart from the [`Catalog`].
type Shown = Resource<Result<Value, Failure>>;

#[derive(Clone, Copy)]
struct Kept(Shown);

#[component]
pub fn Settings() -> Element {
    rsx! { SettingsPage { section: "general" } }
}

#[component]
pub fn SettingsPage(section: String) -> Element {
    let shown: Shown = use_op("settings.show");
    use_context_provider(|| Kept(shown));
    let title = SECTIONS
        .iter()
        .find(|(s, _)| *s == section)
        .map(|(_, t)| *t)
        .unwrap_or("Not found");
    rsx! {
        div { class: "settings",
            nav { class: "side",
                h1 { "Settings" }
                for (path, name) in SECTIONS.iter().copied() {
                    Link {
                        key: "{path}",
                        class: if path == section { "active" } else { "" },
                        to: Route::SettingsPage { section: path.into() },
                        "{name}"
                    }
                }
            }
            div { class: "section",
                h2 { class: "title", "{title}" }
                match section.as_str() {
                    "general" => rsx! { General {} },
                    "roles" => rsx! { Roles {} },
                    "models" => rsx! { Models {} },
                    "knowledge" => rsx! { KnowledgeModels {} IntakeFilter {} VaultRemote {} },
                    "integrations" => rsx! { Integrations {} },
                    "connectors" => rsx! { Connectors {} },
                    "picker" => rsx! { Picker {} },
                    "history" => rsx! { History {} },
                    "other" => rsx! { Other {} },
                    _ => rsx! { p { "There is no such section." } },
                }
            }
        }
    }
}

/// The settings as they are, and how to have them read again once one
/// changed.
fn settings() -> (Shown, Option<Value>) {
    let Kept(shown) = use_context::<Kept>();
    let now = match &*shown.read() {
        Some(Ok(out)) => Some(out["settings"].clone()),
        _ => None,
    };
    (shown, now)
}

/// What a section shows while the settings load, or once they failed.
fn waiting(shown: &Shown) -> Element {
    match &*shown.read() {
        Some(Err(e)) => rsx! { p { class: "error", "{e}" } },
        _ => rsx! { p { class: "loading", "Loading…" } },
    }
}

/// Models as a list of `<provider>:<model>`, one per line, from the settings'
/// `[{provider, model}]`.
fn model_lines(tried: &Value) -> String {
    tried
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| format!("{}:{}", text(m, "provider"), text(m, "model")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The words for what is done when no model can be used.
fn when_none(fail: &str) -> Pick {
    Pick::named(
        "when_none",
        &[("wait", "Wait and try again"), ("fail", fail)],
    )
}

#[component]
fn General() -> Element {
    let (mut shown, now) = settings();
    let Some(now) = now else {
        return waiting(&shown);
    };
    let registration = &now["registration"];
    rsx! {
        section { class: "panel",
            h3 { "The hub" }
            OpForm {
                op: "settings.owner",
                values: vec![value("name", text(&now, "owner"))],
                labels: vec![label("name", "name")],
                submit: "Save",
                saved: true,
                on_done: move |_| shown.restart(),
            }
        }
        section { class: "panel",
            h3 { "Logins" }
            OpForm {
                op: "settings.sessions",
                values: vec![value("hours", text(&now, "session_hours"))],
                labels: vec![label("hours", "a login lasts, in hours")],
                submit: "Save",
                saved: true,
                on_done: move |_| shown.restart(),
            }
            OpForm {
                op: "settings.lockout",
                values: vec![
                    value("failures", text(&now, "lockout_failures")),
                    value("minutes", text(&now, "lockout_minutes")),
                ],
                labels: vec![label("failures", "failed logins before a name is refused"), label("minutes", "refused for, in minutes")],
                submit: "Save",
                saved: true,
                on_done: move |_| shown.restart(),
            }
        }
        section { class: "panel",
            h3 { "Sign-ups" }
            OpForm {
                op: "registration.set",
                values: vec![
                    value("type", text(registration, "type")),
                    value("max_pending", text(registration, "max_pending")),
                ],
                picks: vec![Pick::named("type", &[
                    ("closed", "Closed: only an admin adds people"),
                    ("approval", "Open: anyone signs up, and an admin lets them in"),
                ])],
                when: vec![When::new("max_pending", "type", &["approval"])],
                labels: vec![label("type", "who may sign up"), label("max_pending", "most sign-ups waiting at once")],
                submit: "Save",
                saved: true,
                on_done: move |_| shown.restart(),
            }
        }
    }
}

#[component]
fn Roles() -> Element {
    let mut roles = use_op("role.list");
    let users = use_op("user.list");
    let (mut shown, _) = settings();
    let held = |role: &str| -> usize {
        match &*users.read() {
            Some(Ok(out)) => out["users"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|u| u["role"] == role)
                .count(),
            _ => 0,
        }
    };
    let mut changed = move || {
        roles.restart();
        shown.restart();
    };
    rsx! {
        p { class: "muted", "What each role may do. An account has one role; a token may do less than its account's role." }
        {loaded(&roles.read(), |_| {
            let list = lookup::roles(&roles);
            rsx! {
                div { class: "scroll",
                    table { class: "matrix",
                        thead {
                            tr {
                                th { "Role" }
                                for (p, about) in PERMISSIONS.iter().copied() {
                                    th { key: "{p}", title: "{about}", "{p}" }
                                }
                                th { "Accounts" }
                                th {}
                            }
                        }
                        tbody {
                            for (name, may) in list {
                                RoleRow {
                                    key: "{name}",
                                    name: name.clone(),
                                    may,
                                    accounts: held(&name),
                                    on_changed: move |_| changed(),
                                }
                            }
                        }
                    }
                }
            }
        })}
        dl { class: "legend",
            for (p, about) in PERMISSIONS.iter().copied() {
                div { key: "{p}",
                    dt { "{p}" }
                    dd { "{about}" }
                }
            }
        }
        section { class: "panel",
            h3 { "New role" }
            OpForm {
                op: "role.set",
                labels: vec![label("permissions", "may")],
                submit: "Make the role",
                clear: true,
                on_done: move |_| changed(),
            }
        }
    }
}

/// A role, with a box for each permission: saved once changed.
#[component]
fn RoleRow(
    name: String,
    may: Vec<String>,
    accounts: usize,
    on_changed: EventHandler<()>,
) -> Element {
    let first = may.clone();
    let mut chosen = use_signal(|| may.clone());
    let mut failure = use_signal(|| None::<Failure>);
    let mut asking = use_signal(|| false);
    let mut busy = use_signal(|| false);
    // Kept in the order of the permissions.
    let now: Vec<String> = PERMISSIONS
        .iter()
        .map(|(p, _)| p.to_string())
        .filter(|p| chosen.read().contains(p))
        .collect();
    let mut sorted = first.clone();
    sorted.sort();
    let mut also = now.clone();
    also.sort();
    let dirty = sorted != also;
    let save = {
        let (name, now) = (name.clone(), now.clone());
        move |_| {
            let (name, now) = (name.clone(), now.clone());
            spawn(async move {
                busy.set(true);
                failure.set(None);
                match api::op("role.set", json!({ "name": name, "permissions": now })).await {
                    Ok(_) => on_changed.call(()),
                    Err(e) => failure.set(Some(e)),
                }
                busy.set(false);
            });
        }
    };
    let remove = {
        let name = name.clone();
        move |_| {
            let name = name.clone();
            spawn(async move {
                match api::op("role.remove", json!({ "name": name })).await {
                    Ok(_) => on_changed.call(()),
                    Err(e) => failure.set(Some(e)),
                }
                asking.set(false);
            });
        }
    };
    rsx! {
        tr { class: if dirty { "dirty" } else { "" },
            td { strong { "{name}" } }
            for (p, about) in PERMISSIONS.iter().copied() {
                td { key: "{p}", class: "box",
                    input {
                        r#type: "checkbox",
                        title: "{name} may {about}",
                        checked: now.iter().any(|n| n == p),
                        onchange: move |e: FormEvent| {
                            let mut c = chosen.write();
                            c.retain(|x| x != p);
                            if e.checked() {
                                c.push(p.to_string());
                            }
                        },
                    }
                }
            }
            td { "{accounts}" }
            td { class: "end",
                if dirty {
                    button { class: "small", disabled: busy(), onclick: save, "Save" }
                    " "
                    button { class: "small plain", onclick: move |_| chosen.set(first.clone()), "Undo" }
                } else if asking() {
                    span { class: "muted", "Remove {name}? " }
                    button { class: "link danger", onclick: remove, "Yes" }
                    " "
                    button { class: "link", onclick: move |_| asking.set(false), "No" }
                } else {
                    button {
                        class: "link danger",
                        disabled: accounts > 0,
                        title: if accounts > 0 { "Accounts have it: give them another role first" } else { "" },
                        onclick: move |_| asking.set(true),
                        "Remove"
                    }
                }
                if let Some(f) = failure.read().as_ref() {
                    div { class: "error", "{f}" }
                }
            }
        }
    }
}

/// What each type of provider is, as a person reads it.
const PROVIDER_TYPES: &[(&str, &str)] = &[
    ("openai-compatible-api", "OpenAI-compatible server"),
    ("anthropic-api", "Anthropic's API"),
    (
        "decision-api",
        "A decision model's API: TypeSafe's Jev, or Laya's laya-serve",
    ),
    (
        "worker",
        "Another worker, whose shared models are reached through the hub",
    ),
];

/// How strong an LLM is, as a person reads it.
const TIERS: &[(&str, &str)] = &[
    ("small", "Small: quick work, such as summing up"),
    ("medium", "Medium"),
    ("strong", "Strong: the hardest work"),
];

#[component]
fn Models() -> Element {
    let mut providers = use_op("provider.list");
    let mut models = use_op("model.list");
    let offered = use_op("worker.models");
    let (mut shown, _) = settings();
    let mut changed = move || {
        providers.restart();
        models.restart();
        shown.restart();
    };
    let mut workers: Vec<String> = Vec::new();
    if let Some(Ok(out)) = &*offered.read() {
        for o in out["shared"].as_array().into_iter().flatten() {
            let worker = text(o, "worker");
            if !workers.contains(&worker) {
                workers.push(worker);
            }
        }
    }
    let all_models = match &*models.read() {
        Some(Ok(out)) => out["models"].as_array().cloned().unwrap_or_default(),
        _ => Vec::new(),
    };
    let api_types = ["openai-compatible-api", "anthropic-api", "decision-api"];
    rsx! {
        p { class: "muted",
            "The hub's ANN pool: the providers of models it calls, and the models of each you added. Nothing a provider serves is in the pool until you add it. Keys are kept sealed, never in the settings."
        }
        {loaded(&providers.read(), |out| {
            let list = out["providers"].as_array().cloned().unwrap_or_default();
            rsx! {
                if list.is_empty() {
                    p { class: "muted", "No provider yet: add one below." }
                } else {
                    for s in list {
                        ProviderCard {
                            key: "{text(&s, \"name\")}",
                            provider: s.clone(),
                            models: all_models
                                .iter()
                                .filter(|m| m["provider"] == s["name"])
                                .cloned()
                                .collect::<Vec<_>>(),
                            on_changed: move |_| changed(),
                        }
                    }
                }
            }
        })}
        {loaded(&offered.read(), |out| {
            let list = out["shared"].as_array().cloned().unwrap_or_default();
            rsx! {
                if !list.is_empty() {
                    h3 { "Shared by the workers connected now" }
                    table {
                        thead { tr { th { "Worker" } th { "Models" } th { "Calls at once" } } }
                        tbody {
                            for o in list {
                                tr { key: "{text(&o, \"worker\")}/{text(&o, \"provider\")}",
                                    td { "{text(&o, \"worker\")}" }
                                    td {
                                        {o["models"]
                                            .as_array()
                                            .into_iter()
                                            .flatten()
                                            .map(|m| format!("{}:{}", text(&o, "provider"), text(m, "id")))
                                            .collect::<Vec<_>>()
                                            .join(", ")}
                                    }
                                    td { "{text(&o, \"max_concurrent\")}" }
                                }
                            }
                        }
                    }
                }
            }
        })}
        section { class: "panel",
            h3 { "Add a provider" }
            OpForm {
                op: "provider.add",
                picks: vec![
                    Pick::named("type", PROVIDER_TYPES),
                    Pick::suggest("worker", workers),
                ],
                when: vec![
                    When::new("url", "type", &api_types),
                    When::new("key", "type", &api_types),
                    When::new("key_env", "type", &api_types),
                    When::new("max_concurrent", "type", &api_types),
                    When::new("timeout", "type", &api_types),
                    When::new("worker", "type", &["worker"]),
                ],
                more: vec!["key_env".to_string(), "timeout".to_string()],
                labels: vec![
                    label("url", "URL"),
                    label("key", "API key"),
                    label("key_env", "key from a variable"),
                    label("max_concurrent", "calls it takes at once"),
                    label("timeout", "timeout, in seconds"),
                    label("no_check", "do not ask it which models it serves first"),
                ],
                submit: "Add the provider",
                clear: true,
                on_done: move |_| changed(),
            }
        }
    }
}

/// A provider: what it is, where, its key, and the models of it added; tested,
/// given a model it serves, asked again which models it serves, given a key,
/// or taken out.
#[component]
fn ProviderCard(provider: Value, models: Vec<Value>, on_changed: EventHandler<()>) -> Element {
    let name = text(&provider, "name");
    let mut served = {
        let name = name.clone();
        use_resource(move || api::op("provider.models", json!({ "name": name.clone() })))
    };
    let addable: Vec<String> = match &*served.read() {
        Some(Ok(out)) => out["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["added"] != true)
            .map(|m| text(m, "name"))
            .collect(),
        _ => Vec::new(),
    };
    let mut tested = use_signal(|| None::<Result<Value, Failure>>);
    let mut keying = use_signal(|| false);
    let kind = text(&provider, "type");
    let shown_kind = PROVIDER_TYPES
        .iter()
        .find(|(t, _)| *t == kind)
        .map(|(_, l)| l.to_string())
        .unwrap_or(kind.clone());
    let place = match text(&provider, "url") {
        u if !u.is_empty() => u,
        _ => text(&provider, "worker"),
    };
    let key = match (provider["key"] == true, text(&provider, "key_env")) {
        (_, env) if !env.is_empty() => format!("from ${env}"),
        (true, _) => "kept sealed".into(),
        (false, _) => "none".into(),
    };
    let test = {
        let name = name.clone();
        move |_| {
            let name = name.clone();
            spawn(async move {
                tested.set(None);
                let out = api::op("provider.test", json!({ "name": name })).await;
                tested.set(Some(out));
            });
        }
    };
    let named = vec![("name".to_string(), json!(name))];
    let direct = kind != "worker";
    rsx! {
        section { class: "panel provider",
            div { class: "head",
                h3 { "{name}" }
                span { class: "muted", "{shown_kind}, {place}" }
            }
            dl { class: "facts",
                if direct {
                    dt { "Key" } dd { "{key}" }
                    dt { "Calls at once" } dd { "{text(&provider, \"max_concurrent\")}" }
                }
            }
            if models.is_empty() {
                p { class: "muted", "None of its models is in the pool yet: add one below." }
            } else {
                table {
                    thead { tr { th { "Model" } th { "What it is" } th { "" } } }
                    tbody {
                        for m in models {
                            ModelRow { key: "{text(&m, \"name\")}", model: m.clone(), on_changed: move |_| on_changed.call(()) }
                        }
                    }
                }
            }
            OpForm {
                op: "model.add",
                picks: vec![Pick::suggest("model", addable), Pick::named("tier", TIERS)],
                labels: vec![
                    label("model", "model, as <provider>:<model>"),
                    label("tier", "how strong it is, for an LLM"),
                    label("context_window", "tokens of context its server runs it with"),
                    label("tools", "makes tool calls"),
                    label("abilities", "what it is good and bad at, for an LLM"),
                ],
                more: vec!["tier".to_string(), "context_window".to_string(), "tools".to_string(), "abilities".to_string()],
                submit: "Add the model",
                clear: true,
                on_done: move |_| {
                    served.restart();
                    on_changed.call(());
                },
            }
            div { class: "actions",
                button { class: "small plain", onclick: test, "Test" }
                if direct {
                    button { class: "small plain", onclick: move |_| keying.toggle(), "Change the key" }
                }
            }
            match &*tested.read() {
                Some(Ok(out)) => {
                    let row = out["providers"].get(0).cloned().unwrap_or(Value::Null);
                    match row["ok"].as_bool() {
                        Some(true) => rsx! { p { class: "ok", "Answers; serves {lookup::strings(&row[\"models\"]).join(\", \")}" } },
                        Some(false) => rsx! { p { class: "error", "{text(&row, \"error\")}" } },
                        None => rsx! { p { class: "muted", "{text(out, \"said\")}" } },
                    }
                }
                Some(Err(e)) => rsx! { p { class: "error", "{e}" } },
                None => rsx! {},
            }
            if keying() {
                OpForm {
                    op: "provider.key",
                    fixed: named.clone(),
                    labels: vec![label("key", "new API key (empty takes it out)"), label("key_env", "key from a variable")],
                    more: vec!["key_env".to_string()],
                    submit: "Save the key",
                    saved: true,
                    clear: true,
                    on_done: move |_| on_changed.call(()),
                }
            }
            OpForm {
                op: "provider.refresh",
                fixed: named.clone(),
                submit: "Ask it again which of its models it still serves",
                saved: true,
                on_done: move |_| on_changed.call(()),
            }
            OpForm {
                op: "provider.remove",
                fixed: named.clone(),
                submit: "Remove",
                danger: true,
                confirm: "Remove {name}, with the models of it added and the key kept for it? Refused while something uses one of its models.",
                quiet: true,
                on_done: move |_| on_changed.call(()),
            }
        }
    }
}

/// A model of a provider in the pool: what it is; said how strong it is, or
/// taken out.
#[component]
fn ModelRow(model: Value, on_changed: EventHandler<()>) -> Element {
    let name = text(&model, "name");
    let named = vec![("model".to_string(), json!(name))];
    let llm = text(&model, "type") == "llm";
    let mut what = match text(&model, "type").as_str() {
        "llm" => {
            let mut said = format!("LLM, {}", text(&model, "tier"));
            if let Some(n) = model["context_window"].as_u64() {
                said.push_str(&format!(", {n} tokens"));
            }
            match model["tools"].as_bool() {
                Some(true) => said.push_str(", makes tool calls"),
                Some(false) => said.push_str(", no tool calls"),
                None => {}
            }
            said
        }
        "decision" => "decision model".to_string(),
        _ => format!("embedding model, {} dimensions", text(&model, "dimensions")),
    };
    if let Some(abilities) = model["abilities"].as_str() {
        what.push_str(&format!(": {abilities}"));
    }
    if model["missing"] == true {
        what.push_str("; its provider no longer lists it");
    }
    rsx! {
        tr {
            td { "{name}" }
            td { "{what}" }
            td {
                if llm {
                        OpForm {
                            op: "model.set",
                            fixed: named.clone(),
                            values: vec![
                                value("tier", text(&model, "tier")),
                                value("abilities", text(&model, "abilities")),
                            ],
                            picks: vec![Pick::named("tier", TIERS)],
                            labels: vec![
                                label("tier", "how strong it is"),
                                label("context_window", "tokens of context its server runs it with"),
                                label("tools", "makes tool calls"),
                                label("abilities", "what it is good and bad at (empty: nothing said)"),
                            ],
                            more: vec!["context_window".to_string(), "tools".to_string()],
                            submit: "Save",
                            saved: true,
                            on_done: move |_| on_changed.call(()),
                        }
                }
                OpForm {
                    op: "model.remove",
                    fixed: named.clone(),
                    submit: "Remove",
                    danger: true,
                    confirm: "Take {name} out of the pool? Refused while something uses it.",
                    quiet: true,
                    on_done: move |_| on_changed.call(()),
                }
            }
        }
    }
}

#[component]
fn KnowledgeModels() -> Element {
    let (mut shown, now) = settings();
    let pool = use_op("model.list");
    let Some(now) = now else {
        return waiting(&shown);
    };
    let llms = lookup::pool_models(&pool, "llm");
    let embeddings = lookup::pool_models(&pool, "embedding");
    let distill = &now["distill"];
    let embed = &now["embed"];
    let embed_model = if embed.is_null() {
        String::new()
    } else {
        format!("{}:{}", text(embed, "provider"), text(embed, "model"))
    };
    let pick = |field: &str, options: &Vec<(String, String)>| Pick {
        field: field.into(),
        options: options.clone(),
        strict: false,
    };
    rsx! {
        section { class: "panel",
            h3 { "Notes" }
            p { class: "muted", "The models that turn shares into notes, tried in order." }
            OpForm {
                op: "knowledge.models",
                values: vec![
                    value("models", model_lines(&distill["try"])),
                    value("when_none", text(distill, "when_none")),
                    value("max_tokens", text(distill, "max_tokens")),
                ],
                picks: vec![pick("models", &llms), when_none("Fail the share into review/")],
                labels: vec![label("when_none", "when none can be used"), label("max_tokens", "most tokens of one answer")],
                more: vec!["max_tokens".to_string()],
                submit: "Save",
                saved: true,
                on_done: move |_| shown.restart(),
            }
        }
        section { class: "panel",
            h3 { "Finding notes by meaning" }
            OpForm {
                op: "knowledge.embedding",
                values: vec![
                    value("off", embed.is_null()),
                    value("model", embed_model),
                    value("min_similarity", if embed.is_null() { String::new() } else { text(embed, "min_similarity") }),
                ],
                picks: vec![pick("model", &embeddings)],
                when: vec![When::new("model", "off", &[""]), When::new("min_similarity", "off", &[""])],
                labels: vec![
                    label("off", "no embedding model: find notes by their words alone"),
                    label("model", "embedding model"),
                    label("min_similarity", "least similarity, 0 to 1"),
                ],
                submit: "Save",
                saved: true,
                on_done: move |_| shown.restart(),
            }
        }
        section { class: "panel",
            h3 { "Recall" }
            OpForm {
                op: "knowledge.recall",
                values: vec![
                    value("max_notes", text(&now, "recall_max_notes")),
                    value("max_chars", text(&now, "recall_max_chars")),
                ],
                labels: vec![label("max_notes", "most notes"), label("max_chars", "most characters, all notes together")],
                submit: "Save",
                saved: true,
                on_done: move |_| shown.restart(),
            }
        }
    }
}

#[component]
fn IntakeFilter() -> Element {
    let (mut shown, now) = settings();
    let pool = use_op("model.list");
    let Some(now) = now else {
        return waiting(&shown);
    };
    let models = lookup::pool_models(&pool, "llm");
    let filter = &now["intake_filter"];
    let used = &filter["models"];
    rsx! {
        section { class: "panel",
            h3 { "Intake filter" }
            p { class: "muted",
                "What arrives without anyone sharing it on purpose, such as what an integration brings in, is collected by a model, which first takes out what is confidential. Shares and task reports skip it. Without a filter, nothing may arrive that way."
            }
            OpForm {
                op: "knowledge.intake-filter",
                values: vec![
                    value("off", filter.is_null()),
                    value("models", model_lines(&used["try"])),
                    value("prompt", text(filter, "prompt")),
                    value("when_none", text(used, "when_none")),
                    value("max_tokens", text(used, "max_tokens")),
                ],
                picks: vec![
                    Pick { field: "models".into(), options: models.clone(), strict: false },
                    when_none("Drop what came in"),
                ],
                when: ["models", "prompt", "when_none", "max_tokens"]
                    .iter()
                    .map(|f| When::new(f, "off", &[""]))
                    .collect::<Vec<_>>(),
                labels: vec![
                    label("off", "no filter"),
                    label("prompt", "what is confidential"),
                    label("when_none", "when none can be used"),
                    label("max_tokens", "most tokens of one answer"),
                ],
                more: vec!["max_tokens".to_string()],
                submit: "Save",
                saved: true,
                on_done: move |_| shown.restart(),
            }
        }
        if !filter.is_null() {
            section { class: "panel",
                h3 { "Try the intake filter" }
                OpForm { op: "knowledge.try-intake", submit: "Filter this text", summary: true }
            }
        }
    }
}

#[component]
fn VaultRemote() -> Element {
    let (mut shown, now) = settings();
    let Some(now) = now else {
        return waiting(&shown);
    };
    let remote = &now["vault_remote"];
    rsx! {
        section { class: "panel",
            h3 { "Where the vault is pushed" }
            p { class: "muted",
                "The vault is plain Markdown in Git: Ensemble makes it, and it is yours to read in Obsidian or take to any other tool. After each commit, the hub pushes it, whole, to the repository named here, signing in with its computer's SSH keys or Git credential helper. Nothing is taken back from it."
            }
            p { class: "warning",
                "The whole vault goes there, with every account's private notes and shares: keep that repository as private as the hub."
            }
            OpForm {
                op: "knowledge.remote",
                values: vec![
                    value("off", remote.is_null()),
                    value("url", remote.as_str().unwrap_or_default().to_string()),
                ],
                when: vec![When::new("url", "off", &[""]), When::new("no_check", "off", &[""])],
                labels: vec![
                    label("off", "push it nowhere"),
                    label("url", "Git repository"),
                    label("no_check", "do not try to reach it now"),
                ],
                more: vec!["no_check".to_string()],
                confirm: "Every account's private notes and shares go to that repository, as everything else in the vault does. Go on?",
                submit: "Save",
                saved: true,
                on_done: move |_| shown.restart(),
            }
        }
    }
}

/// What each kind of tracker an integration reaches is, as a person reads it.
const TRACKER_TYPES: &[(&str, &str)] = &[("local_markdown", "A folder of markdown issues")];

#[component]
fn Integrations() -> Element {
    let mut integrations = use_op("tasks.tracker.list");
    let (mut shown, _) = settings();
    let mut changed = move || {
        integrations.restart();
        shown.restart();
    };
    rsx! {
        p { class: "muted", "The task tracker's integrations with trackers: issues with an integration's label become tasks of the people they are assigned to." }
        {loaded(&integrations.read(), |out| {
            let list = out["integrations"].as_array().cloned().unwrap_or_default();
            rsx! {
                if list.is_empty() {
                    p { class: "muted", "No integration: tasks come from MCP clients alone." }
                } else {
                    table {
                        thead { tr { th { "Name" } th { "Kind" } th { "Where" } th { "Label" } th { "Every" } th {} } }
                        tbody {
                            for t in list {
                                tr { key: "{text(&t, \"name\")}",
                                    td { strong { "{text(&t, \"name\")}" } }
                                    td { "{text(&t, \"type\")}" }
                                    td { code { "{text(&t, \"dir\")}" } }
                                    td { "{text(&t, \"label\")}" }
                                    td { "{text(&t, \"poll_seconds\")}s" }
                                    td { class: "end",
                                        OpForm {
                                            op: "tasks.tracker.remove",
                                            fixed: vec![("name".to_string(), json!(text(&t, "name")))],
                                            submit: "Remove",
                                            danger: true,
                                            confirm: "Stop watching {text(&t, \"name\")}? The hub starts again.",
                                            quiet: true,
                                            on_done: move |_| changed(),
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        })}
        section { class: "panel",
            h3 { "Add an integration" }
            p { class: "muted", "The hub starts again to use it; workers connect again by themselves." }
            OpForm {
                op: "tasks.tracker.add",
                values: vec![value("type", "local_markdown")],
                picks: vec![Pick::named("type", TRACKER_TYPES)],
                when: vec![When::new("dir", "type", &["local_markdown"])],
                labels: vec![label("dir", "folder"), label("poll_seconds", "look every, in seconds")],
                more: vec!["label".to_string(), "poll_seconds".to_string()],
                submit: "Add the integration",
                clear: true,
                on_done: move |_| changed(),
            }
        }
    }
}

/// The kinds of question, as a person reads them.
const QUESTION_TYPES: &[(&str, &str)] = &[
    ("choice", "One of its answers"),
    ("score", "One of its answers, ordered lowest first"),
    ("noul", "Yes or no"),
];

/// The starting templates, as a person reads them.
const TEMPLATES: &[(&str, &str)] = &[(
    "basic",
    "How hard the task is, and whether it needs to run tools",
)];

/// A question's answers as `tasks.picker.question` takes them: one per line,
/// `name: what it means`; none for a noul.
fn answer_lines(q: &Value) -> String {
    if text(q, "type") == "noul" {
        return String::new();
    }
    q["answers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| format!("{}: {}", text(a, "name"), text(a, "description")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// An effect as it is written: `min_tier=strong`, `needs_tools`.
fn effect(e: &Value) -> String {
    match text(e, "type").as_str() {
        "min_tier" => format!("min_tier={}", text(e, "tier")),
        "min_context" => format!("min_context={}", text(e, "tokens")),
        "prefer" | "avoid" => format!("{}={}", text(e, "type"), text(e, "name")),
        other => other.to_string(),
    }
}

/// A question's effects as `tasks.picker.question` takes them: `answer:effect`.
fn effect_lines(q: &Value) -> String {
    q["answers"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|a| {
            let name = text(a, "name");
            a["effects"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(move |e| format!("{name}:{}", effect(&e)))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[component]
fn Picker() -> Element {
    let (mut shown, now) = settings();
    let pool = use_op("model.list");
    let Some(now) = now else {
        return waiting(&shown);
    };
    let decision = lookup::pool_models(&pool, "decision");
    let picker = now["task_picker"].clone();
    let questions = picker["questions"].as_array().cloned().unwrap_or_default();
    rsx! {
        p { class: "muted",
            "A decision model chooses who works on each task: which worker, harness and model, from what the task says and what each model is good at. Without one, the hub gives no task to a worker. The hub sends each task's title, text and definition of done to the decision model's provider."
        }
        section { class: "panel",
            h3 { "Decision models" }
            OpForm {
                op: "tasks.picker.set",
                values: vec![
                    value("off", picker.is_null()),
                    value("models", model_lines(&picker["decision_models"])),
                    value("min_confidence", text(&picker, "assignment_min_confidence")),
                ],
                picks: vec![Pick { field: "models".into(), options: decision.clone(), strict: false }],
                when: vec![When::new("models", "off", &[""]), When::new("min_confidence", "off", &[""])],
                labels: vec![
                    label("off", "no task picker: no task is given to a worker"),
                    label("models", "decision models, tried in order"),
                    label("min_confidence", "least probability of the assignment chosen, 0 to 1"),
                ],
                submit: "Save",
                saved: true,
                on_done: move |_| shown.restart(),
            }
        }
        if !picker.is_null() {
            section { class: "panel",
                h3 { "Questions" }
                p { class: "muted",
                    "Asked of each task before its assignment is chosen. Each answer may narrow the assignments: the least tier or context of the model, tool calls, a harness or model preferred or avoided. An answer less likely than its question's least confidence leaves the choice to a person."
                }
                if questions.is_empty() {
                    p { class: "muted", "No question: the assignment is chosen from the task alone." }
                } else {
                    table {
                        thead { tr { th { "Name" } th { "Question" } th { "Answers" } th { "Least confidence" } th {} } }
                        tbody {
                            for q in questions {
                                tr { key: "{text(&q, \"name\")}",
                                    td { strong { "{text(&q, \"name\")}" } div { class: "muted small", "{text(&q, \"type\")}" } }
                                    td { "{text(&q, \"instructions\")}" }
                                    td {
                                        ul { class: "list",
                                            for a in q["answers"].as_array().cloned().unwrap_or_default() {
                                                li { key: "{text(&a, \"name\")}",
                                                    strong { "{text(&a, \"name\")}" }
                                                    if !text(&a, "description").is_empty() {
                                                        " {text(&a, \"description\")}"
                                                    }
                                                    for e in a["effects"].as_array().cloned().unwrap_or_default() {
                                                        " "
                                                        code { "{effect(&e)}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    td { "{text(&q, \"min_confidence\")}" }
                                    td { class: "end",
                                        OpForm {
                                            op: "tasks.picker.remove-question",
                                            fixed: vec![("name".to_string(), json!(text(&q, "name")))],
                                            submit: "Remove",
                                            danger: true,
                                            confirm: "Stop asking {text(&q, \"name\")}?",
                                            quiet: true,
                                            on_done: move |_| shown.restart(),
                                        }
                                        details {
                                            summary { "Change" }
                                            OpForm {
                                                op: "tasks.picker.question",
                                                values: vec![
                                                    value("name", text(&q, "name")),
                                                    value("type", text(&q, "type")),
                                                    value("instructions", text(&q, "instructions")),
                                                    value("min_confidence", text(&q, "min_confidence")),
                                                    value("answers", answer_lines(&q)),
                                                    value("effects", effect_lines(&q)),
                                                ],
                                                picks: vec![Pick::named("type", QUESTION_TYPES)],
                                                when: vec![When::new("answers", "type", &["choice", "score"])],
                                                submit: "Save",
                                                saved: true,
                                                on_done: move |_| shown.restart(),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            section { class: "panel",
                h3 { "Add a question" }
                OpForm {
                    op: "tasks.picker.question",
                    values: vec![value("type", "choice")],
                    picks: vec![Pick::named("type", QUESTION_TYPES)],
                    when: vec![When::new("answers", "type", &["choice", "score"])],
                    labels: vec![
                        label("instructions", "question"),
                        label("min_confidence", "least probability of its answer, 0 to 1"),
                        label("answers", "answers, one per line: name: what it means"),
                        label("effects", "effects, each answer:effect, such as hard:min_tier=strong"),
                    ],
                    submit: "Add the question",
                    clear: true,
                    on_done: move |_| shown.restart(),
                }
            }
            section { class: "panel",
                h3 { "Start from a template" }
                OpForm {
                    op: "tasks.picker.template",
                    values: vec![value("name", "basic")],
                    picks: vec![Pick::named("name", TEMPLATES)],
                    submit: "Use the template",
                    confirm: "Replace every question with the template's?",
                    on_done: move |_| shown.restart(),
                }
            }
        }
        crate::pages::PickerLearningPanel {}
    }
}

#[component]
fn Connectors() -> Element {
    let (shown, _) = settings();
    let mut listed = use_op("connector.list");
    let mut notices = use_op("connector.notices");
    let reload = move || {
        let mut listed = listed;
        let mut shown = shown;
        listed.restart();
        shown.restart();
    };
    let toggle_pick = |field: &str| Pick::named(field, &[("on", "On"), ("off", "Off")]);
    let flag_str = |b: bool| if b { "on" } else { "off" };
    rsx! {
        p { class: "muted",
            "Multi-purpose external platforms (Telegram bot, Google, Microsoft 365). Each connector opts into account linking, outbound notices, knowledge intake and interactive commands. Secrets are kept sealed in the hub's database."
        }
        {loaded(&listed.read(), |out| {
            let list = out["connectors"].as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                return rsx! { p { class: "muted", "No connectors configured yet." } };
            }
            rsx! {
                for conn in list {
                    {
                        let name = text(&conn, "name");
                        let kind = text(&conn, "type");
                        let platform = text(&conn, "platform");
                        let state = text(&conn, "state");
                        let detail = text(&conn, "detail");
                        let enabled = conn["enabled"] == true;
                        let has_secret = conn["has_secret"] == true;
                        let secret_env = text(&conn, "secret_env");
                        let caps = &conn["capabilities"];
                        let linking = caps["linking"] == true;
                        let notices_cap = caps["notices"] == true;
                        let intake = caps["intake"] == true;
                        let commands = caps["commands"] == true;
                        let poll = text(&conn, "poll_seconds");
                        let last_poll = text(&conn, "last_poll");
                        let last_error = text(&conn, "last_error");
                        let sent = conn["notices_sent"].as_u64().unwrap_or(0);
                        let shared = conn["intake_shared"].as_u64().unwrap_or(0);
                        let cmds = conn["commands_handled"].as_u64().unwrap_or(0);
                        let chats = conn["intake_chats"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n");
                        let named = vec![("name".to_string(), json!(name))];
                        let mut edit_vals = vec![
                            value("enabled", flag_str(enabled)),
                            value("linking", flag_str(linking)),
                            value("notices", flag_str(notices_cap)),
                            value("intake", flag_str(intake)),
                            value("commands", flag_str(commands)),
                            value("poll_seconds", poll.clone()),
                            value("intake_prompt", text(&conn, "intake_prompt")),
                        ];
                        if kind == "telegram" {
                            edit_vals.push(value("intake_chats", chats));
                        } else if kind == "google" {
                            edit_vals.push(value("client_id", text(&conn, "client_id")));
                        } else if kind == "microsoft365" {
                            edit_vals.push(value("tenant_id", text(&conn, "tenant_id")));
                            edit_vals.push(value("client_id", text(&conn, "client_id")));
                        }
                        let mut edit_when = Vec::new();
                        if kind != "telegram" {
                            edit_when.push(When::new("intake_chats", "enabled", &[]));
                        }
                        if kind == "telegram" {
                            edit_when.push(When::new("client_id", "enabled", &[]));
                        }
                        if kind != "microsoft365" {
                            edit_when.push(When::new("tenant_id", "enabled", &[]));
                        }
                        rsx! {
                            section { class: "panel", key: "{name}",
                                div { class: "head",
                                    h3 { "{name} " span { class: "muted small", "{kind} ({platform})" } }
                                    span { class: "state {state}", "{state}" }
                                }
                                if !detail.is_empty() {
                                    p { class: "muted small", "{detail}" }
                                }
                                div { class: "tags",
                                    if linking { span { class: "tag", "linking" } }
                                    if notices_cap { span { class: "tag", "notices" } }
                                    if intake { span { class: "tag", "intake" } }
                                    if commands { span { class: "tag", "commands" } }
                                    span { class: "tag",
                                        if has_secret {
                                            "secret set ({secret_env})"
                                        } else {
                                            "secret missing"
                                        }
                                    }
                                    span { class: "tag", "poll {poll}s" }
                                }
                                p { class: "muted small",
                                    "Notices sent: {sent} · Intake shared: {shared} · Commands handled: {cmds}"
                                    if !last_poll.is_empty() { " · Last poll: {when(&last_poll)}" }
                                }
                                if !last_error.is_empty() {
                                    p { class: "error small", "Last error: {last_error}" }
                                }
                                details {
                                    summary { "Edit" }
                                    OpForm {
                                        op: "connector.set",
                                        fixed: named.clone(),
                                        values: edit_vals,
                                        picks: vec![
                                            toggle_pick("enabled"),
                                            toggle_pick("linking"),
                                            toggle_pick("notices"),
                                            toggle_pick("intake"),
                                            toggle_pick("commands"),
                                        ],
                                        when: edit_when,
                                        submit: "Save",
                                        saved: true,
                                        on_done: move |_| reload(),
                                    }
                                }
                                details {
                                    summary { "Secret" }
                                    OpForm {
                                        op: "connector.secret",
                                        fixed: named.clone(),
                                        values: vec![value("secret_env", secret_env)],
                                        submit: "Update secret",
                                        clear: true,
                                        saved: true,
                                        on_done: move |_| reload(),
                                    }
                                }
                                OpForm {
                                    op: "connector.remove",
                                    fixed: named,
                                    submit: "Remove",
                                    danger: true,
                                    confirm: "Remove connector {name}?",
                                    quiet: true,
                                    on_done: move |_| reload(),
                                }
                            }
                        }
                    }
                }
            }
        })}
        section { class: "panel",
            h3 { "Add a connector" }
            OpForm {
                op: "connector.add",
                values: vec![
                    value("type", "telegram"),
                    value("linking", true),
                    value("notices", true),
                    value("poll_seconds", "30"),
                ],
                picks: vec![Pick::named(
                    "type",
                    &[
                        ("telegram", "Telegram (bot)"),
                        ("google", "Google (Gmail, Calendar, …)"),
                        ("microsoft365", "Microsoft 365 (Mail, Calendar, …)"),
                    ],
                )],
                when: vec![
                    When::new("intake_chats", "type", &["telegram"]),
                    When::new("client_id", "type", &["google", "microsoft365"]),
                    When::new("tenant_id", "type", &["microsoft365"]),
                ],
                submit: "Add connector",
                clear: true,
                on_done: move |_| reload(),
            }
        }
        div { class: "columns",
            section { class: "panel",
                h3 { "Send a notice" }
                p { class: "muted", "Test delivery to a person's verified linked connectors." }
                OpForm {
                    op: "connector.notify",
                    values: vec![value("kind", "reminder")],
                    picks: vec![Pick::named(
                        "kind",
                        &[
                            ("reminder", "Reminder"),
                            ("system", "System"),
                            ("task-question", "Task question"),
                            ("task-needs-choice", "Task needs choice"),
                            ("task-done", "Task done"),
                            ("task-failed", "Task failed"),
                        ],
                    )],
                    submit: "Send notice",
                    clear: true,
                    on_done: move |_| {
                        listed.restart();
                        notices.restart();
                    },
                }
            }
            section { class: "panel",
                div { class: "head",
                    h3 { "Recent notices" }
                    button { class: "small plain", onclick: move |_| notices.restart(), "Refresh" }
                }
                {loaded(&notices.read(), |out| {
                    let list = out["notices"].as_array().cloned().unwrap_or_default();
                    if list.is_empty() {
                        return rsx! { p { class: "muted", "No notices delivered yet." } };
                    }
                    rsx! {
                        table {
                            thead { tr { th { "When" } th { "User" } th { "Connector" } th { "Title" } th { "Status" } } }
                            tbody {
                                for n in list {
                                    tr { key: "{text(&n, \"id\")}",
                                        td { class: "muted small", "{when(&text(&n, \"at\"))}" }
                                        td { "{text(&n, \"user\")}" }
                                        td { "{text(&n, \"connector\")}" }
                                        td {
                                            "{text(&n, \"title\")}"
                                            if !text(&n, "error").is_empty() {
                                                div { class: "error small", "{text(&n, \"error\")}" }
                                            }
                                        }
                                        td { span { class: "state {text(&n, \"status\")}", "{text(&n, \"status\")}" } }
                                    }
                                }
                            }
                        }
                    }
                })}
            }
        }
    }
}

#[component]
fn History() -> Element {
    let history = use_op("settings.history");
    let (shown, now) = settings();
    rsx! {
        {loaded(&history.read(), |out| {
            let mut list = out["changes"].as_array().cloned().unwrap_or_default();
            list.reverse();
            rsx! {
                table {
                    thead { tr { th { "When" } th { "Who" } th { "Operation" } th { "With" } } }
                    tbody {
                        for (i, c) in list.into_iter().enumerate() {
                            tr { key: "{i}",
                                td { "{when(&text(&c, \"at\"))}" }
                                td { "{text(&c, \"who\")}" }
                                td { code { "{text(&c, \"operation\")}" } }
                                td { class: "muted small", "{c[\"input\"]}" }
                            }
                        }
                    }
                }
            }
        })}
        details {
            summary { "Every setting, as the hub keeps it" }
            match now {
                Some(now) => rsx! { Json { value: now } },
                None => waiting(&shown),
            }
        }
    }
}

#[component]
fn Other() -> Element {
    let catalog = use_context::<Catalog>();
    rsx! {
        p { class: "muted", "Operations of the settings no section shows yet." }
        {loaded(&catalog.read(), |listed| {
            let ops: Vec<Value> = listed["operations"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|o| {
                    let name = text(o, "name");
                    GROUPS.contains(&name.split('.').next().unwrap_or(""))
                        && !SHOWN.contains(&name.as_str())
                })
                .cloned()
                .collect();
            rsx! {
                if ops.is_empty() {
                    p { "None: every one has its section." }
                }
                ul { class: "list",
                    for op in ops {
                        li { key: "{text(&op, \"name\")}",
                            Link { to: Route::OpPage { op: text(&op, "name") }, "{text(&op, \"name\")}" }
                            span { class: "muted", " {text(&op, \"summary\")}" }
                        }
                    }
                }
            }
        })}
    }
}

#[component]
pub fn OpPage(op: String) -> Element {
    rsx! {
        p { class: "crumbs",
            Link { to: Route::Settings {}, "Settings" }
            " / "
            Link { to: Route::SettingsPage { section: "other".into() }, "Other operations" }
            " / {op}"
        }
        h1 { "{op}" }
        // A form of its own for each operation, not one that keeps what was
        // typed for another.
        {rsx! { OpForm { key: "{op}", op: op.clone(), summary: true } }}
    }
}

//! People directory (`/people`) and reusable profile & external-identity
//! panels for the Account and User admin pages.

use crate::api::{self, Failure};
use crate::form::{OpForm, Pick};
use crate::lookup::use_op;
use crate::pages::{label, loaded, me, text, value, when};
use dioxus::prelude::*;
use serde_json::{Value, json};

const PLATFORMS: &[(&str, &str)] = &[
    ("telegram", "Telegram"),
    ("google", "Google"),
    ("microsoft", "Microsoft 365"),
    ("github", "GitHub"),
    ("gitlab", "GitLab"),
    ("email", "Email"),
    ("tracker", "Tracker"),
];

/// People directory (`/people`): active accounts, their profiles and verified
/// outside accounts.
#[component]
pub fn People() -> Element {
    let people = use_op("people.list");
    let mut query = use_signal(String::new);
    rsx! {
        h1 { "People" }
        p { class: "muted",
            "Active accounts on this hub, what each works on, and their verified outside accounts."
        }
        div { class: "graph-toolbar",
            input {
                r#type: "search",
                placeholder: "Filter by name, role, about or handle…",
                value: "{query}",
                oninput: move |e| query.set(e.value()),
            }
        }
        {loaded(&people.read(), |out| {
            let q = query.read().trim().to_ascii_lowercase();
            let list: Vec<Value> = out["people"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|p| {
                    if q.is_empty() {
                        return true;
                    }
                    let hay = format!(
                        "{} {} {} {} {}",
                        text(p, "name"),
                        text(p, "display_name"),
                        text(p, "role"),
                        text(p, "about"),
                        p["identities"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|i| format!(
                                "{} {} {}",
                                text(i, "platform"),
                                text(i, "handle"),
                                text(i, "external_id")
                            ))
                            .collect::<Vec<_>>()
                            .join(" ")
                    )
                    .to_ascii_lowercase();
                    hay.contains(&q)
                })
                .collect();
            if list.is_empty() {
                return rsx! { p { class: "muted", "No matching people." } };
            }
            rsx! {
                div { class: "cards",
                    for person in list {
                        {
                            let name = text(&person, "name");
                            let display = text(&person, "display_name");
                            let heading = if display.is_empty() { name.clone() } else { display };
                            let role = text(&person, "role");
                            let about = text(&person, "about");
                            let tracker = text(&person, "tracker_name");
                            let ids = person["identities"].as_array().cloned().unwrap_or_default();
                            rsx! {
                                section { class: "panel", key: "{name}",
                                    div { class: "head",
                                        h2 { "{heading}" }
                                        span { class: "state active", "{role}" }
                                    }
                                    p { class: "muted small",
                                        "@{name}"
                                        if tracker != name && !tracker.is_empty() {
                                            " · tracker: {tracker}"
                                        }
                                    }
                                    if !about.is_empty() {
                                        p { "{about}" }
                                    }
                                    if !ids.is_empty() {
                                        div { class: "tags",
                                            for id in ids {
                                                {
                                                    let plat = text(&id, "platform");
                                                    let shown = {
                                                        let h = text(&id, "handle");
                                                        if h.is_empty() { text(&id, "external_id") } else { h }
                                                    };
                                                    rsx! {
                                                        span { class: "tag", key: "{plat}:{text(&id, \"external_id\")}",
                                                            "{plat}: {shown}"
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
                }
            }
        })}
    }
}

/// Own profile + linked outside accounts + linking code + recent notices,
/// embedded on `/account`.
#[component]
pub fn MyProfileAndIdentities() -> Element {
    let me = me();
    let mut identities = use_op("me.identities");
    let available = use_op("connector.available");
    let mut notices = use_op("connector.notices");
    let mut action_err = use_signal(|| None::<Failure>);
    let session = use_context::<Signal<Option<crate::Me>>>();

    let refresh_me = move || {
        let mut session = session;
        spawn(async move {
            if let Ok(val) = api::me().await {
                session.set(Some(crate::Me(val)));
            }
        });
    };

    let available_connectors = available
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .and_then(|v| v["connectors"].as_array())
        .cloned()
        .unwrap_or_default();

    let connector_names: Vec<String> = available_connectors
        .iter()
        .filter(|c| c["capabilities"]["linking"] == true)
        .map(|c| text(c, "name"))
        .filter(|n| !n.is_empty())
        .collect();

    rsx! {
        div { class: "columns",
            section { class: "panel",
                h3 { "Profile" }
                p { class: "muted", "Shown in the hub's People directory." }
                OpForm {
                    op: "me.profile",
                    values: vec![
                        value("display_name", text(&me.0, "display_name")),
                        value("about", text(&me.0, "about")),
                    ],
                    labels: vec![
                        label("display_name", "display name"),
                        label("about", "what you work on"),
                    ],
                    submit: "Save profile",
                    saved: true,
                    on_done: move |_| refresh_me(),
                }
            }
            section { class: "panel",
                h3 { "Link an outside account" }
                p { class: "muted",
                    "Makes a single-use code valid for 15 minutes. Send `/link <code>` through an enabled connector to prove ownership."
                }
                if !available_connectors.is_empty() {
                    div { class: "tags",
                        for c in available_connectors.iter() {
                            span { class: "tag", key: "{text(c, \"name\")}",
                                "{text(c, \"name\")} ({text(c, \"platform\")})"
                            }
                        }
                    }
                }
                OpForm {
                    op: "me.link-code",
                    picks: {
                        let mut p = vec![Pick::named("platform", PLATFORMS)];
                        if !connector_names.is_empty() {
                            p.push(Pick {
                                field: "connector".into(),
                                options: connector_names
                                    .iter()
                                    .map(|n| (n.clone(), n.clone()))
                                    .collect(),
                                strict: false,
                            });
                        }
                        p
                    },
                    labels: vec![
                        label("platform", "platform"),
                        label("connector", "connector (optional)"),
                    ],
                    submit: "Make a linking code",
                }
            }
        }
        section { class: "panel",
            h3 { "Linked outside accounts" }
            p { class: "muted",
                "Only verified links receive notices or run commands. Suggested links wait for your confirmation."
            }
            if let Some(e) = action_err.read().as_ref() {
                p { class: "error", "{e}" }
            }
            {loaded(&identities.read(), |out| {
                let list = out["identities"].as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    return rsx! { p { class: "muted", "No outside accounts linked yet." } };
                }
                rsx! {
                    table {
                        thead { tr { th { "Platform" } th { "Account" } th { "Status" } th { "Verified by" } th {} } }
                        tbody {
                            for id in list {
                                {
                                    let plat = text(&id, "platform");
                                    let ext = text(&id, "external_id");
                                    let handle = text(&id, "handle");
                                    let status = text(&id, "status");
                                    let by = text(&id, "verified_by");
                                    let suggested = status == "suggested";
                                    let p_confirm = plat.clone();
                                    let e_confirm = ext.clone();
                                    let p_remove = plat.clone();
                                    let e_remove = ext.clone();
                                    rsx! {
                                        tr { key: "{plat}:{ext}",
                                            td { strong { "{plat}" } }
                                            td {
                                                if !handle.is_empty() {
                                                    "{handle} "
                                                    span { class: "muted small", "({ext})" }
                                                } else {
                                                    code { "{ext}" }
                                                }
                                            }
                                            td { span { class: "state {status}", "{status}" } }
                                            td { class: "muted small", "{by}" }
                                            td { class: "end",
                                                if suggested {
                                                    button {
                                                        class: "link",
                                                        onclick: move |_| {
                                                            let p = p_confirm.clone();
                                                            let e = e_confirm.clone();
                                                            spawn(async move {
                                                                action_err.set(None);
                                                                match api::op("me.identity.confirm", json!({ "platform": p, "external_id": e })).await {
                                                                    Ok(_) => identities.restart(),
                                                                    Err(err) => action_err.set(Some(err)),
                                                                }
                                                            });
                                                        },
                                                        "Confirm"
                                                    }
                                                    " "
                                                }
                                                button {
                                                    class: "link danger",
                                                    onclick: move |_| {
                                                        let p = p_remove.clone();
                                                        let e = e_remove.clone();
                                                        spawn(async move {
                                                            action_err.set(None);
                                                            match api::op("me.identity.remove", json!({ "platform": p, "external_id": e })).await {
                                                                Ok(_) => identities.restart(),
                                                                Err(err) => action_err.set(Some(err)),
                                                            }
                                                        });
                                                    },
                                                    "Remove"
                                                }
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
        section { class: "panel",
            div { class: "head",
                h3 { "Recent notices" }
                button {
                    class: "small plain",
                    onclick: move |_| notices.restart(),
                    "Refresh"
                }
            }
            {loaded(&notices.read(), |out| {
                let list = out["notices"].as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    return rsx! { p { class: "muted", "No notices delivered yet." } };
                }
                rsx! {
                    table {
                        thead { tr { th { "When" } th { "Connector" } th { "Kind" } th { "Title" } th { "Status" } } }
                        tbody {
                            for n in list {
                                tr { key: "{text(&n, \"id\")}",
                                    td { class: "muted small", "{when(&text(&n, \"at\"))}" }
                                    td { "{text(&n, \"connector\")} ({text(&n, \"platform\")})" }
                                    td { code { "{text(&n, \"kind\")}" } }
                                    td {
                                        strong { "{text(&n, \"title\")}" }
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

/// Admin profile + external-identities editor embedded on `/users/:name`.
#[component]
pub fn AdminPersonPanel(name: String, out: Value, on_changed: EventHandler<()>) -> Element {
    let mut err = use_signal(|| None::<Failure>);
    let named = vec![("name".to_string(), json!(name))];
    let ids = out["identities"].as_array().cloned().unwrap_or_default();
    rsx! {
        div { class: "columns",
            section { class: "panel",
                h3 { "Profile" }
                OpForm {
                    op: "people.profile",
                    fixed: named.clone(),
                    values: vec![
                        value("display_name", text(&out, "display_name")),
                        value("about", text(&out, "about")),
                    ],
                    labels: vec![
                        label("display_name", "display name"),
                        label("about", "what they work on"),
                    ],
                    submit: "Save profile",
                    saved: true,
                    on_done: move |_| on_changed.call(()),
                }
            }
            section { class: "panel",
                h3 { "Link an outside account" }
                OpForm {
                    op: "people.identity.add",
                    fixed: named.clone(),
                    picks: vec![
                        Pick::named("platform", PLATFORMS),
                        Pick::named("status", &[("verified", "Verified"), ("suggested", "Suggested")]),
                    ],
                    values: vec![value("status", "verified")],
                    submit: "Link account",
                    clear: true,
                    on_done: move |_| on_changed.call(()),
                }
            }
        }
        section { class: "panel",
            h3 { "Linked outside accounts" }
            if let Some(e) = err.read().as_ref() {
                p { class: "error", "{e}" }
            }
            if ids.is_empty() {
                p { class: "muted", "No linked outside accounts." }
            } else {
                table {
                    thead { tr { th { "Platform" } th { "Account" } th { "Status" } th { "Verified by" } th {} } }
                    tbody {
                        for id in ids {
                            {
                                let plat = text(&id, "platform");
                                let ext = text(&id, "external_id");
                                let handle = text(&id, "handle");
                                let status = text(&id, "status");
                                let by = text(&id, "verified_by");
                                let suggested = status == "suggested";
                                let n_c = name.clone();
                                let p_c = plat.clone();
                                let e_c = ext.clone();
                                let n_r = name.clone();
                                let p_r = plat.clone();
                                let e_r = ext.clone();
                                rsx! {
                                    tr { key: "{plat}:{ext}",
                                        td { strong { "{plat}" } }
                                        td {
                                            if !handle.is_empty() {
                                                "{handle} "
                                                span { class: "muted small", "({ext})" }
                                            } else {
                                                code { "{ext}" }
                                            }
                                        }
                                        td { span { class: "state {status}", "{status}" } }
                                        td { class: "muted small", "{by}" }
                                        td { class: "end",
                                            if suggested {
                                                button {
                                                    class: "link",
                                                    onclick: move |_| {
                                                        let n = n_c.clone();
                                                        let p = p_c.clone();
                                                        let e = e_c.clone();
                                                        spawn(async move {
                                                            err.set(None);
                                                            match api::op("people.identity.confirm", json!({ "name": n, "platform": p, "external_id": e })).await {
                                                                Ok(_) => on_changed.call(()),
                                                                Err(f) => err.set(Some(f)),
                                                            }
                                                        });
                                                    },
                                                    "Confirm"
                                                }
                                                " "
                                            }
                                            button {
                                                class: "link danger",
                                                onclick: move |_| {
                                                    let n = n_r.clone();
                                                    let p = p_r.clone();
                                                    let e = e_r.clone();
                                                    spawn(async move {
                                                        err.set(None);
                                                        match api::op("people.identity.remove", json!({ "name": n, "platform": p, "external_id": e })).await {
                                                            Ok(_) => on_changed.call(()),
                                                            Err(f) => err.set(Some(f)),
                                                        }
                                                    });
                                                },
                                                "Remove"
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
    }
}

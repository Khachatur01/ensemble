//! The Knowledge section: browsing the vault's notes, visualizing its
//! Obsidian-style knowledge graph, recalling and sharing knowledge, and
//! handling items waiting in the review queue (`vault/review/`).

use crate::Route;
use crate::api::{self, Failure};
use crate::form::{OpForm, Pick};
use crate::graph::{KINDS, KnowledgeGraph, LocalGraph, kind_color};
use crate::lookup::use_op;
use crate::pages::{label, loaded, me, text, value, when};
use dioxus::prelude::*;
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Browse,
    Graph,
    RecallShare,
    Review,
}

#[component]
pub fn Knowledge() -> Element {
    let me = me();
    let can_recall = me.can("recall");
    let can_share = me.can("share");
    let mut tab = use_signal(move || {
        if can_recall {
            Tab::Browse
        } else {
            Tab::RecallShare
        }
    });

    let mut notes = use_op("knowledge.notes");
    let mut reviews = use_op("knowledge.reviews");

    // Prefill values when jumping from a review item to share a correction.
    let mut share_prefill = use_signal(|| None::<(String, String)>);

    let review_count = match &*reviews.read() {
        Some(Ok(out)) => out["reviews"].as_array().map_or(0, Vec::len),
        _ => 0,
    };
    let note_count = match &*notes.read() {
        Some(Ok(out)) => out["notes"].as_array().map_or(0, Vec::len),
        _ => 0,
    };

    rsx! {
        div { class: "head",
            h1 { "Knowledge" }
            if can_recall {
                button {
                    class: "small plain",
                    onclick: move |_| {
                        notes.restart();
                        reviews.restart();
                    },
                    "Refresh"
                }
            }
        }
        nav { class: "tabs",
            if can_recall {
                button {
                    class: if tab() == Tab::Browse { "tab active" } else { "tab" },
                    onclick: move |_| tab.set(Tab::Browse),
                    "Vault ({note_count})"
                }
                button {
                    class: if tab() == Tab::Graph { "tab active" } else { "tab" },
                    onclick: move |_| tab.set(Tab::Graph),
                    "Graph"
                }
            }
            button {
                class: if tab() == Tab::RecallShare { "tab active" } else { "tab" },
                onclick: move |_| tab.set(Tab::RecallShare),
                "Recall & Share"
            }
            if can_recall {
                button {
                    class: if tab() == Tab::Review { "tab active" } else { "tab" },
                    onclick: move |_| tab.set(Tab::Review),
                    "Review queue"
                    if review_count > 0 {
                        " "
                        span { class: "state pending", "{review_count}" }
                    }
                }
            }
        }

        match tab() {
            Tab::Browse => rsx! {
                {loaded(&notes.read(), |out| {
                    let list = out["notes"].as_array().cloned().unwrap_or_default();
                    rsx! { VaultBrowser { notes: list } }
                })}
            },
            Tab::Graph => rsx! {
                {loaded(&notes.read(), |out| {
                    let list = out["notes"].as_array().cloned().unwrap_or_default();
                    rsx! { KnowledgeGraph { notes: list } }
                })}
            },
            Tab::RecallShare => rsx! {
                RecallAndShare {
                    can_recall,
                    can_share,
                    prefill: share_prefill.read().clone(),
                    on_shared: move |_| {
                        share_prefill.set(None);
                        notes.restart();
                        reviews.restart();
                    },
                }
            },
            Tab::Review => rsx! {
                {loaded(&reviews.read(), |out| {
                    let list = out["reviews"].as_array().cloned().unwrap_or_default();
                    rsx! {
                        ReviewQueue {
                            reviews: list,
                            can_share,
                            on_dismissed: move |_| reviews.restart(),
                            on_share_correction: move |(title, vis): (String, String)| {
                                share_prefill.set(Some((title, vis)));
                                tab.set(Tab::RecallShare);
                            },
                        }
                    }
                })}
            },
        }
    }
}

#[component]
fn VaultBrowser(notes: Vec<Value>) -> Element {
    let mut query = use_signal(String::new);
    let mut kind_filter = use_signal(String::new);
    let mut vis_filter = use_signal(String::new);

    let q = query.read().trim().to_lowercase();
    let kf = kind_filter.read().clone();
    let vf = vis_filter.read().clone();
    let filtered: Vec<&Value> = notes
        .iter()
        .filter(|n| kf.is_empty() || text(n, "kind") == kf)
        .filter(|n| vf.is_empty() || text(n, "visibility") == vf)
        .filter(|n| {
            if q.is_empty() {
                return true;
            }
            text(n, "title").to_lowercase().contains(&q)
                || text(n, "slug").to_lowercase().contains(&q)
                || n["tags"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|t| t.to_lowercase().contains(&q))
        })
        .collect();

    rsx! {
        div { class: "graph-toolbar",
            input {
                placeholder: "Filter notes by title, slug or tag…",
                value: "{query}",
                oninput: move |e| query.set(e.value()),
            }
            select {
                value: "{vis_filter}",
                onchange: move |e| vis_filter.set(e.value()),
                option { value: "", "All visibility" }
                option { value: "hub", "Hub" }
                option { value: "private", "Private" }
            }
        }
        div { class: "graph-legend",
            button {
                class: if kind_filter.read().is_empty() { "pill active" } else { "pill" },
                onclick: move |_| kind_filter.set(String::new()),
                "All ({notes.len()})"
            }
            for (k, color) in KINDS.iter().copied() {
                {
                    let count = notes.iter().filter(|n| text(n, "kind") == k).count();
                    let active = *kind_filter.read() == k;
                    rsx! {
                        if count > 0 {
                            button {
                                key: "{k}",
                                class: if active { "pill active" } else { "pill" },
                                onclick: move |_| {
                                    if active {
                                        kind_filter.set(String::new());
                                    } else {
                                        kind_filter.set(k.to_string());
                                    }
                                },
                                span { class: "kind-dot", style: "background: {color};" }
                                "{k} ({count})"
                            }
                        }
                    }
                }
            }
        }
        if notes.is_empty() {
            p { class: "muted",
                "No distilled notes yet. Share something in Recall & Share (or from your agent over MCP), and the distiller will turn it into notes."
            }
        } else if filtered.is_empty() {
            p { class: "muted", "No notes match the current filter." }
        } else {
            div { class: "cards",
                for n in filtered {
                    {
                        let slug = text(n, "slug");
                        let title = text(n, "title");
                        let kind = text(n, "kind");
                        let vis = text(n, "visibility");
                        let updated = text(n, "updated");
                        let links = n["links"].as_array().map_or(0, Vec::len);
                        let tags: Vec<String> = n["tags"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect();
                        rsx! {
                            Link {
                                key: "{slug}",
                                class: "card",
                                to: Route::NotePage { slug },
                                div { class: "head",
                                    h2 {
                                        span { class: "kind-dot", style: "background: {kind_color(&kind)};" }
                                        " {title}"
                                    }
                                }
                                p { class: "muted",
                                    "{kind} · {vis} · {links} link(s) · {when(&updated)}"
                                }
                                if !tags.is_empty() {
                                    div { class: "tags",
                                        for tag in tags {
                                            span { class: "tag", "#{tag}" }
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

#[component]
fn RecallAndShare(
    can_recall: bool,
    can_share: bool,
    prefill: Option<(String, String)>,
    on_shared: EventHandler<()>,
) -> Element {
    let mut found = use_signal(|| None::<Value>);
    let (init_title, init_vis, form_key) = match prefill {
        Some((t, v)) => (t.clone(), v.clone(), format!("share-{t}-{v}")),
        None => (String::new(), "private".to_string(), "share-default".to_string()),
    };
    let mut values = vec![value("visibility", init_vis)];
    if !init_title.is_empty() {
        values.push(value("title", init_title));
    }
    rsx! {
        div { class: "columns",
            if can_recall {
                section { class: "panel",
                    h2 { "Recall" }
                    OpForm {
                        op: "knowledge.find",
                        labels: vec![label("query", "topic")],
                        submit: "Recall",
                        quiet: true,
                        on_done: move |out: Value| found.set(Some(out)),
                    }
                    if let Some(out) = found.read().as_ref() {
                        if text(out, "text").trim().is_empty() {
                            p { class: "muted", "No notes about it." }
                        } else {
                            pre { class: "text", "{text(out, \"text\")}" }
                        }
                    }
                }
            }
            if can_share {
                section { class: "panel",
                    h2 { "Share" }
                    for k in [form_key] {
                        OpForm {
                            key: "{k}",
                            op: "knowledge.share",
                            picks: vec![Pick::named("visibility", &[("private", "Only you"), ("hub", "Everyone on the hub")])],
                            values: values.clone(),
                            submit: "Share",
                            clear: true,
                            on_done: move |_| on_shared.call(()),
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ReviewQueue(
    reviews: Vec<Value>,
    can_share: bool,
    on_dismissed: EventHandler<()>,
    on_share_correction: EventHandler<(String, String)>,
) -> Element {
    let mut open_id = use_signal(|| None::<String>);
    let mut detail = use_signal(|| None::<Result<Value, Failure>>);
    let loading = use_signal(|| false);
    let mut asking_dismiss = use_signal(|| false);
    let mut dismiss_error = use_signal(|| None::<Failure>);

    let open = move |share_id: String| {
        let mut open_id = open_id;
        let mut detail = detail;
        let mut loading = loading;
        let mut asking_dismiss = asking_dismiss;
        let mut dismiss_error = dismiss_error;
        if open_id.read().as_deref() == Some(share_id.as_str()) {
            open_id.set(None);
            detail.set(None);
            asking_dismiss.set(false);
            return;
        }
        open_id.set(Some(share_id.clone()));
        asking_dismiss.set(false);
        dismiss_error.set(None);
        spawn(async move {
            loading.set(true);
            let res = api::op("knowledge.review", json!({ "share_id": share_id })).await;
            detail.set(Some(res));
            loading.set(false);
        });
    };

    let do_dismiss = move |share_id: String| {
        spawn(async move {
            dismiss_error.set(None);
            match api::op("knowledge.review-dismiss", json!({ "share_id": share_id })).await {
                Ok(_) => {
                    open_id.set(None);
                    detail.set(None);
                    asking_dismiss.set(false);
                    on_dismissed.call(());
                }
                Err(e) => dismiss_error.set(Some(e)),
            }
        });
    };

    rsx! {
        p { class: "muted",
            "Shares the distiller could not safely write into notes (for example, an ambiguous merge or an unusable model answer). The original share stays untouched; share a clearer note or dismiss the item once handled."
        }
        if reviews.is_empty() {
            p { class: "muted", "Nothing waits in the review queue." }
        } else {
            for item in reviews {
                {
                    let share_id = text(&item, "share_id");
                    let title = text(&item, "title");
                    let vis = text(&item, "visibility");
                    let by = text(&item, "shared_by");
                    let at = text(&item, "at");
                    let excerpt = text(&item, "excerpt");
                    let is_open = open_id.read().as_deref() == Some(share_id.as_str());
                    let id_click = share_id.clone();
                    let id_dismiss = share_id.clone();
                    let title_corr = title.clone();
                    let vis_corr = if vis.is_empty() { "private".to_string() } else { vis.clone() };
                    rsx! {
                        section { class: "panel", key: "{share_id}",
                            div { class: "head",
                                h3 { "{title}" }
                                button {
                                    class: "small plain",
                                    onclick: move |_| open(id_click.clone()),
                                    if is_open { "Hide" } else { "Inspect" }
                                }
                            }
                            p { class: "muted",
                                "{vis}"
                                if !by.is_empty() { " · shared by {by}" }
                                if !at.is_empty() { " · {when(&at)}" }
                                " · "
                                code { "{share_id}" }
                            }
                            if !excerpt.is_empty() && !is_open {
                                p { "{excerpt}" }
                            }
                            if is_open {
                                if loading() {
                                    p { class: "loading", "Loading…" }
                                } else if let Some(Ok(out)) = detail.read().as_ref() {
                                    h4 { "Why it waited for review" }
                                    pre { class: "text", "{text(&out[\"review\"], \"text\")}" }
                                    if !out["share"].is_null() {
                                        h4 { "Original share" }
                                        pre { class: "text", "{text(&out[\"share\"], \"text\")}" }
                                    }
                                    if can_share {
                                        div { class: "actions",
                                            button {
                                                onclick: move |_| on_share_correction.call((title_corr.clone(), vis_corr.clone())),
                                                "Share a clearer note"
                                            }
                                            " "
                                            if asking_dismiss() {
                                                span { class: "muted", "Dismiss this review item? " }
                                                button {
                                                    class: "danger",
                                                    onclick: move |_| do_dismiss(id_dismiss.clone()),
                                                    "Yes, dismiss"
                                                }
                                                " "
                                                button {
                                                    class: "plain",
                                                    onclick: move |_| asking_dismiss.set(false),
                                                    "Cancel"
                                                }
                                            } else {
                                                button {
                                                    class: "plain danger",
                                                    onclick: move |_| asking_dismiss.set(true),
                                                    "Dismiss"
                                                }
                                            }
                                        }
                                    }
                                    if let Some(e) = dismiss_error.read().as_ref() {
                                        p { class: "error", "{e}" }
                                    }
                                } else if let Some(Err(e)) = detail.read().as_ref() {
                                    p { class: "error", "{e}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// One note from the vault, with clickable `[[wikilinks]]`, its 1-hop local
/// graph, outgoing links and incoming backlinks.
#[component]
pub fn NotePage(slug: String) -> Element {
    let mut current = use_signal(|| slug.clone());
    if *current.peek() != slug {
        current.set(slug.clone());
    }
    let note = use_resource(move || {
        let slug = current();
        async move { api::op("knowledge.note", json!({ "slug": slug })).await }
    });
    let all_notes = use_op("knowledge.notes");

    let visible_notes: Vec<Value> = match &*all_notes.read() {
        Some(Ok(out)) => out["notes"].as_array().cloned().unwrap_or_default(),
        _ => Vec::new(),
    };
    let visible_slugs: HashSet<String> = visible_notes.iter().map(|n| text(n, "slug")).collect();

    rsx! {
        p { class: "crumbs", Link { to: Route::Knowledge {}, "Knowledge" } " / {slug}" }
        {loaded(&note.read(), |out| {
            let n = &out["note"];
            let title = text(n, "title");
            let kind = text(n, "kind");
            let vis = text(n, "visibility");
            let owner = text(n, "owner");
            let updated = text(n, "updated");
            let body = text(n, "body");
            let tags: Vec<String> = n["tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            let shared_by: Vec<String> = n["shared_by"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            let links: Vec<String> = n["links"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            let sources = n["sources"].as_array().map_or(0, Vec::len);
            let backlinks = out["backlinks"].as_array().cloned().unwrap_or_default();
            rsx! {
                h1 {
                    span { class: "kind-dot", style: "background: {kind_color(&kind)};" }
                    " {title}"
                }
                dl { class: "facts",
                    dt { "Kind" } dd { "{kind}" }
                    dt { "Visibility" }
                    dd {
                        if vis == "private" && !owner.is_empty() {
                            "private ({owner})"
                        } else {
                            "{vis}"
                        }
                    }
                    dt { "Updated" } dd { "{when(&updated)}" }
                    dt { "Shared by" } dd { "{shared_by.join(\", \")}" }
                    dt { "Sources" } dd { "{sources} share(s)" }
                }
                if !tags.is_empty() {
                    div { class: "tags",
                        for tag in tags {
                            span { class: "tag", "#{tag}" }
                        }
                    }
                }
                section { class: "panel note-body",
                    NoteBody { body, visible_slugs: visible_slugs.clone() }
                }
                p { class: "muted",
                    "Notes are written by Ensemble's distiller. To correct or expand this note, share the update in "
                    Link { to: Route::Knowledge {}, "Knowledge" }
                    " or through your agent."
                }
                section { class: "panel",
                    h2 { "Local graph" }
                    LocalGraph { center: slug.clone(), notes: visible_notes.clone() }
                }
                div { class: "columns",
                    section { class: "panel",
                        h2 { "Links ({links.len()})" }
                        if links.is_empty() {
                            p { class: "muted", "No outgoing links." }
                        } else {
                            ul {
                                for target in links {
                                    li { key: "{target}",
                                        Link { to: Route::NotePage { slug: target.clone() }, "{target}" }
                                    }
                                }
                            }
                        }
                    }
                    section { class: "panel",
                        h2 { "Backlinks ({backlinks.len()})" }
                        if backlinks.is_empty() {
                            p { class: "muted", "No other visible note links here yet." }
                        } else {
                            ul {
                                for b in backlinks {
                                    {
                                        let bslug = text(&b, "slug");
                                        let btitle = text(&b, "title");
                                        let bkind = text(&b, "kind");
                                        rsx! {
                                            li { key: "{bslug}",
                                                span { class: "kind-dot", style: "background: {kind_color(&bkind)};" }
                                                " "
                                                Link { to: Route::NotePage { slug: bslug }, "{btitle}" }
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

/// Render a note's Markdown body into paragraphs, headings, lists and fenced
/// code blocks, turning `[[slug]]` wikilinks into clickable links.
#[component]
fn NoteBody(body: String, visible_slugs: HashSet<String>) -> Element {
    enum Block {
        Heading(u8, String),
        Paragraph(String),
        List(Vec<String>),
        Code(String),
    }

    let mut blocks = Vec::new();
    let mut lines = body.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("```") {
            let mut code = Vec::new();
            for next in lines.by_ref() {
                if next.trim().starts_with("```") {
                    break;
                }
                code.push(next);
            }
            blocks.push(Block::Code(code.join("\n")));
        } else if let Some(rest) = trimmed.strip_prefix("### ") {
            blocks.push(Block::Heading(3, rest.trim().to_string()));
        } else if let Some(rest) = trimmed.strip_prefix("## ") {
            blocks.push(Block::Heading(2, rest.trim().to_string()));
        } else if let Some(rest) = trimmed.strip_prefix("# ") {
            blocks.push(Block::Heading(2, rest.trim().to_string()));
        } else if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            let mut items = vec![trimmed[2..].trim().to_string()];
            while let Some(next) = lines.peek() {
                let nt = next.trim();
                if let Some(rest) = nt.strip_prefix("- ").or_else(|| nt.strip_prefix("* ")) {
                    items.push(rest.trim().to_string());
                    lines.next();
                } else {
                    break;
                }
            }
            blocks.push(Block::List(items));
        } else {
            let mut para = vec![trimmed.to_string()];
            while let Some(next) = lines.peek() {
                let nt = next.trim();
                if nt.is_empty()
                    || nt.starts_with('#')
                    || nt.starts_with("```")
                    || nt.starts_with("- ")
                    || nt.starts_with("* ")
                {
                    break;
                }
                para.push(nt.to_string());
                lines.next();
            }
            blocks.push(Block::Paragraph(para.join(" ")));
        }
    }

    rsx! {
        for block in blocks {
            match block {
                Block::Heading(2, text) => rsx! { h2 { "{text}" } },
                Block::Heading(_, text) => rsx! { h3 { "{text}" } },
                Block::Code(code) => rsx! { pre { class: "text", "{code}" } },
                Block::List(items) => rsx! {
                    ul {
                        for item in items {
                            li { InlineText { text: item, visible_slugs: visible_slugs.clone() } }
                        }
                    }
                },
                Block::Paragraph(text) => rsx! {
                    p { InlineText { text, visible_slugs: visible_slugs.clone() } }
                },
            }
        }
    }
}

/// Inline text with clickable `[[wikilinks]]` and `code` spans.
#[component]
fn InlineText(text: String, visible_slugs: HashSet<String>) -> Element {
    enum Segment {
        Plain(String),
        Link { slug: String, label: String },
        Code(String),
    }

    let mut segments = Vec::new();
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let next_link = rest.find("[[");
        let next_code = rest.find('`');
        match (next_link, next_code) {
            (Some(l), Some(c)) if l < c => {
                if l > 0 {
                    segments.push(Segment::Plain(rest[..l].to_string()));
                }
                let after = &rest[l + 2..];
                if let Some(end) = after.find("]]") {
                    let raw = &after[..end];
                    let (target, display) = match raw.split_once('|') {
                        Some((t, d)) => (t.trim(), d.trim()),
                        None => (raw.trim(), raw.trim()),
                    };
                    let slug = target
                        .split('#')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .trim_end_matches(".md")
                        .to_string();
                    segments.push(Segment::Link {
                        slug,
                        label: display.to_string(),
                    });
                    rest = &after[end + 2..];
                } else {
                    segments.push(Segment::Plain(rest[l..].to_string()));
                    break;
                }
            }
            (Some(l), None) => {
                if l > 0 {
                    segments.push(Segment::Plain(rest[..l].to_string()));
                }
                let after = &rest[l + 2..];
                if let Some(end) = after.find("]]") {
                    let raw = &after[..end];
                    let (target, display) = match raw.split_once('|') {
                        Some((t, d)) => (t.trim(), d.trim()),
                        None => (raw.trim(), raw.trim()),
                    };
                    let slug = target
                        .split('#')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .trim_end_matches(".md")
                        .to_string();
                    segments.push(Segment::Link {
                        slug,
                        label: display.to_string(),
                    });
                    rest = &after[end + 2..];
                } else {
                    segments.push(Segment::Plain(rest[l..].to_string()));
                    break;
                }
            }
            (_, Some(c)) => {
                if c > 0 {
                    segments.push(Segment::Plain(rest[..c].to_string()));
                }
                let after = &rest[c + 1..];
                if let Some(end) = after.find('`') {
                    segments.push(Segment::Code(after[..end].to_string()));
                    rest = &after[end + 1..];
                } else {
                    segments.push(Segment::Plain(rest[c..].to_string()));
                    break;
                }
            }
            (None, None) => {
                segments.push(Segment::Plain(rest.to_string()));
                break;
            }
        }
    }

    rsx! {
        for seg in segments {
            match seg {
                Segment::Plain(t) => rsx! { "{t}" },
                Segment::Code(c) => rsx! { code { "{c}" } },
                Segment::Link { slug, label } => {
                    if visible_slugs.contains(&slug) {
                        rsx! {
                            Link { class: "wikilink", to: Route::NotePage { slug }, "{label}" }
                        }
                    } else {
                        rsx! { span { class: "wikilink missing", "{label}" } }
                    }
                }
            }
        }
    }
}

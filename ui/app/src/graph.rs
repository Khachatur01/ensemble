//! Obsidian-style interactive knowledge graph in pure Rust/WASM + SVG:
//! force-directed layout of visible vault notes and their `[[links]]`, with
//! color coding by note kind, hover neighborhood highlighting, node dragging,
//! canvas pan/zoom, search/kind/visibility/orphan filters, and a local 1-hop
//! ego-graph for individual note pages.

use crate::Route;
use crate::pages::text;
use dioxus::prelude::*;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const WIDTH: f64 = 960.0;
const HEIGHT: f64 = 560.0;
const LOCAL_WIDTH: f64 = 640.0;
const LOCAL_HEIGHT: f64 = 300.0;

/// Known note kinds in display order, with their graph dot colors.
pub const KINDS: &[(&str, &str)] = &[
    ("decision", "#6c8cff"),
    ("fact", "#34b37e"),
    ("how-to", "#e09b3d"),
    ("lesson", "#c06cf0"),
    ("commitment", "#e05c6c"),
    ("preference", "#38b6c9"),
    ("ownership", "#9aa842"),
];

/// Color of a note kind for badges and graph nodes.
pub fn kind_color(kind: &str) -> &'static str {
    KINDS
        .iter()
        .find(|(k, _)| *k == kind)
        .map_or("#8b95a5", |(_, c)| *c)
}

#[derive(Clone, PartialEq)]
struct Node {
    slug: String,
    title: String,
    kind: String,
    visibility: String,
    tags: Vec<String>,
    links: Vec<String>,
    degree: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    Pan {
        last_x: f64,
        last_y: f64,
    },
    Node {
        index: usize,
        last_x: f64,
        last_y: f64,
        moved: bool,
    },
}

/// Build the filtered node list and undirected deduplicated edge list from raw
/// `knowledge.notes` JSON entries.
fn build_graph(
    raw_notes: &[Value],
    kind_filter: &str,
    visibility_filter: &str,
    hide_orphans: bool,
) -> (Vec<Node>, Vec<(usize, usize)>) {
    let mut nodes: Vec<Node> = raw_notes
        .iter()
        .filter(|n| kind_filter.is_empty() || text(n, "kind") == kind_filter)
        .filter(|n| visibility_filter.is_empty() || text(n, "visibility") == visibility_filter)
        .map(|n| Node {
            slug: text(n, "slug"),
            title: text(n, "title"),
            kind: text(n, "kind"),
            visibility: text(n, "visibility"),
            tags: n["tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
            links: n["links"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
            degree: 0,
        })
        .collect();

    let mut index: HashMap<String, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.slug.clone(), i))
        .collect();

    let mut edge_set: HashSet<(usize, usize)> = HashSet::new();
    for (from, node) in nodes.iter().enumerate() {
        for target in &node.links {
            if let Some(&to) = index.get(target)
                && from != to
            {
                let pair = if from < to { (from, to) } else { (to, from) };
                edge_set.insert(pair);
            }
        }
    }
    let mut edges: Vec<(usize, usize)> = edge_set.into_iter().collect();
    edges.sort();
    for &(a, b) in &edges {
        nodes[a].degree += 1;
        nodes[b].degree += 1;
    }

    if hide_orphans {
        let mut keep = Vec::new();
        let mut remap = vec![None; nodes.len()];
        for (i, n) in nodes.into_iter().enumerate() {
            if n.degree > 0 {
                remap[i] = Some(keep.len());
                keep.push(n);
            }
        }
        nodes = keep;
        index = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.slug.clone(), i))
            .collect();
        let _ = index;
        edges = edges
            .into_iter()
            .filter_map(|(a, b)| Some((remap[a]?, remap[b]?)))
            .collect();
    }

    (nodes, edges)
}

/// Deterministic force-directed layout (Fruchterman-Reingold with mild gravity
/// so disconnected components stay neatly framed).
fn layout(nodes: &[Node], edges: &[(usize, usize)], width: f64, height: f64) -> Vec<(f64, f64)> {
    let n = nodes.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![(width / 2.0, height / 2.0)];
    }

    let cx = width / 2.0;
    let cy = height / 2.0;
    let golden = std::f64::consts::PI * (3.0 - 5.0_f64.sqrt());
    let base_r = width.min(height) * 0.34;

    // Initial golden-angle spiral, nudged slightly by kind so clusters form naturally.
    let mut pos: Vec<(f64, f64)> = nodes
        .iter()
        .enumerate()
        .map(|(i, node)| {
            let kind_idx = KINDS
                .iter()
                .position(|(k, _)| *k == node.kind)
                .unwrap_or(KINDS.len()) as f64;
            let angle = i as f64 * golden + kind_idx * 0.25;
            let r = base_r * ((i as f64 + 0.5) / n as f64).sqrt();
            (cx + r * angle.cos(), cy + r * angle.sin())
        })
        .collect();

    let area = width * height * 0.65;
    let k = (area / n as f64).sqrt().clamp(36.0, 140.0);
    let iterations = if n > 250 { 90 } else { 160 };
    let mut temp = width.min(height) * 0.14;
    let mut disp = vec![(0.0_f64, 0.0_f64); n];

    for _ in 0..iterations {
        disp.fill((0.0, 0.0));
        // Pairwise repulsion.
        for i in 0..n {
            for j in (i + 1)..n {
                let dx = pos[i].0 - pos[j].0;
                let dy = pos[i].1 - pos[j].1;
                let dist = (dx * dx + dy * dy).sqrt().max(0.5);
                let force = (k * k) / dist;
                let fx = (dx / dist) * force;
                let fy = (dy / dist) * force;
                disp[i].0 += fx;
                disp[i].1 += fy;
                disp[j].0 -= fx;
                disp[j].1 -= fy;
            }
        }
        // Spring attraction along edges.
        for &(u, v) in edges {
            let dx = pos[u].0 - pos[v].0;
            let dy = pos[u].1 - pos[v].1;
            let dist = (dx * dx + dy * dy).sqrt().max(0.5);
            let force = (dist * dist) / (k * 1.15);
            let fx = (dx / dist) * force;
            let fy = (dy / dist) * force;
            disp[u].0 -= fx;
            disp[u].1 -= fy;
            disp[v].0 += fx;
            disp[v].1 += fy;
        }
        // Gentle gravity toward center.
        for i in 0..n {
            let pull = if nodes[i].degree == 0 { 0.12 } else { 0.06 };
            disp[i].0 += (cx - pos[i].0) * pull;
            disp[i].1 += (cy - pos[i].1) * pull;
        }
        // Integrate with temperature cap.
        for i in 0..n {
            let mag = (disp[i].0 * disp[i].0 + disp[i].1 * disp[i].1).sqrt();
            if mag > 0.0 {
                let step = mag.min(temp);
                pos[i].0 += (disp[i].0 / mag) * step;
                pos[i].1 += (disp[i].1 / mag) * step;
            }
        }
        temp *= 0.965;
    }

    fit_positions(&mut pos, width, height, 48.0);
    pos
}

/// Center and scale `pos` cleanly inside `[pad, width - pad] × [pad, height - pad]`.
fn fit_positions(pos: &mut [(f64, f64)], width: f64, height: f64, pad: f64) {
    if pos.is_empty() {
        return;
    }
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &(x, y) in pos.iter() {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let span_x = (max_x - min_x).max(1.0);
    let span_y = (max_y - min_y).max(1.0);
    let avail_x = (width - pad * 2.0).max(10.0);
    let avail_y = (height - pad * 2.0).max(10.0);
    let scale = (avail_x / span_x).min(avail_y / span_y).min(1.6);
    let mid_x = (min_x + max_x) / 2.0;
    let mid_y = (min_y + max_y) / 2.0;
    for p in pos.iter_mut() {
        p.0 = width / 2.0 + (p.0 - mid_x) * scale;
        p.1 = height / 2.0 + (p.1 - mid_y) * scale;
    }
}

fn node_radius(degree: usize) -> f64 {
    (5.5 + (degree as f64).sqrt() * 2.6).min(16.0)
}

/// Full-vault Obsidian-style interactive knowledge graph.
#[component]
pub fn KnowledgeGraph(notes: Vec<Value>) -> Element {
    let nav = navigator();
    let mut query = use_signal(String::new);
    let mut kind_filter = use_signal(String::new);
    let mut vis_filter = use_signal(String::new);
    let mut hide_orphans = use_signal(|| false);
    let mut hovered = use_signal(|| None::<usize>);
    let mut selected = use_signal(|| None::<String>);

    // Camera state (pan + zoom in SVG viewBox space).
    let mut pan_x = use_signal(|| 0.0_f64);
    let mut pan_y = use_signal(|| 0.0_f64);
    let mut zoom = use_signal(|| 1.0_f64);
    let mut drag = use_signal(|| Drag::None);
    // Custom dragged node positions keyed by slug so dragging persists across hovers.
    let mut overrides = use_signal(HashMap::<String, (f64, f64)>::new);

    let (nodes, edges) = build_graph(&notes, &kind_filter.read(), &vis_filter.read(), hide_orphans());
    let base_pos = layout(&nodes, &edges, WIDTH, HEIGHT);
    let positions: Vec<(f64, f64)> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            overrides
                .read()
                .get(&n.slug)
                .copied()
                .unwrap_or(base_pos[i])
        })
        .collect();

    // Adjacency map for fast neighbor highlighting.
    let mut neighbors: Vec<HashSet<usize>> = vec![HashSet::new(); nodes.len()];
    for &(a, b) in &edges {
        neighbors[a].insert(b);
        neighbors[b].insert(a);
    }

    let q = query.read().trim().to_lowercase();
    let matches_query = |node: &Node| -> bool {
        if q.is_empty() {
            return true;
        }
        node.title.to_lowercase().contains(&q)
            || node.slug.to_lowercase().contains(&q)
            || node.tags.iter().any(|t| t.to_lowercase().contains(&q))
    };

    let focus = hovered().or_else(|| {
        selected
            .read()
            .as_deref()
            .and_then(|s| nodes.iter().position(|n| n.slug == s))
    });

    let vw = WIDTH / zoom();
    let vh = HEIGHT / zoom();
    let vx = (WIDTH - vw) / 2.0 - pan_x();
    let vy = (HEIGHT - vh) / 2.0 - pan_y();
    let view_box = format!("{vx:.1} {vy:.1} {vw:.1} {vh:.1}");

    let selected_node = selected
        .read()
        .as_deref()
        .and_then(|s| nodes.iter().find(|n| n.slug == s))
        .cloned();

    let on_bg_down = move |e: MouseEvent| {
        let pt = e.client_coordinates();
        drag.set(Drag::Pan {
            last_x: pt.x,
            last_y: pt.y,
        });
    };

    let nodes_for_move = nodes.clone();
    let positions_for_move = positions.clone();
    let on_svg_move = move |e: MouseEvent| {
        let pt = e.client_coordinates();
        let current = drag();
        match current {
            Drag::None => {}
            Drag::Pan { last_x, last_y } => {
                let scale = 1.0 / zoom();
                pan_x.set(pan_x() + (pt.x - last_x) * scale);
                pan_y.set(pan_y() + (pt.y - last_y) * scale);
                drag.set(Drag::Pan {
                    last_x: pt.x,
                    last_y: pt.y,
                });
            }
            Drag::Node {
                index,
                last_x,
                last_y,
                moved,
            } => {
                let dx = pt.x - last_x;
                let dy = pt.y - last_y;
                let moved = moved || dx.abs() > 2.0 || dy.abs() > 2.0;
                if let Some(node) = nodes_for_move.get(index) {
                    let scale = 1.0 / zoom();
                    let cur = overrides
                        .read()
                        .get(&node.slug)
                        .copied()
                        .unwrap_or_else(|| positions_for_move[index]);
                    overrides
                        .write()
                        .insert(node.slug.clone(), (cur.0 + dx * scale, cur.1 + dy * scale));
                }
                drag.set(Drag::Node {
                    index,
                    last_x: pt.x,
                    last_y: pt.y,
                    moved,
                });
            }
        }
    };

    let on_svg_up = move |_| {
        drag.set(Drag::None);
    };

    let on_wheel = move |e: WheelEvent| {
        e.prevent_default();
        let dy = e.delta().strip_units().y;
        let factor = if dy < 0.0 { 1.15 } else { 1.0 / 1.15 };
        zoom.set((zoom() * factor).clamp(0.4, 4.5));
    };

    rsx! {
        div { class: "graph-toolbar",
            input {
                placeholder: "Highlight notes by title or tag…",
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
            label { class: "graph-check",
                input {
                    r#type: "checkbox",
                    checked: hide_orphans(),
                    onchange: move |e| hide_orphans.set(e.checked()),
                }
                " Hide orphans"
            }
            div { class: "graph-zoom",
                button { class: "small plain", onclick: move |_| zoom.set((zoom() * 1.25).min(4.5)), "+" }
                button { class: "small plain", onclick: move |_| zoom.set((zoom() / 1.25).max(0.4)), "−" }
                button {
                    class: "small plain",
                    onclick: move |_| {
                        zoom.set(1.0);
                        pan_x.set(0.0);
                        pan_y.set(0.0);
                        overrides.write().clear();
                    },
                    "Reset"
                }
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

        if nodes.is_empty() {
            p { class: "muted", "No notes match the current graph filters." }
        } else {
            div { class: "graph-wrap",
                svg {
                    class: "graph-svg",
                    view_box: "{view_box}",
                    onmousedown: on_bg_down,
                    onmousemove: on_svg_move,
                    onmouseup: on_svg_up,
                    onmouseleave: move |_| {
                        drag.set(Drag::None);
                        hovered.set(None);
                    },
                    onwheel: on_wheel,

                    // Edges first, underneath nodes.
                    for &(a, b) in &edges {
                        {
                            let (x1, y1) = positions[a];
                            let (x2, y2) = positions[b];
                            let lit = match focus {
                                Some(f) => f == a || f == b,
                                None => q.is_empty() || (matches_query(&nodes[a]) && matches_query(&nodes[b])),
                            };
                            let opacity = if lit {
                                if focus.is_some() { "0.85" } else { "0.42" }
                            } else {
                                "0.1"
                            };
                            let width = if focus.is_some() && lit { "2" } else { "1.2" };
                            let stroke = if focus.is_some() && lit { "var(--accent)" } else { "var(--muted)" };
                            rsx! {
                                line {
                                    key: "e-{a}-{b}",
                                    x1: "{x1:.1}",
                                    y1: "{y1:.1}",
                                    x2: "{x2:.1}",
                                    y2: "{y2:.1}",
                                    stroke: "{stroke}",
                                    stroke_width: "{width}",
                                    opacity: "{opacity}",
                                }
                            }
                        }
                    }

                    // Nodes and labels.
                    for (i, node) in nodes.iter().enumerate() {
                        {
                            let (x, y) = positions[i];
                            let r = node_radius(node.degree);
                            let color = kind_color(&node.kind);
                            let matched = matches_query(node);
                            let is_focus = focus == Some(i);
                            let is_neighbor = focus.is_some_and(|f| neighbors[f].contains(&i));
                            let dimmed = match focus {
                                Some(_) => !(is_focus || is_neighbor),
                                None => !matched,
                            };
                            let opacity = if dimmed { "0.18" } else { "1" };
                            let show_label = is_focus
                                || is_neighbor
                                || (!q.is_empty() && matched)
                                || zoom() >= 1.35
                                || nodes.len() <= 28
                                || node.degree >= 3;
                            let slug_click = node.slug.clone();
                            let slug_dbl = node.slug.clone();
                            let title = node.title.clone();
                            let ring = if is_focus { "var(--text)" } else { "var(--panel)" };
                            let ring_w = if is_focus { "2.2" } else { "1.4" };
                            rsx! {
                                g {
                                    key: "n-{node.slug}",
                                    class: "graph-node",
                                    opacity: "{opacity}",
                                    onmouseenter: move |_| hovered.set(Some(i)),
                                    onmouseleave: move |_| {
                                        if hovered() == Some(i) {
                                            hovered.set(None);
                                        }
                                    },
                                    onmousedown: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        let pt = e.client_coordinates();
                                        drag.set(Drag::Node {
                                            index: i,
                                            last_x: pt.x,
                                            last_y: pt.y,
                                            moved: false,
                                        });
                                    },
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        if !matches!(drag(), Drag::Node { moved: true, .. }) {
                                            selected.set(Some(slug_click.clone()));
                                        }
                                    },
                                    ondoubleclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        nav.push(Route::NotePage { slug: slug_dbl.clone() });
                                    },
                                    circle {
                                        cx: "{x:.1}",
                                        cy: "{y:.1}",
                                        r: "{r:.1}",
                                        fill: "{color}",
                                        stroke: "{ring}",
                                        stroke_width: "{ring_w}",
                                    }
                                    if show_label {
                                        text {
                                            x: "{x:.1}",
                                            y: "{(y + r + 13.0):.1}",
                                            text_anchor: "middle",
                                            class: "graph-label",
                                            "{title}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                p { class: "muted graph-hint",
                    "{nodes.len()} notes · {edges.len()} links · drag nodes to arrange · drag background to pan · scroll to zoom · double-click a node to open"
                }
            }

            if let Some(node) = selected_node {
                section { class: "panel graph-inspector",
                    div { class: "head",
                        h3 {
                            span { class: "kind-dot", style: "background: {kind_color(&node.kind)};" }
                            " {node.title}"
                        }
                        Link {
                            class: "button-link",
                            to: Route::NotePage { slug: node.slug.clone() },
                            "Open note →"
                        }
                    }
                    p { class: "muted",
                        "{node.kind} · {node.visibility} · {node.degree} connection(s)"
                    }
                    if !node.tags.is_empty() {
                        div { class: "tags",
                            for tag in &node.tags {
                                span { class: "tag", "#{tag}" }
                            }
                        }
                    }
                    if !node.links.is_empty() {
                        p { class: "muted",
                            "Links: "
                            for (idx, target) in node.links.iter().enumerate() {
                                if idx > 0 { ", " }
                                Link { to: Route::NotePage { slug: target.clone() }, "{target}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Compact 1-hop ego-graph for a single note page (center note + outgoing links
/// + incoming backlinks). Clicking any neighbor navigates to that note.
#[component]
pub fn LocalGraph(center: String, notes: Vec<Value>) -> Element {
    let nav = navigator();
    let (all_nodes, all_edges) = build_graph(&notes, "", "", false);
    let Some(center_idx) = all_nodes.iter().position(|n| n.slug == center) else {
        return rsx! {};
    };
    let mut keep_idx: HashSet<usize> = HashSet::new();
    keep_idx.insert(center_idx);
    for &(a, b) in &all_edges {
        if a == center_idx {
            keep_idx.insert(b);
        } else if b == center_idx {
            keep_idx.insert(a);
        }
    }
    if keep_idx.len() <= 1 {
        return rsx! {
            p { class: "muted", "This note has no links to or from other visible notes yet." }
        };
    }

    let mut sub_nodes = Vec::new();
    let mut remap = HashMap::new();
    for (i, n) in all_nodes.into_iter().enumerate() {
        if keep_idx.contains(&i) {
            remap.insert(i, sub_nodes.len());
            sub_nodes.push(n);
        }
    }
    let sub_center = remap[&center_idx];
    let sub_edges: Vec<(usize, usize)> = all_edges
        .into_iter()
        .filter_map(|(a, b)| Some((*remap.get(&a)?, *remap.get(&b)?)))
        .collect();

    // Place center at middle and neighbors evenly on an ellipse around it.
    let mut pos = vec![(LOCAL_WIDTH / 2.0, LOCAL_HEIGHT / 2.0); sub_nodes.len()];
    let ring: Vec<usize> = (0..sub_nodes.len()).filter(|&i| i != sub_center).collect();
    let count = ring.len().max(1);
    let rx = LOCAL_WIDTH * 0.36;
    let ry = LOCAL_HEIGHT * 0.35;
    for (k, &idx) in ring.iter().enumerate() {
        let angle = (k as f64 / count as f64) * std::f64::consts::TAU - std::f64::consts::FRAC_PI_2;
        pos[idx] = (
            LOCAL_WIDTH / 2.0 + rx * angle.cos(),
            LOCAL_HEIGHT / 2.0 + ry * angle.sin(),
        );
    }

    rsx! {
        div { class: "graph-wrap local",
            svg {
                class: "graph-svg local",
                view_box: "0 0 {LOCAL_WIDTH} {LOCAL_HEIGHT}",
                for &(a, b) in &sub_edges {
                    {
                        let (x1, y1) = pos[a];
                        let (x2, y2) = pos[b];
                        let primary = a == sub_center || b == sub_center;
                        rsx! {
                            line {
                                key: "le-{a}-{b}",
                                x1: "{x1:.1}",
                                y1: "{y1:.1}",
                                x2: "{x2:.1}",
                                y2: "{y2:.1}",
                                stroke: if primary { "var(--accent)" } else { "var(--muted)" },
                                stroke_width: if primary { "1.6" } else { "1" },
                                opacity: if primary { "0.7" } else { "0.28" },
                            }
                        }
                    }
                }
                for (i, node) in sub_nodes.iter().enumerate() {
                    {
                        let (x, y) = pos[i];
                        let is_center = i == sub_center;
                        let r = if is_center { 11.0 } else { 7.5 };
                        let color = kind_color(&node.kind);
                        let slug = node.slug.clone();
                        rsx! {
                            g {
                                key: "ln-{node.slug}",
                                class: "graph-node",
                                onclick: move |_| {
                                    if !is_center {
                                        nav.push(Route::NotePage { slug: slug.clone() });
                                    }
                                },
                                circle {
                                    cx: "{x:.1}",
                                    cy: "{y:.1}",
                                    r: "{r:.1}",
                                    fill: "{color}",
                                    stroke: if is_center { "var(--text)" } else { "var(--panel)" },
                                    stroke_width: if is_center { "2.4" } else { "1.5" },
                                }
                                text {
                                    x: "{x:.1}",
                                    y: "{(y + r + 13.0):.1}",
                                    text_anchor: "middle",
                                    class: "graph-label",
                                    "{node.title}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

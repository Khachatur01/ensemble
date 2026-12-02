//! What the hub's task picker has learned from each person's manual choices
//! (`task.choose`) and from task outcomes (`done` / `failed`).
//!
//! Kept in `<hub>/tasks/database.db` (`picker_examples`), strictly scoped per
//! account so one person's private tasks and choices never leak into another
//! person's decision model prompts.
//!
//! When the task picker asks a decision model (`/v1/systemone`) about a new
//! task, it passes:
//! 1. `past_choices` in `state`: the most relevant recent examples for that
//!    account (prioritizing manual overrides, same project, and word overlap),
//!    including whether the task was answered by a **model alone** or a harness.
//! 2. Per-(harness, model) empirical track record appended to each candidate
//!    assignment's description (done, failed, and person-chosen counts).

use ensemble_tasks::tasks::{Assignment, Decision, Status, Ticket};
use ensemble_core::time::utc;
use ensemble_store::{self as store, Value as Sql};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS picker_examples (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at TEXT NOT NULL,
    owner TEXT NOT NULL,
    project TEXT NOT NULL,
    task_id TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    source TEXT NOT NULL,
    answers TEXT NOT NULL,
    worker TEXT NOT NULL,
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    alone INTEGER NOT NULL,
    outcome TEXT NOT NULL,
    picker_top TEXT
);
";

/// Maximum learned examples retained per account.
const MAX_PER_OWNER: i64 = 500;

/// Maximum past examples included in one decision model prompt.
pub const MAX_PROMPT_EXAMPLES: usize = 6;

/// One recorded choice or task outcome used to teach the task picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickerExample {
    pub id: i64,
    pub at: String,
    pub owner: String,
    pub project: String,
    pub task_id: String,
    pub title: String,
    pub summary: String,
    /// `person_choice`, `task_done`, or `task_failed`.
    pub source: String,
    pub answers: BTreeMap<String, String>,
    pub worker: String,
    pub harness: String,
    pub model: String,
    pub alone: bool,
    /// `chosen`, `done`, or `failed`.
    pub outcome: String,
    /// What the decision model ranked #1 before the person chose (if any).
    pub picker_top: Option<String>,
}

impl PickerExample {
    pub fn assignment_name(&self) -> String {
        Assignment {
            worker: self.worker.clone(),
            harness: self.harness.clone(),
            model: self.model.clone(),
        }
        .name()
    }
}

/// Empirical track record of one `(harness, model)` pair for one account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackRecord {
    pub harness: String,
    pub model: String,
    pub alone: bool,
    pub done: u32,
    pub failed: u32,
    pub person_choices: u32,
}

impl TrackRecord {
    pub fn total(&self) -> u32 {
        self.done + self.failed + self.person_choices
    }

    /// Concise sentence appended to an assignment's description for the
    /// decision model.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.done > 0 {
            parts.push(format!("{} done", self.done));
        }
        if self.failed > 0 {
            parts.push(format!("{} failed", self.failed));
        }
        if self.person_choices > 0 {
            parts.push(format!("{} chosen by person", self.person_choices));
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(" Past record for this user: {}.", parts.join(", "))
        }
    }
}

/// Context passed into `dispatch::ask` for one account's task.
#[derive(Debug, Clone, Default)]
pub struct LearningContext {
    pub past_choices: Vec<Value>,
    pub track_records: BTreeMap<(String, String), TrackRecord>,
}

/// Summary returned by `tasks.picker.learning`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LearningSummary {
    pub total: usize,
    pub person_choices: usize,
    pub done: usize,
    pub failed: usize,
    pub alone_count: usize,
    pub harness_count: usize,
    pub agreement_rate: Option<f64>,
    pub track_record: Vec<TrackRecord>,
    pub recent: Vec<PickerExample>,
}

/// SQLite-backed store of picker learning examples in `<hub>/tasks/database.db`.
#[derive(Debug, Clone)]
pub struct LearningStore {
    dir: PathBuf,
}

impl LearningStore {
    pub fn new(tasks_dir: &Path) -> Self {
        LearningStore {
            dir: tasks_dir.to_path_buf(),
        }
    }

    /// Record a manual choice made by `owner` when the decision model was unsure.
    pub fn record_person_choice(
        &self,
        owner: &str,
        project: &str,
        ticket: &Ticket,
        chosen: &Assignment,
        decision: Option<&Decision>,
    ) -> Result<(), String> {
        let at = utc(SystemTime::now());
        let answers = answers_json(decision);
        let picker_top = decision
            .and_then(|d| d.ranked.first())
            .map(|r| r.assignment.name());
        let summary = excerpt(ticket);
        store::with(&self.dir, SCHEMA, async |c| {
            store::transaction(
                c,
                vec![
                    (
                        "INSERT INTO picker_examples
                            (at, owner, project, task_id, title, summary, source, answers, worker, harness, model, alone, outcome, picker_top)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'person_choice', ?7, ?8, ?9, ?10, ?11, 'chosen', ?12)",
                        vec![
                            Sql::Text(at),
                            Sql::Text(owner.to_string()),
                            Sql::Text(project.to_string()),
                            Sql::Text(ticket.id.clone()),
                            Sql::Text(ticket.title.clone()),
                            Sql::Text(summary),
                            Sql::Text(answers),
                            Sql::Text(chosen.worker.clone()),
                            Sql::Text(chosen.harness.clone()),
                            Sql::Text(chosen.model.clone()),
                            Sql::Integer(i64::from(chosen.alone())),
                            picker_top.map_or(Sql::Null, Sql::Text),
                        ],
                    ),
                    (
                        "DELETE FROM picker_examples
                         WHERE owner = ?1 AND id NOT IN (
                            SELECT id FROM picker_examples WHERE owner = ?1 ORDER BY id DESC LIMIT ?2
                         )",
                        vec![Sql::Text(owner.to_string()), Sql::Integer(MAX_PER_OWNER)],
                    ),
                ],
            )
            .await
        })
    }

    /// Record a finished task (`Done` or `Failed`). If the person manually
    /// chose the assignment for this task earlier, updates that row's `outcome`
    /// instead of duplicating it.
    #[allow(clippy::too_many_arguments)]
    pub fn record_task_outcome(
        &self,
        owner: &str,
        project: &str,
        ticket: &Ticket,
        worker: &str,
        harness: &str,
        model: &str,
        status: Status,
        decision: Option<&Decision>,
    ) -> Result<(), String> {
        let (source, outcome) = match status {
            Status::Done => ("task_done", "done"),
            Status::Failed => ("task_failed", "failed"),
            Status::Cancelled => return Ok(()),
        };
        let assignment = Assignment {
            worker: worker.to_string(),
            harness: harness.to_string(),
            model: model.to_string(),
        };
        let existing = store::with(&self.dir, SCHEMA, async |c| {
            store::rows(
                c,
                "SELECT id FROM picker_examples
                 WHERE owner = ?1 AND project = ?2 AND task_id = ?3 AND source = 'person_choice'
                 ORDER BY id DESC LIMIT 1",
                vec![
                    Sql::Text(owner.to_string()),
                    Sql::Text(project.to_string()),
                    Sql::Text(ticket.id.clone()),
                ],
            )
            .await
        })?;
        if let Some(row) = existing.first()
            && let Sql::Integer(id) = row[0]
        {
            return store::with(&self.dir, SCHEMA, async |c| {
                store::transaction(
                    c,
                    vec![(
                        "UPDATE picker_examples SET outcome = ?1 WHERE id = ?2",
                        vec![Sql::Text(outcome.to_string()), Sql::Integer(id)],
                    )],
                )
                .await
            });
        }
        let alone = assignment.alone();
        let at = utc(SystemTime::now());
        let answers = answers_json(decision);
        let picker_top = decision
            .and_then(|d| d.ranked.first())
            .map(|r| r.assignment.name());
        let summary = excerpt(ticket);
        store::with(&self.dir, SCHEMA, async |c| {
            store::transaction(
                c,
                vec![
                    (
                        "INSERT INTO picker_examples
                            (at, owner, project, task_id, title, summary, source, answers, worker, harness, model, alone, outcome, picker_top)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                        vec![
                            Sql::Text(at),
                            Sql::Text(owner.to_string()),
                            Sql::Text(project.to_string()),
                            Sql::Text(ticket.id.clone()),
                            Sql::Text(ticket.title.clone()),
                            Sql::Text(summary),
                            Sql::Text(source.to_string()),
                            Sql::Text(answers),
                            Sql::Text(assignment.worker),
                            Sql::Text(assignment.harness),
                            Sql::Text(assignment.model),
                            Sql::Integer(i64::from(alone)),
                            Sql::Text(outcome.to_string()),
                            picker_top.map_or(Sql::Null, Sql::Text),
                        ],
                    ),
                    (
                        "DELETE FROM picker_examples
                         WHERE owner = ?1 AND id NOT IN (
                            SELECT id FROM picker_examples WHERE owner = ?1 ORDER BY id DESC LIMIT ?2
                         )",
                        vec![Sql::Text(owner.to_string()), Sql::Integer(MAX_PER_OWNER)],
                    ),
                ],
            )
            .await
        })
    }

    /// All learned examples for `owner`, newest first.
    pub fn list(&self, owner: &str) -> Result<Vec<PickerExample>, String> {
        let rows = store::with(&self.dir, SCHEMA, async |c| {
            store::rows(
                c,
                "SELECT id, at, owner, project, task_id, title, summary, source, answers, worker, harness, model, alone, outcome, picker_top
                 FROM picker_examples WHERE owner = ?1 ORDER BY id DESC",
                vec![Sql::Text(owner.to_string())],
            )
            .await
        })?;
        Ok(rows.iter().filter_map(|r| row_to_example(r)).collect())
    }

    /// Build the [`LearningContext`] (relevant few-shot examples + empirical
    /// track record) for `owner`'s task in `project`.
    pub fn context_for(
        &self,
        owner: &str,
        project: &str,
        ticket: &Ticket,
        max_examples: usize,
    ) -> Result<LearningContext, String> {
        let all = self.list(owner)?;
        if all.is_empty() {
            return Ok(LearningContext::default());
        }
        let track_records = build_track_records(&all);
        let query_words = words(&format!("{} {}", ticket.title, ticket.text));
        let mut scored: Vec<(f64, usize, &PickerExample)> = all
            .iter()
            .enumerate()
            .map(|(idx, ex)| {
                let mut score = 0.0;
                if ex.project == project {
                    score += 3.0;
                }
                score += match ex.source.as_str() {
                    "person_choice" => 2.5,
                    "task_failed" => 1.2,
                    _ => 1.0,
                };
                if !query_words.is_empty() {
                    let ex_words = words(&format!("{} {}", ex.title, ex.summary));
                    let overlap = query_words.intersection(&ex_words).count() as f64;
                    if overlap > 0.0 {
                        score += overlap * 1.5;
                    }
                }
                // Mild recency boost (idx 0 is newest).
                score += 0.5 / (1.0 + idx as f64 * 0.1);
                (score, idx, ex)
            })
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let past_choices = scored
            .into_iter()
            .take(max_examples)
            .map(|(_, _, ex)| {
                json!({
                    "project": ex.project,
                    "title": ex.title,
                    "chosen": ex.assignment_name(),
                    "harness": ex.harness,
                    "model": ex.model,
                    "alone": ex.alone,
                    "source": ex.source,
                    "outcome": ex.outcome,
                    "answers": ex.answers,
                })
            })
            .collect();
        Ok(LearningContext {
            past_choices,
            track_records,
        })
    }

    /// Summary of what the task picker has learned for `owner`.
    pub fn summary_for(&self, owner: &str, limit: usize) -> Result<LearningSummary, String> {
        let all = self.list(owner)?;
        let person_choices = all.iter().filter(|e| e.source == "person_choice").count();
        let done = all.iter().filter(|e| e.outcome == "done").count();
        let failed = all.iter().filter(|e| e.outcome == "failed").count();
        let alone_count = all.iter().filter(|e| e.alone).count();
        let harness_count = all.len().saturating_sub(alone_count);
        let compared: Vec<&PickerExample> = all
            .iter()
            .filter(|e| e.source == "person_choice" && e.picker_top.is_some())
            .collect();
        let agreement_rate = if compared.is_empty() {
            None
        } else {
            let agreed = compared
                .iter()
                .filter(|e| e.picker_top.as_deref() == Some(e.assignment_name().as_str()))
                .count();
            Some(agreed as f64 / compared.len() as f64)
        };
        let mut track_record: Vec<TrackRecord> = build_track_records(&all).into_values().collect();
        track_record.sort_by(|a, b| {
            b.total()
                .cmp(&a.total())
                .then_with(|| a.harness.cmp(&b.harness))
                .then_with(|| a.model.cmp(&b.model))
        });
        let total = all.len();
        let recent = all.into_iter().take(limit.clamp(1, 100)).collect();
        Ok(LearningSummary {
            total,
            person_choices,
            done,
            failed,
            alone_count,
            harness_count,
            agreement_rate,
            track_record,
            recent,
        })
    }

    /// Delete one example owned by `owner`. Returns `true` if a row existed.
    pub fn forget(&self, owner: &str, id: i64) -> Result<bool, String> {
        let found = store::with(&self.dir, SCHEMA, async |c| {
            store::rows(
                c,
                "SELECT id FROM picker_examples WHERE owner = ?1 AND id = ?2",
                vec![Sql::Text(owner.to_string()), Sql::Integer(id)],
            )
            .await
        })?;
        if found.is_empty() {
            return Ok(false);
        }
        store::with(&self.dir, SCHEMA, async |c| {
            store::transaction(
                c,
                vec![(
                    "DELETE FROM picker_examples WHERE owner = ?1 AND id = ?2",
                    vec![Sql::Text(owner.to_string()), Sql::Integer(id)],
                )],
            )
            .await
        })?;
        Ok(true)
    }

    /// Remove every learned example for `owner`.
    pub fn clear(&self, owner: &str) -> Result<usize, String> {
        let count = self.list(owner)?.len();
        store::with(&self.dir, SCHEMA, async |c| {
            store::transaction(
                c,
                vec![(
                    "DELETE FROM picker_examples WHERE owner = ?1",
                    vec![Sql::Text(owner.to_string())],
                )],
            )
            .await
        })?;
        Ok(count)
    }
}

fn build_track_records(examples: &[PickerExample]) -> BTreeMap<(String, String), TrackRecord> {
    let mut map: BTreeMap<(String, String), TrackRecord> = BTreeMap::new();
    for ex in examples {
        let entry = map
            .entry((ex.harness.clone(), ex.model.clone()))
            .or_insert_with(|| TrackRecord {
                harness: ex.harness.clone(),
                model: ex.model.clone(),
                alone: ex.alone,
                done: 0,
                failed: 0,
                person_choices: 0,
            });
        if ex.source == "person_choice" {
            entry.person_choices += 1;
        }
        match ex.outcome.as_str() {
            "done" => entry.done += 1,
            "failed" => entry.failed += 1,
            _ => {}
        }
    }
    map
}

fn answers_json(decision: Option<&Decision>) -> String {
    let map: BTreeMap<String, String> = decision
        .into_iter()
        .flat_map(|d| d.answers.iter())
        .map(|a| (a.question.clone(), a.answer.clone()))
        .collect();
    serde_json::to_string(&map).unwrap_or_else(|_| "{}".into())
}

fn excerpt(ticket: &Ticket) -> String {
    let combined = format!("{} {}", ticket.text.trim(), ticket.definition_of_done.trim());
    combined.trim().chars().take(280).collect()
}

fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| w.len() >= 3)
        .collect()
}

fn row_to_example(r: &[Sql]) -> Option<PickerExample> {
    let id = match r[0] {
        Sql::Integer(n) => n,
        _ => return None,
    };
    let alone = matches!(r[12], Sql::Integer(n) if n != 0);
    let answers: BTreeMap<String, String> = store::text(&r[8])
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    Some(PickerExample {
        id,
        at: store::text(&r[1])?,
        owner: store::text(&r[2])?,
        project: store::text(&r[3])?,
        task_id: store::text(&r[4])?,
        title: store::text(&r[5])?,
        summary: store::text(&r[6])?,
        source: store::text(&r[7])?,
        answers,
        worker: store::text(&r[9])?,
        harness: store::text(&r[10])?,
        model: store::text(&r[11])?,
        alone,
        outcome: store::text(&r[13])?,
        picker_top: store::text(&r[14]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ensemble_core::workspace::testing::TempDir;
    use ensemble_tasks::tasks::{ALONE, Ranked};

    fn ticket(id: &str, title: &str, text: &str) -> Ticket {
        Ticket {
            id: id.into(),
            title: title.into(),
            text: text.into(),
            definition_of_done: "Done.".into(),
            ..Ticket::default()
        }
    }

    #[test]
    fn person_choices_and_outcomes_are_recorded_isolated_by_owner_and_ranked_for_context() {
        let tmp = TempDir::new();
        let store = LearningStore::new(&tmp.0);

        let alone = Assignment {
            worker: "desk".into(),
            harness: ALONE.into(),
            model: "local:small".into(),
        };
        let harness = Assignment {
            worker: "desk".into(),
            harness: "claude-code".into(),
            model: "sonnet".into(),
        };
        let decision = Decision {
            at: "2026-12-01T00:00:00Z".into(),
            by: "laya:laya-1".into(),
            answers: Vec::new(),
            ranked: vec![Ranked {
                assignment: harness.clone(),
                probability: 0.45,
            }],
            candidates: Vec::new(),
            picked_by_person: Some(alone.clone()),
        };

        // Ana overrides the picker and chooses model-alone for an explanation task.
        let t1 = ticket("0001", "Explain auth middleware", "Walk through JWT validation.");
        store
            .record_person_choice("ana", "shop", &t1, &alone, Some(&decision))
            .unwrap();
        // When the task later finishes, it updates the person_choice row's outcome instead of duplicating.
        store
            .record_task_outcome(
                "ana",
                "shop",
                &t1,
                "desk",
                ALONE,
                "local:small",
                Status::Done,
                Some(&decision),
            )
            .unwrap();
        assert_eq!(store.list("ana").unwrap().len(), 1);
        assert_eq!(store.list("ana").unwrap()[0].outcome, "done");

        // Another task finishes automatically on claude-code / sonnet.
        let t2 = ticket("0002", "Fix SQL migration", "Repair schema index.");
        store
            .record_task_outcome(
                "ana",
                "shop",
                &t2,
                "desk",
                "claude-code",
                "sonnet",
                Status::Failed,
                None,
            )
            .unwrap();

        // Rex's learning context is strictly isolated from Ana's.
        assert!(store.list("rex").unwrap().is_empty());

        // Context for a similar auth explanation task ranks Ana's model-alone choice first!
        let next = ticket("0003", "Explain token middleware", "Describe JWT refresh.");
        let ctx = store.context_for("ana", "shop", &next, 5).unwrap();
        assert_eq!(ctx.past_choices.len(), 2);
        assert_eq!(ctx.past_choices[0]["title"], "Explain auth middleware");
        assert_eq!(ctx.past_choices[0]["alone"], true);
        let rec = &ctx.track_records[&(ALONE.to_string(), "local:small".to_string())];
        assert_eq!((rec.done, rec.person_choices), (1, 1));
        assert!(rec.describe().contains("1 done, 1 chosen by person"));

        let summary = store.summary_for("ana", 10).unwrap();
        assert_eq!(summary.person_choices, 1);
        assert_eq!(summary.done, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.alone_count, 1);
        assert_eq!(summary.agreement_rate, Some(0.0));

        // Forget one, then clear.
        let first_id = summary.recent[0].id;
        assert!(!store.forget("rex", first_id).unwrap());
        assert!(store.forget("ana", first_id).unwrap());
        assert_eq!(store.list("ana").unwrap().len(), 1);
        assert_eq!(store.clear("ana").unwrap(), 1);
        assert!(store.list("ana").unwrap().is_empty());
    }
}

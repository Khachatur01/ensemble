//! The vault: a git repository of text, laid out so a person can read it, and
//! take it to any other tool. Ensemble makes the knowledge; it does not own
//! it.
//!
//! ```text
//! README.md                    what the vault is and how it is laid out
//! index/<kind>.md              the notes of each kind, by title
//! notes/<slug>.md              written only by the pipeline
//! shares/<yyyy>/<mm>/<id>.md   each share as it arrived; never changed
//! review/<share-id>.md         what the pipeline would not write, and why
//! .ensemble/log.jsonl          one line per share the pipeline has processed
//! ```
//!
//! The notes are a product of the shares: a new note format rebuilds them from
//! the shares instead of migrating them. `README.md` and `index/` are a
//! product of the notes, written again at each commit. Any session may add a
//! share, writing one file at once; only the distiller that holds the vault's
//! lock runs `git`, so two processes never fight over git's index. The whole
//! vault may be pushed to a repository the admin chose, one way: nothing is
//! ever taken back from it.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

/// The author of every commit in a vault: only Ensemble writes one.
const GIT_NAME: &str = "ensemble";
const GIT_EMAIL: &str = "ensemble@localhost";

/// The branch a vault is pushed to.
pub const BRANCH: &str = "main";

/// Beside the vault's lock, in `.git`: the last push and how it went.
const PUSHED: &str = "ensemble-pushed.json";

/// Each kind of note, the index of its notes and that index's title.
const INDEXES: [(&str, &str, &str); 7] = [
    ("decision", "decisions", "Decisions"),
    ("fact", "facts", "Facts"),
    ("how-to", "how-tos", "How-tos"),
    ("lesson", "lessons", "Lessons"),
    ("commitment", "commitments", "Commitments"),
    ("preference", "preferences", "Preferences"),
    ("ownership", "ownership", "Ownership"),
];

/// One vault, by its directory.
#[derive(Debug, Clone)]
pub struct Vault {
    root: PathBuf,
}

/// What someone shared, as it arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Share {
    /// `20261110-153012-123456-ab`: when it arrived, to the microsecond, so ids
    /// sort in the order shares arrived; two random digits keep two processes
    /// apart.
    pub id: String,
    /// `2026-11-10T15:30:12Z`.
    pub at: String,
    /// The person it came from: the account that shared it.
    pub shared_by: String,
    /// The agent CLI that sent it, as it named itself, when it did.
    pub client: Option<String>,
    /// The working folder's name, never its path.
    pub project: Option<String>,
    /// Who may recall what comes of it.
    pub visibility: Visibility,
    pub title: String,
    pub text: String,
}

/// Who may recall what comes of a share, as the person who shared it chose.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    /// Only the person who shared it.
    #[default]
    Private,
    /// Everyone on the hub who may recall.
    Hub,
}

impl Visibility {
    pub const ALL: [&str; 2] = ["private", "hub"];

    pub fn as_str(self) -> &'static str {
        match self {
            Visibility::Private => "private",
            Visibility::Hub => "hub",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "private" => Some(Visibility::Private),
            "hub" => Some(Visibility::Hub),
            _ => None,
        }
    }
}

/// Who may recall a note: the audience of the shares it came from. A note is
/// made only from shares of one audience, so what was shared privately never
/// reaches anyone else through a note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Audience {
    /// Only this person.
    Only(String),
    /// Everyone on the hub who may recall.
    Hub,
}

impl Audience {
    pub fn of(share: &Share) -> Self {
        match share.visibility {
            Visibility::Private => Audience::Only(share.shared_by.clone()),
            Visibility::Hub => Audience::Hub,
        }
    }

    /// Whether the account `who` may recall it.
    pub fn sees(&self, who: &str) -> bool {
        match self {
            Audience::Only(person) => person == who,
            Audience::Hub => true,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct ShareHead {
    id: String,
    at: String,
    shared_by: String,
    client: Option<String>,
    project: Option<String>,
    /// Missing in a share kept before there was a choice: private.
    #[serde(default)]
    visibility: Visibility,
    title: String,
}

/// One note, as the pipeline writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// Its file name without `.md`, which `[[...]]` links name.
    pub slug: String,
    /// decision, fact, how-to, lesson, commitment, preference or ownership.
    pub kind: String,
    pub title: String,
    pub tags: Vec<String>,
    /// Who may recall it.
    pub audience: Audience,
    /// The shares it was distilled from, oldest first.
    pub sources: Vec<String>,
    /// The people those shares came from.
    pub shared_by: Vec<String>,
    /// The pipeline version that last wrote it.
    pub pipeline: u32,
    pub updated: String,
    pub body: String,
    /// The notes it relates to, by slug: written after the body as a
    /// `## Related` list of `[[links]]`, which Obsidian and the like follow.
    pub related: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct NoteHead {
    kind: String,
    title: String,
    tags: Vec<String>,
    /// Missing in a note written before there was a choice: private.
    #[serde(default)]
    visibility: Visibility,
    /// Whose a private note is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    /// `[[<share id>]]`, a link Obsidian and the like follow to the share.
    sources: Vec<String>,
    shared_by: Vec<String>,
    pipeline: u32,
    updated: String,
}

/// The last push of a vault, and how it went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pushed {
    /// Where to.
    pub url: String,
    /// When it was tried.
    pub at: String,
    /// The commit it pushed, or tried to.
    pub commit: String,
    /// Why it failed; none when it was pushed.
    pub error: Option<String>,
}

/// What the pipeline did with one share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Processed {
    pub share: String,
    pub pipeline: u32,
    /// `notes`, `skipped` (nothing worth keeping) or `review`.
    pub outcome: String,
    /// The notes it created or changed.
    pub notes: Vec<String>,
    pub at: String,
}

/// One item waiting in `review/`, paired with the visibility of its share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    pub share_id: String,
    pub title: String,
    pub text: String,
    pub audience: Audience,
    pub shared_by: Option<String>,
    pub at: Option<String>,
}

impl Vault {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Vault { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Is it a git repository? `ensemble-hub init` makes it one.
    pub fn exists(&self) -> bool {
        self.root.join(".git").exists()
    }

    /// Where the distiller's lock lives: inside `.git`, so it is never committed.
    pub fn lock_dir(&self) -> PathBuf {
        self.root.join(".git")
    }

    fn shares_dir(&self) -> PathBuf {
        self.root.join("shares")
    }

    fn notes_dir(&self) -> PathBuf {
        self.root.join("notes")
    }

    fn review_dir(&self) -> PathBuf {
        self.root.join("review")
    }

    fn index_dir(&self) -> PathBuf {
        self.root.join("index")
    }

    /// Ensemble's own files, apart from the knowledge.
    fn own_dir(&self) -> PathBuf {
        self.root.join(".ensemble")
    }

    fn log_path(&self) -> PathBuf {
        self.own_dir().join("log.jsonl")
    }

    /// Make the directory a git repository, unless it is one.
    pub fn init(&self) -> Result<(), String> {
        fs::create_dir_all(&self.root)
            .map_err(|e| format!("cannot create {}: {e}", self.root.display()))?;
        if self.exists() {
            return Ok(());
        }
        self.git(&["init", "-q", "-b", BRANCH])
    }

    /// Keep a share, as it is, and give it an id. It is written in one step, so
    /// the distiller never reads half of it.
    pub fn add_share(
        &self,
        shared_by: &str,
        client: Option<&str>,
        project: Option<&str>,
        visibility: Visibility,
        title: &str,
        text: &str,
    ) -> Result<Share, String> {
        let micros = next_micros();
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_micros(micros);
        let at = ensemble_core::time::utc(now);
        // 2026-11-10T15:30:12Z -> 20261110-153012
        let stamp: String = at
            .chars()
            .filter(|c| c.is_ascii_digit() || *c == 'T')
            .collect::<String>()
            .replace('T', "-");
        let share = Share {
            id: format!("{stamp}-{:06}-{}", micros % 1_000_000, random_hex(2)),
            at,
            shared_by: shared_by.to_string(),
            client: client.map(str::to_string),
            project: project.map(str::to_string),
            visibility,
            title: title.trim().to_string(),
            text: text.trim().to_string(),
        };
        let path = self.share_path(&share.id);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        let head = ShareHead {
            id: share.id.clone(),
            at: share.at.clone(),
            shared_by: share.shared_by.clone(),
            client: share.client.clone(),
            project: share.project.clone(),
            visibility: share.visibility,
            title: share.title.clone(),
        };
        write_atomically(&path, &with_front_matter(&head, &share.text))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok(share)
    }

    /// `shares/2026/11/<id>.md`.
    fn share_path(&self, id: &str) -> PathBuf {
        let (year, month) = (id.get(0..4).unwrap_or("0000"), id.get(4..6).unwrap_or("00"));
        self.shares_dir()
            .join(year)
            .join(month)
            .join(format!("{id}.md"))
    }

    /// Every share, oldest first. A file that cannot be read as one is left out.
    pub fn shares(&self) -> Vec<Share> {
        let mut out = Vec::new();
        for year in entries(&self.shares_dir()) {
            for month in entries(&year) {
                for file in entries(&month) {
                    if file.extension().is_some_and(|e| e == "md")
                        && let Some(share) = read_share(&file)
                    {
                        out.push(share);
                    }
                }
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn share(&self, id: &str) -> Option<Share> {
        if !plain_id(id) {
            return None;
        }
        read_share(&self.share_path(id))
    }

    /// Every note, by slug.
    pub fn notes(&self) -> Vec<Note> {
        let mut out: Vec<Note> = entries(&self.notes_dir())
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "md"))
            .filter_map(|p| read_note(&p))
            .collect();
        out.sort_by(|a, b| a.slug.cmp(&b.slug));
        out
    }

    pub fn note(&self, slug: &str) -> Option<Note> {
        if !plain_id(slug) {
            return None;
        }
        read_note(&self.notes_dir().join(format!("{slug}.md")))
    }

    pub fn write_note(&self, note: &Note) -> Result<(), String> {
        let dir = self.notes_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let head = NoteHead {
            kind: note.kind.clone(),
            title: note.title.clone(),
            tags: note.tags.clone(),
            visibility: match note.audience {
                Audience::Only(_) => Visibility::Private,
                Audience::Hub => Visibility::Hub,
            },
            owner: match &note.audience {
                Audience::Only(person) => Some(person.clone()),
                Audience::Hub => None,
            },
            sources: note.sources.iter().map(|id| format!("[[{id}]]")).collect(),
            shared_by: note.shared_by.clone(),
            pipeline: note.pipeline,
            updated: note.updated.clone(),
        };
        let path = dir.join(format!("{}.md", note.slug));
        let text = format!("{}{}", note.body.trim_end(), related_section(&note.related));
        write_atomically(&path, &with_front_matter(&head, &text))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// Set a share, or one item of it, aside for a person to read, with why.
    pub fn write_review(&self, share: &Share, why: &str, detail: &str) -> Result<(), String> {
        let dir = self.review_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let path = dir.join(format!("{}.md", share.id));
        let mut text = fs::read_to_string(&path)
            .unwrap_or_else(|_| format!("# {}\n\nShare: [[{}]]\n", share.title, share.id));
        text.push_str(&format!("\n## {why}\n\n{}\n", detail.trim()));
        write_atomically(&path, &text).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// How many items wait in `review/`.
    pub fn review_count(&self) -> usize {
        entries(&self.review_dir())
            .iter()
            .filter(|p| p.extension().is_some_and(|e| e == "md"))
            .count()
    }

    /// Every item waiting in `review/`, newest share first.
    pub fn reviews(&self) -> Vec<Review> {
        let mut out: Vec<Review> = entries(&self.review_dir())
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "md"))
            .filter_map(|p| {
                let id = p.file_stem()?.to_string_lossy().into_owned();
                self.review(&id)
            })
            .collect();
        out.sort_by(|a, b| b.share_id.cmp(&a.share_id));
        out
    }

    /// One review item by its share id, with the audience of its share so
    /// private items are never shown to another account.
    pub fn review(&self, share_id: &str) -> Option<Review> {
        if !plain_id(share_id) {
            return None;
        }
        let path = self.review_dir().join(format!("{share_id}.md"));
        let text = fs::read_to_string(&path).ok()?;
        let share = self.share(share_id);
        let title = share
            .as_ref()
            .map(|s| s.title.clone())
            .or_else(|| {
                text.lines()
                    .find_map(|l| l.strip_prefix("# ").map(|t| t.trim().to_string()))
            })
            .unwrap_or_else(|| share_id.to_string());
        let audience = match &share {
            Some(s) => Audience::of(s),
            // No share file to establish visibility: never leak to others.
            None => Audience::Only(String::new()),
        };
        Some(Review {
            share_id: share_id.to_string(),
            title,
            text: text.trim().to_string(),
            audience,
            shared_by: share.as_ref().map(|s| s.shared_by.clone()),
            at: share.as_ref().map(|s| s.at.clone()),
        })
    }

    /// Remove `review/<share_id>.md`; returns whether it existed.
    pub fn remove_review(&self, share_id: &str) -> Result<bool, String> {
        if !plain_id(share_id) {
            return Ok(false);
        }
        let path = self.review_dir().join(format!("{share_id}.md"));
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("cannot remove {}: {e}", path.display())),
        }
    }

    /// What the pipeline has done, in order.
    pub fn log(&self) -> Vec<Processed> {
        fs::read_to_string(self.log_path())
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    pub fn append_log(&self, line: &Processed) -> Result<(), String> {
        use std::io::Write;
        let path = self.log_path();
        let dir = self.own_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        let json = serde_json::to_string(line).map_err(|e| e.to_string())?;
        writeln!(file, "{json}").map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// Remove every note, review item and log line: what a rebuild starts from.
    pub fn clear_products(&self) -> Result<(), String> {
        for dir in [self.notes_dir(), self.review_dir()] {
            if dir.exists() {
                fs::remove_dir_all(&dir)
                    .map_err(|e| format!("cannot remove {}: {e}", dir.display()))?;
            }
        }
        match fs::remove_file(self.log_path()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("cannot remove the log: {e}")),
        }
    }

    /// Commit everything in the vault, when anything changed, with its
    /// `README.md` and `index/` written again from the notes.
    pub fn commit(&self, message: &str) -> Result<(), String> {
        self.write_guide()?;
        self.git(&["add", "-A"])?;
        let staged = Command::new("git")
            .args(["diff", "--cached", "--quiet"])
            .current_dir(&self.root)
            .status()
            .map_err(|e| format!("cannot run git: {e}"))?;
        if staged.success() {
            return Ok(());
        }
        self.git(&[
            "-c",
            &format!("user.name={GIT_NAME}"),
            "-c",
            &format!("user.email={GIT_EMAIL}"),
            "commit",
            "-q",
            "--no-verify",
            "-m",
            message,
        ])
    }

    /// Write `README.md`, which says what the vault is and how it is laid
    /// out, and `index/`, the notes of each kind by title, from the notes.
    fn write_guide(&self) -> Result<(), String> {
        let notes = self.notes();
        let dir = self.index_dir();
        if dir.exists() {
            fs::remove_dir_all(&dir)
                .map_err(|e| format!("cannot remove {}: {e}", dir.display()))?;
        }
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let mut counts = Vec::new();
        let known = |n: &&Note| INDEXES.iter().any(|(kind, ..)| *kind == n.kind);
        let other: Vec<&Note> = notes.iter().filter(|n| !known(n)).collect();
        let others = (!other.is_empty()).then_some(("", "other", "Other notes"));
        for (kind, file, title) in INDEXES.into_iter().chain(others) {
            let mut of: Vec<&Note> = match kind {
                "" => other.clone(),
                _ => notes.iter().filter(|n| n.kind == kind).collect(),
            };
            of.sort_by_key(|n| n.title.to_lowercase());
            let path = dir.join(format!("{file}.md"));
            write_atomically(&path, &index_text(title, &of))
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            counts.push((file, title, of.len()));
        }
        let path = self.root.join("README.md");
        write_atomically(&path, &guide_text(&counts))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// The commit the vault is at; none before its first.
    pub fn head(&self) -> Option<String> {
        let out = Command::new("git")
            .args(["rev-parse", "--verify", "-q", "HEAD"])
            .current_dir(&self.root)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// The last push, and how it went; none before the first.
    pub fn pushed(&self) -> Option<Pushed> {
        let text = fs::read_to_string(self.lock_dir().join(PUSHED)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Push the vault to `url`, its branch `main`, and keep how it went:
    /// none when there is nothing to push, as no commit yet, or the last push
    /// to `url` took this commit there already. Nothing is ever forced: a
    /// branch there with commits the vault has not is left alone, and the
    /// push fails.
    pub fn push(&self, url: &str) -> Option<Pushed> {
        let commit = self.head()?;
        if self
            .pushed()
            .is_some_and(|last| last.url == url && last.commit == commit && last.error.is_none())
        {
            return None;
        }
        let out = remote_git()
            .args(["push", "--quiet", url, &format!("HEAD:refs/heads/{BRANCH}")])
            .current_dir(&self.root)
            .output();
        let error = match out {
            Ok(out) if out.status.success() => None,
            Ok(out) => Some(failed_git("push", &out)),
            Err(e) => Some(format!("cannot run git: {e}")),
        };
        let pushed = Pushed {
            url: url.to_string(),
            at: ensemble_core::time::utc(SystemTime::now()),
            commit,
            error,
        };
        let path = self.lock_dir().join(PUSHED);
        let json = serde_json::to_string(&pushed).expect("a push serializes");
        let _ = write_atomically(&path, &json);
        Some(pushed)
    }

    fn git(&self, args: &[&str]) -> Result<(), String> {
        let out = Command::new("git")
            .args(args)
            .current_dir(&self.root)
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!(
                "git {} in {} failed: {}",
                args.first().unwrap_or(&""),
                self.root.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }
}

/// Whether the repository at `url` can be reached from this computer now,
/// as a push would reach it.
pub fn reachable(url: &str) -> Result<(), String> {
    let out = remote_git()
        .args(["ls-remote", "--quiet", "--heads", url])
        .current_dir(std::env::temp_dir())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    match out.status.success() {
        true => Ok(()),
        false => Err(format!(
            "cannot reach {url}: {}",
            failed_git("ls-remote", &out)
        )),
    }
}

/// `git` for a repository elsewhere: it never waits for a password, as no
/// person is there to type one; the computer's SSH keys or Git credential
/// helper sign in.
fn remote_git() -> Command {
    let mut git = Command::new("git");
    git.env("GIT_TERMINAL_PROMPT", "0");
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        git.env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=30",
        );
    }
    git
}

/// What git said when `what` failed.
fn failed_git(what: &str, out: &std::process::Output) -> String {
    let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
    match said.is_empty() {
        true => format!("git {what} failed"),
        false => said,
    }
}

/// One index: the notes of a kind, each a link to its file.
fn index_text(title: &str, notes: &[&Note]) -> String {
    let mut out = format!("# {title}\n\n");
    if notes.is_empty() {
        out.push_str("None yet.\n");
    }
    for note in notes {
        let whose = match &note.audience {
            Audience::Only(person) => format!(" (private, {person}'s)"),
            Audience::Hub => String::new(),
        };
        let title = note.title.replace('[', "\\[").replace(']', "\\]");
        out.push_str(&format!("- [{title}](../notes/{}.md){whose}\n", note.slug));
    }
    out
}

/// The vault's `README.md`: what it is, its indexes with how many notes each
/// lists, and its layout, so a person or another tool can use it without
/// Ensemble.
fn guide_text(counts: &[(&str, &str, usize)]) -> String {
    let indexes: Vec<String> = counts
        .iter()
        .map(|(file, title, n)| format!("- [{title}](index/{file}.md): {n}"))
        .collect();
    format!(
        "# Knowledge vault

Ensemble made this vault from what people shared, and keeps it: it writes
every file here. It is plain Markdown with YAML frontmatter, in Git, for
people to read and for any tool that reads Markdown; Obsidian follows its
`[[links]]`, which name a file without its folder or `.md`.

## Notes by kind

{indexes}

## Layout

| Path | What it is |
|---|---|
| `notes/<slug>.md` | one note per topic; its related notes are linked at its end, under `## Related` |
| `shares/<yyyy>/<mm>/<id>.md` | each share as it arrived, never changed: what the notes are made from |
| `review/<share id>.md` | what Ensemble would not write into a note, and why |
| `index/<kind>.md` | the notes of each kind, by title |
| `README.md` | this |
| `.ensemble/log.jsonl` | what Ensemble did with each share |

## A note's frontmatter

| Field | What it is |
|---|---|
| `kind` | decision, fact, how-to, lesson, commitment, preference or ownership |
| `title` | what it is about |
| `tags` | words to find it by |
| `visibility` | `private`: only its `owner` recalls it; `hub`: everyone on the hub who may recall |
| `owner` | whose a private note is |
| `sources` | the shares it was made from, oldest first, each a link |
| `shared_by` | the people those shares came from |
| `pipeline` | the version of Ensemble's pipeline that last wrote it; {version} now |
| `updated` | when it was last written |

## A share's frontmatter

`id`, `at` (when it arrived), `shared_by` (the account it came from),
`client` (the agent that sent it), `project` (the folder it was shared
from, by name), `visibility` (as a note's) and `title`.

## Changing it

Nobody needs to: Ensemble writes what was shared into the notes, and a
correction is shared as anything else is. Ensemble makes every note again
from the shares when its pipeline changes, so a note changed by hand here is
written over then. Shares are never changed.
",
        indexes = indexes.join("\n"),
        version = crate::PIPELINE_VERSION,
    )
}

/// `---`, the head as YAML, `---`, then the text.
fn with_front_matter<T: Serialize>(head: &T, text: &str) -> String {
    let yaml = serde_norway::to_string(head).expect("a head serializes");
    format!("---\n{}---\n\n{}\n", yaml, text.trim_end())
}

/// The head and the text of a file written by [`with_front_matter`].
fn split_front_matter(file: &str) -> Option<(&str, &str)> {
    let rest = file.strip_prefix("---\n")?;
    let end = rest.find("\n---\n")?;
    Some((&rest[..end + 1], rest[end + 5..].trim_start_matches('\n')))
}

fn read_share(path: &Path) -> Option<Share> {
    let file = fs::read_to_string(path).ok()?;
    let (head, text) = split_front_matter(&file)?;
    let head: ShareHead = serde_norway::from_str(head).ok()?;
    Some(Share {
        id: head.id,
        at: head.at,
        shared_by: head.shared_by,
        client: head.client,
        project: head.project,
        visibility: head.visibility,
        title: head.title,
        text: text.trim_end().to_string(),
    })
}

fn read_note(path: &Path) -> Option<Note> {
    let file = fs::read_to_string(path).ok()?;
    let (head, body) = split_front_matter(&file)?;
    let head: NoteHead = serde_norway::from_str(head).ok()?;
    let (body, related) = split_related(body.trim_end());
    Some(Note {
        slug: path.file_stem()?.to_string_lossy().into_owned(),
        kind: head.kind,
        title: head.title,
        tags: head.tags,
        audience: match head.visibility {
            Visibility::Hub => Audience::Hub,
            // Whose: as written, else whoever shared it first.
            Visibility::Private => Audience::Only(
                head.owner
                    .or_else(|| head.shared_by.first().cloned())
                    .unwrap_or_default(),
            ),
        },
        sources: head
            .sources
            .iter()
            .map(|s| {
                s.trim_start_matches("[[")
                    .trim_end_matches("]]")
                    .to_string()
            })
            .collect(),
        shared_by: head.shared_by,
        pipeline: head.pipeline,
        updated: head.updated,
        body: body.to_string(),
        related,
    })
}

const RELATED: &str = "## Related";

/// Every note slug `note` links to, from its `related` list and any inline
/// `[[slug]]` wikilinks in its body, deduplicated in order, without self-links.
pub fn links_in(note: &Note) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |slug: &str| {
        let slug = slug
            .split(['|', '#'])
            .next()
            .unwrap_or("")
            .trim()
            .trim_end_matches(".md");
        if plain_id(slug) && slug != note.slug && !out.iter().any(|s| s == slug) {
            out.push(slug.to_string());
        }
    };
    for r in &note.related {
        push(r);
    }
    let mut rest = note.body.as_str();
    while let Some(start) = rest.find("[[") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("]]") else { break };
        push(&after[..end]);
        rest = &after[end + 2..];
    }
    out
}

/// Whether `id` is a single safe file stem (no path separators or traversal).
fn plain_id(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('.') && !id.contains(['/', '\\']) && !id.contains("..")
}

/// The `## Related` list after a note's body; nothing when it relates to none.
fn related_section(related: &[String]) -> String {
    if related.is_empty() {
        return String::new();
    }
    let links: Vec<String> = related.iter().map(|s| format!("- [[{s}]]")).collect();
    format!("\n\n{RELATED}\n\n{}", links.join("\n"))
}

/// A note's text as its body and the slugs of its `## Related` list: the last
/// heading of the text, when every line under it is a `- [[link]]`.
fn split_related(text: &str) -> (&str, Vec<String>) {
    let start = if text.starts_with(&format!("{RELATED}\n")) {
        0
    } else {
        match text.rfind(&format!("\n{RELATED}\n")) {
            Some(i) => i + 1,
            None => return (text, Vec::new()),
        }
    };
    let mut related: Vec<String> = Vec::new();
    for line in text[start + RELATED.len()..].lines().map(str::trim) {
        if line.is_empty() {
            continue;
        }
        let slug = line
            .strip_prefix("- [[")
            .and_then(|l| l.strip_suffix("]]"))
            // `[[slug|shown as]]` links to slug.
            .and_then(|l| l.split('|').next())
            .map(str::trim);
        match slug {
            Some(slug) if !slug.is_empty() => {
                if !related.iter().any(|r| r == slug) {
                    related.push(slug.to_string());
                }
            }
            _ => return (text, Vec::new()),
        }
    }
    (text[..start].trim_end(), related)
}

/// The entries of `dir`, sorted; none when it does not exist.
fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| rd.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    out.sort();
    out
}

/// Write through a temporary file in the same directory, so a reader never
/// sees half of it. The temporary name is not `.md`, so no listing picks it up.
fn write_atomically(path: &Path, text: &str) -> io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

/// Microseconds since 1970, never the same twice in this process, so the shares
/// one process adds sort in the order it added them.
fn next_micros() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64);
    let mut last = LAST.load(Ordering::Relaxed);
    loop {
        let next = now.max(last + 1);
        match LAST.compare_exchange(last, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(seen) => last = seen,
        }
    }
}

/// `n` hex digits nobody can guess: from std's randomly keyed hasher, the
/// time and the process.
pub(crate) fn random_hex(n: usize) -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    h.write_u32(std::process::id());
    let hex = format!("{:016x}", h.finish());
    hex[..n.min(16)].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ensemble_core::workspace::testing::TempDir;

    #[test]
    fn a_share_is_kept_as_it_arrived_and_read_back_in_order() {
        let tmp = TempDir::new();
        let vault = Vault::new(tmp.0.join("vault"));
        vault.init().unwrap();
        assert!(vault.exists());
        let first = vault
            .add_share(
                "Ana",
                Some("claude-code"),
                Some("shop"),
                Visibility::Hub,
                " Ports ",
                "We use 8080.\n",
            )
            .unwrap();
        let second = vault
            .add_share(
                "Ana",
                None,
                None,
                Visibility::Private,
                "Second: with \"quotes\"",
                "---\nnot a head\n",
            )
            .unwrap();
        assert!(first.id < second.id, "ids sort in the order shares arrived");
        let year = &first.id[0..4];
        assert!(vault.root().join("shares").join(year).exists());
        let shares = vault.shares();
        assert_eq!(shares.len(), 2);
        let back = shares.iter().find(|s| s.id == first.id).unwrap();
        assert_eq!(back, &first);
        assert_eq!(back.title, "Ports");
        let back = shares.iter().find(|s| s.id == second.id).unwrap();
        assert_eq!(back.text, "---\nnot a head");
        assert_eq!(back.title, "Second: with \"quotes\"");
        assert_eq!(back.visibility, Visibility::Private);
        // A share kept before there was a choice is private.
        let path = vault.share_path(&second.id);
        let file = fs::read_to_string(&path)
            .unwrap()
            .replace("visibility: private\n", "");
        fs::write(&path, file).unwrap();
        let back = vault
            .shares()
            .into_iter()
            .find(|s| s.id == second.id)
            .unwrap();
        assert_eq!(
            (back.visibility, Audience::of(&back)),
            (Visibility::Private, Audience::Only("Ana".into()))
        );
    }

    #[test]
    fn a_related_list_is_the_last_heading_of_links_only() {
        let (body, related) = split_related("Text.\n\n## Related\n\n- [[a]]\n- [[b|B]]\n- [[a]]");
        assert_eq!((body, related), ("Text.", vec!["a".into(), "b".into()]));
        let (body, related) = split_related("## Related\n- [[a]]");
        assert_eq!((body, related), ("", vec!["a".to_string()]));
        for text in [
            "Text.\n\n## Related\n\nSee [[a]].",
            "## Related\n\n- [[a]]\n\n## Later\n\nMore.",
            "Text.\n## Related work\n- [[a]]",
            "Text.",
        ] {
            assert_eq!(split_related(text), (text, Vec::new()), "{text}");
        }
    }

    fn a_note(slug: &str, kind: &str, title: &str, audience: Audience, sources: &[&str]) -> Note {
        Note {
            slug: slug.into(),
            kind: kind.into(),
            title: title.into(),
            tags: Vec::new(),
            audience,
            sources: sources.iter().map(|s| s.to_string()).collect(),
            shared_by: vec!["Ana".into()],
            pipeline: crate::PIPELINE_VERSION,
            updated: "2026-11-27T00:00:00Z".into(),
            body: "Text.".into(),
            related: Vec::new(),
        }
    }

    fn git_out(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn every_kind_of_note_has_an_index() {
        for kind in crate::pipeline::KINDS {
            assert!(INDEXES.iter().any(|(k, ..)| *k == kind), "{kind}");
        }
        assert_eq!(INDEXES.len(), crate::pipeline::KINDS.len());
    }

    #[test]
    fn the_vault_explains_itself_indexes_its_notes_and_links_them_to_their_shares() {
        let tmp = TempDir::new();
        let vault = Vault::new(tmp.0.join("vault"));
        vault.init().unwrap();
        let share = vault
            .add_share("Ana", None, None, Visibility::Hub, "t", "x")
            .unwrap();
        let note = a_note("ports", "fact", "Shop [ports]", Audience::Hub, &[&share.id]);
        vault.write_note(&note).unwrap();
        let mine = a_note(
            "pay",
            "fact",
            "about pay",
            Audience::Only("Ana".into()),
            &[&share.id],
        );
        vault.write_note(&mine).unwrap();
        vault
            .write_note(&a_note("odd", "rumor", "Odd", Audience::Hub, &[]))
            .unwrap();
        vault.write_review(&share, "contradicts", "a").unwrap();
        vault.commit("first").unwrap();

        let file = fs::read_to_string(vault.notes_dir().join("ports.md")).unwrap();
        assert!(
            file.contains(&format!("sources:\n- '[[{}]]'\n", share.id)),
            "{file}"
        );
        assert_eq!(vault.note("ports").unwrap().sources, vec![share.id.clone()]);
        let review =
            fs::read_to_string(vault.review_dir().join(format!("{}.md", share.id))).unwrap();
        assert!(
            review.contains(&format!("Share: [[{}]]\n", share.id)),
            "{review}"
        );

        let facts = fs::read_to_string(vault.root().join("index/facts.md")).unwrap();
        assert_eq!(
            facts,
            "# Facts\n\n- [about pay](../notes/pay.md) (private, Ana's)\n- [Shop \\[ports\\]](../notes/ports.md)\n"
        );
        let decisions = fs::read_to_string(vault.root().join("index/decisions.md")).unwrap();
        assert_eq!(decisions, "# Decisions\n\nNone yet.\n");
        let other = fs::read_to_string(vault.root().join("index/other.md")).unwrap();
        assert!(other.contains("- [Odd](../notes/odd.md)\n"), "{other}");
        let readme = fs::read_to_string(vault.root().join("README.md")).unwrap();
        assert!(
            readme.contains("- [Facts](index/facts.md): 2\n"),
            "{readme}"
        );
        assert!(
            readme.contains("- [Other notes](index/other.md): 1"),
            "{readme}"
        );
        assert!(
            readme.contains(&format!("{} now", crate::PIPELINE_VERSION)),
            "{readme}"
        );
        assert!(vault.root().join(".ensemble").exists() || vault.log().is_empty());
        let tracked = git_out(vault.root(), &["ls-files"]);
        assert!(
            tracked.contains("README.md") && tracked.contains("index/facts.md"),
            "{tracked}"
        );

        // Written again from the notes: an index nothing lists any more goes.
        fs::remove_file(vault.notes_dir().join("odd.md")).unwrap();
        vault.commit("second").unwrap();
        assert!(!vault.root().join("index/other.md").exists());
        assert!(
            !fs::read_to_string(vault.root().join("README.md"))
                .unwrap()
                .contains("Other")
        );
    }

    #[test]
    fn the_vault_is_pushed_one_way_and_how_it_went_is_kept() {
        let tmp = TempDir::new();
        let vault = Vault::new(tmp.0.join("vault"));
        vault.init().unwrap();
        let remote = tmp.0.join("remote.git");
        Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(&remote)
            .status()
            .unwrap();
        let url = remote.to_string_lossy().into_owned();
        reachable(&url).unwrap();
        let missing = tmp.0.join("missing.git").to_string_lossy().into_owned();
        assert!(reachable(&missing).unwrap_err().contains("cannot reach"));

        assert_eq!(vault.push(&url), None, "no commit yet");
        vault
            .add_share("Ana", None, None, Visibility::Private, "t", "x")
            .unwrap();
        vault.commit("first").unwrap();
        let pushed = vault.push(&url).unwrap();
        assert_eq!(pushed.error, None);
        assert_eq!(Some(pushed.commit.clone()), vault.head());
        assert_eq!(git_out(&remote, &["rev-parse", BRANCH]), pushed.commit);
        assert_eq!(vault.pushed(), Some(pushed.clone()));
        assert_eq!(vault.push(&url), None, "there already");

        // A branch there with commits the vault has not is never written over.
        let other = tmp.0.join("other");
        Command::new("git")
            .args(["clone", "-q", "-b", BRANCH, &url])
            .arg(&other)
            .status()
            .unwrap();
        fs::write(other.join("mine.md"), "by hand").unwrap();
        for args in [
            &["add", "-A"][..],
            &[
                "-c",
                "user.name=a",
                "-c",
                "user.email=a@b",
                "commit",
                "-q",
                "-m",
                "by hand",
            ],
            &["push", "-q", "origin", BRANCH],
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&other)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let by_hand = git_out(&remote, &["rev-parse", BRANCH]);
        vault
            .add_share("Ana", None, None, Visibility::Private, "u", "y")
            .unwrap();
        vault.commit("second").unwrap();
        let failed = vault.push(&url).unwrap();
        assert!(failed.error.is_some(), "{failed:?}");
        assert_eq!(git_out(&remote, &["rev-parse", BRANCH]), by_hand);
        assert_eq!(vault.pushed(), Some(failed));

        // Another repository takes the vault from its first commit.
        let elsewhere = tmp.0.join("elsewhere.git");
        Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(&elsewhere)
            .status()
            .unwrap();
        let elsewhere = elsewhere.to_string_lossy().into_owned();
        let pushed = vault.push(&elsewhere).unwrap();
        assert_eq!(
            (pushed.url.as_str(), pushed.error),
            (elsewhere.as_str(), None)
        );
    }

    #[test]
    fn notes_reviews_and_the_log_are_written_and_committed() {
        let tmp = TempDir::new();
        let vault = Vault::new(tmp.0.join("vault"));
        vault.init().unwrap();
        let share = vault
            .add_share("Ana", None, None, Visibility::Private, "t", "x")
            .unwrap();
        let note = Note {
            slug: "ports".into(),
            kind: "fact".into(),
            title: "Ports".into(),
            tags: vec!["net".into()],
            audience: Audience::Only("Ana".into()),
            sources: vec![share.id.clone()],
            shared_by: vec!["Ana".into()],
            pipeline: 1,
            updated: "2026-11-10T00:00:00Z".into(),
            body: "The shop listens on 8080.".into(),
            related: vec!["deploys".into()],
        };
        vault.write_note(&note).unwrap();
        let file = fs::read_to_string(vault.notes_dir().join("ports.md")).unwrap();
        assert!(
            file.ends_with("on 8080.\n\n## Related\n\n- [[deploys]]\n"),
            "{file}"
        );
        assert!(file.contains("visibility: private\nowner: Ana\n"), "{file}");
        assert_eq!(vault.note("ports"), Some(note.clone()));
        assert_eq!(vault.notes(), vec![note.clone()]);
        // A note for the hub names no owner.
        let hub = Note {
            slug: "hub-ports".into(),
            audience: Audience::Hub,
            ..note.clone()
        };
        vault.write_note(&hub).unwrap();
        let file = fs::read_to_string(vault.notes_dir().join("hub-ports.md")).unwrap();
        assert!(
            file.contains("visibility: hub\n") && !file.contains("owner:"),
            "{file}"
        );
        assert_eq!(vault.note("hub-ports"), Some(hub));
        // One written before there was a choice is its first sharer's.
        let old = fs::read_to_string(vault.notes_dir().join("ports.md"))
            .unwrap()
            .replace("visibility: private\nowner: Ana\n", "scope: personal\n");
        fs::write(vault.notes_dir().join("ports.md"), old).unwrap();
        assert_eq!(
            vault.note("ports").unwrap().audience,
            Audience::Only("Ana".into())
        );
        fs::remove_file(vault.notes_dir().join("hub-ports.md")).unwrap();
        vault.write_review(&share, "contradicts", "a").unwrap();
        vault.write_review(&share, "unreadable", "b").unwrap();
        assert_eq!(vault.review_count(), 1, "one file per share");
        let line = Processed {
            share: share.id.clone(),
            pipeline: 1,
            outcome: "notes".into(),
            notes: vec!["ports".into()],
            at: share.at.clone(),
        };
        vault.append_log(&line).unwrap();
        assert_eq!(vault.log(), vec![line]);
        vault.commit("first").unwrap();
        vault.commit("nothing changed: no commit").unwrap();
        let log = std::process::Command::new("git")
            .args(["log", "--format=%an %s"])
            .current_dir(vault.root())
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&log.stdout), "ensemble first\n");

        vault.clear_products().unwrap();
        assert!(vault.notes().is_empty() && vault.log().is_empty());
        assert_eq!(vault.review_count(), 0);
        assert_eq!(vault.shares().len(), 1, "shares are never cleared");
    }

    #[test]
    fn links_in_combines_related_and_inline_wikilinks_without_duplicates_or_traversal() {
        let note = Note {
            slug: "ports".into(),
            kind: "fact".into(),
            title: "Ports".into(),
            tags: Vec::new(),
            audience: Audience::Hub,
            sources: Vec::new(),
            shared_by: Vec::new(),
            pipeline: 1,
            updated: "2026-11-10T00:00:00Z".into(),
            body: "See [[deploys|deploy guide]], [[ports]] (self), [[db#replica]], [[deploys.md]], and [[../secret]]."
                .into(),
            related: vec!["runbook".into(), "deploys".into()],
        };
        assert_eq!(links_in(&note), vec!["runbook", "deploys", "db"]);
    }

    #[test]
    fn reviews_follow_their_share_audience_and_reject_traversal() {
        let tmp = TempDir::new();
        let vault = Vault::new(tmp.0.join("vault"));
        vault.init().unwrap();
        let priv_share = vault
            .add_share("Ana", None, None, Visibility::Private, "Secret note", "x")
            .unwrap();
        let hub_share = vault
            .add_share("Ana", None, None, Visibility::Hub, "Team note", "y")
            .unwrap();
        vault.write_review(&priv_share, "ambiguous", "details").unwrap();
        vault.write_review(&hub_share, "unreadable", "bad json").unwrap();
        // A review file with no matching share stays private to no one.
        fs::write(vault.review_dir().join("orphan.md"), "orphan").unwrap();

        let reviews = vault.reviews();
        assert_eq!(reviews.len(), 3);
        let r_priv = vault.review(&priv_share.id).unwrap();
        assert_eq!(r_priv.audience, Audience::Only("Ana".into()));
        assert_eq!(r_priv.title, "Secret note");
        let r_hub = vault.review(&hub_share.id).unwrap();
        assert_eq!(r_hub.audience, Audience::Hub);
        let r_orphan = vault.review("orphan").unwrap();
        assert_eq!(r_orphan.audience, Audience::Only(String::new()));
        assert!(!r_orphan.audience.sees("Ana"));

        assert!(vault.note("../README").is_none());
        assert!(vault.review("../README").is_none());
        assert!(vault.share("../README").is_none());
        assert!(!vault.remove_review("../README").unwrap());
        assert!(vault.remove_review(&priv_share.id).unwrap());
        assert!(!vault.remove_review(&priv_share.id).unwrap());
        assert!(vault.review(&priv_share.id).is_none());
    }
}

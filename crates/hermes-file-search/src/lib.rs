//! `@` file search: a background walk feeds a nucleo matcher; the UI thread never walks the disk.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ignore::{WalkBuilder, WalkState};
use nucleo::pattern::{CaseMatching, Normalization};
use nucleo::{Config, Nucleo, Utf32String};

const MAX_ROWS: usize = 30;
const REFRESH_AFTER: Duration = Duration::from_secs(30);

/// Payload of one path. The path text itself lives in the matcher column.
struct Entry {
    /// Set only for a non-ASCII path: the matcher column does not round-trip such text.
    original: Option<Box<str>>,
    dir: bool,
    hidden: bool,
}

pub struct FileSearch {
    nucleo: Nucleo<Entry>,
    /// Caller's notify behind the `pending` guard.
    notify: Arc<dyn Fn() + Send + Sync>,
    /// True while no event is wanted: set by the first notify, cleared by `search`.
    pending: Arc<AtomicBool>,
    root: PathBuf,
    respect_gitignore: bool,
    /// True when the index also holds hidden entries (a path component starts with `.`).
    include_hidden: bool,
    /// `None` while a walk runs, else the time the last walk ended.
    finished: Arc<Mutex<Option<Instant>>>,
    cancel: Arc<AtomicBool>,
    /// Last text given to `reparse` (already escaped).
    query: String,
}

impl FileSearch {
    /// `notify` runs on walker and matcher threads whenever new results may be ready.
    pub fn new(notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::with_threads(notify, None)
    }

    /// Test and benchmark support: `threads` = number of matcher threads, `None` = one per CPU.
    pub fn with_threads(notify: Arc<dyn Fn() + Send + Sync>, threads: Option<usize>) -> Self {
        // Starts true: no event before the first query (`search` clears it).
        let pending = Arc::new(AtomicBool::new(true));
        let guard = pending.clone();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if !guard.swap(true, Relaxed) {
                notify();
            }
        });
        Self {
            nucleo: Nucleo::new(Config::DEFAULT.match_paths(), notify.clone(), threads, 1),
            notify,
            pending,
            root: PathBuf::new(),
            respect_gitignore: true,
            include_hidden: false,
            finished: Arc::new(Mutex::new(Some(Instant::now()))),
            cancel: Arc::new(AtomicBool::new(false)),
            query: String::new(),
        }
    }

    /// Start walking `cwd` now, so the first `@` query finds a filled index.
    pub fn warm_up(&mut self, cwd: &Path, respect_gitignore: bool) {
        self.ensure_walk(cwd, respect_gitignore, false);
    }

    /// Top rows for `query`: `@file:path` / `@folder:path/`. Never walks the disk and
    /// blocks at most one `tick(10)`; a walk or match still running shows partial rows.
    pub fn search(
        &mut self,
        cwd: &Path,
        query: &str,
        kind: Option<bool>,
        respect_gitignore: bool,
    ) -> Vec<String> {
        let show_hidden = query.starts_with('.');
        self.ensure_walk(cwd, respect_gitignore, show_hidden);
        self.set_query(query);
        self.pending.store(false, Relaxed);
        self.nucleo.tick(10);
        let mut rows = Vec::new();
        for item in self.nucleo.snapshot().matched_items(..) {
            if rows.len() >= MAX_ROWS {
                break;
            }
            let entry = item.data;
            if kind.is_some_and(|expected| expected != entry.dir) || (entry.hidden && !show_hidden)
            {
                continue;
            }
            let path = match (&entry.original, &item.matcher_columns[0]) {
                (Some(original), _) => &**original,
                (None, Utf32String::Ascii(text)) => &**text,
                (None, Utf32String::Unicode(_)) => continue,
            };
            rows.push(if entry.dir {
                format!("@folder:{path}/")
            } else {
                format!("@file:{path}")
            });
        }
        rows
    }

    fn ensure_walk(&mut self, cwd: &Path, respect_gitignore: bool, want_hidden: bool) {
        if self.root != cwd || self.respect_gitignore != respect_gitignore {
            self.start_walk(cwd, respect_gitignore, want_hidden, true);
            return;
        }
        // First query that starts with `.`: walk again, this time with hidden entries.
        if want_hidden && !self.include_hidden {
            self.start_walk(cwd, respect_gitignore, true, false);
            return;
        }
        let ended = *self.finished.lock().unwrap_or_else(|e| e.into_inner());
        if ended.is_some_and(|at| at.elapsed() >= REFRESH_AFTER) {
            // During the re-walk the menu shows partial results; upgrade
            // path = a second Nucleo instance swapped in when the walk ends.
            self.start_walk(cwd, respect_gitignore, want_hidden, false);
        }
    }

    fn start_walk(
        &mut self,
        cwd: &Path,
        respect_gitignore: bool,
        include_hidden: bool,
        clear_snapshot: bool,
    ) {
        self.include_hidden = include_hidden;
        self.cancel.store(true, Relaxed);
        self.nucleo.restart(clear_snapshot);
        self.cancel = Arc::new(AtomicBool::new(false));
        // A cancelled old walker writes into its own Arc, not this one.
        self.finished = Arc::new(Mutex::new(None));
        self.root = cwd.to_path_buf();
        self.respect_gitignore = respect_gitignore;
        let injector = self.nucleo.injector();
        let (root, cancel, finished, notify) = (
            self.root.clone(),
            self.cancel.clone(),
            self.finished.clone(),
            self.notify.clone(),
        );
        std::thread::spawn(move || {
            let started = Instant::now();
            let count = AtomicUsize::new(0);
            WalkBuilder::new(&root)
                .hidden(!include_hidden)
                .git_ignore(respect_gitignore)
                .git_global(respect_gitignore)
                .git_exclude(respect_gitignore)
                .parents(respect_gitignore)
                .require_git(false)
                .filter_entry(|entry| entry.file_name() != ".git")
                .build_parallel()
                .run(|| {
                    let injector = injector.clone();
                    let (root, cancel, count) = (&root, &cancel, &count);
                    Box::new(move |result| {
                        if cancel.load(Relaxed) {
                            return WalkState::Quit;
                        }
                        let Ok(entry) = result else {
                            return WalkState::Continue;
                        };
                        let Some(rel) = entry.path().strip_prefix(root).ok().and_then(Path::to_str)
                        else {
                            return WalkState::Continue;
                        };
                        if rel.is_empty() || rel.chars().any(char::is_control) {
                            return WalkState::Continue;
                        }
                        let value = Entry {
                            original: (!rel.is_ascii()).then(|| rel.into()),
                            dir: entry.file_type().is_some_and(|t| t.is_dir()),
                            hidden: rel.starts_with('.') || rel.contains("/."),
                        };
                        injector.push(value, |_, columns| columns[0] = rel.into());
                        count.fetch_add(1, Relaxed);
                        WalkState::Continue
                    })
                });
            *finished.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            notify();
            tracing::debug!(
                entries = count.load(Relaxed),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "file search walk finished"
            );
        });
    }

    fn set_query(&mut self, query: &str) {
        let escaped = escape_query(query);
        if escaped == self.query {
            return;
        }
        let append = !self.query.is_empty() && escaped.starts_with(&self.query);
        self.nucleo.pattern.reparse(
            0,
            &escaped,
            CaseMatching::Ignore,
            Normalization::Smart,
            append,
        );
        self.query = escaped;
    }

    /// Test and benchmark support.
    // Plain pub methods instead of a test-support feature.
    pub fn wait_idle(&mut self) {
        while self
            .finished
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
        {
            self.nucleo.tick(10);
        }
        while self.nucleo.tick(10).running {}
    }

    /// Test and benchmark support.
    pub fn item_count(&self) -> u32 {
        self.nucleo.snapshot().item_count()
    }
}

/// Make nucleo take the text literally: a space would split words, and `!` `^` `'` at the
/// start or `$` at the end would be operators. Other characters are already literal.
// The matcher (nucleo) has no escape for a backslash, so a query that starts with `\!`, `\^`, `\'`
// or ends with `\$` loses that backslash; upgrade path = build the atoms without parsing.
fn escape_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len() + 2);
    for (index, c) in query.chars().enumerate() {
        match c {
            ' ' => out.push_str("\\ "),
            '!' | '^' | '\'' if index == 0 => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    if out.ends_with('$') && !out.ends_with("\\$") {
        out.insert(out.len() - 1, '\\');
    }
    out
}

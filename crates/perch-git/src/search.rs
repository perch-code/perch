//! Search the text that the code view can display, on the host with the checkout.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{ChangeStatus, ChangedFile, Rev};

/// The largest file the code view opens.
pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_HITS: usize = 2000;
const MAX_HITS_PER_FILE: usize = 200;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchOptions {
    pub match_case: bool,
    pub whole_word: bool,
    pub regex: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResults {
    pub files: Vec<SearchFile>,
    /// At least one match was omitted to keep the results bounded.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchFile {
    pub path: String,
    pub hits: Vec<SearchHit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SearchHit {
    /// Zero-based line in the complete file.
    pub line: usize,
    /// UTF-8 byte column from the start of that line.
    pub column: usize,
    pub before: String,
    pub matched: String,
    pub after: String,
}

/// The query as `options` read it, ready to match: `None` for a query
/// that is nothing, and the error in a line for a regular expression
/// that does not parse.
pub fn pattern(query: &str, options: SearchOptions) -> Result<Option<regex::Regex>, String> {
    if query.is_empty() {
        return Ok(None);
    }
    let pattern = if options.regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    regex::RegexBuilder::new(&pattern)
        .case_insensitive(!options.match_case)
        .build()
        .map(Some)
        .map_err(|e| describe(&e))
}

/// Nonempty matches on one line, in UTF-8 byte columns.
pub fn line_matches<'a>(
    regex: &'a regex::Regex,
    line: &'a str,
    whole_word: bool,
) -> impl Iterator<Item = (usize, usize)> + 'a {
    line_matches_until(regex, line, whole_word, || false)
}

fn line_matches_until<'a>(
    regex: &'a regex::Regex,
    line: &'a str,
    whole_word: bool,
    cancelled: impl Fn() -> bool + 'a,
) -> impl Iterator<Item = (usize, usize)> + 'a {
    let mut at = 0;
    std::iter::from_fn(move || {
        while at <= line.len() && !cancelled() {
            let m = regex.find_at(line, at)?;
            let (start, end) = (m.start(), m.end());
            if start < end && (!whole_word || is_whole_word(line, start, end)) {
                at = end;
                return Some((start, end));
            }
            // A rejected match can overlap a valid one. Inside a word,
            // every remaining word character has a word character before
            // it, so none can begin the next whole-word match.
            at = next_start(line, start, whole_word);
        }
        None
    })
}

/// Whether the text around a match makes it a word of its own, by VS
/// Code's reading: on each side, the character beyond the match is not
/// one of a word, or the match's own character on that side is not, so
/// that a query of punctuation is whole against the letters beside it.
fn is_whole_word(line: &str, start: usize, end: usize) -> bool {
    let before = line[..start].chars().next_back();
    let first = line[start..end].chars().next();
    let after = line[end..].chars().next();
    let last = line[start..end].chars().next_back();
    let left = before.is_none_or(|c| !word(c)) || first.is_some_and(|c| !word(c));
    let right = after.is_none_or(|c| !word(c)) || last.is_some_and(|c| !word(c));
    left && right
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn next_start(line: &str, start: usize, whole_word: bool) -> usize {
    let mut chars = line[start..].char_indices();
    let Some((_, first)) = chars.next() else {
        return line.len() + 1;
    };
    if whole_word && word(first) {
        return chars
            .find(|(_, c)| !word(*c))
            .map_or(line.len() + 1, |(i, _)| start + i);
    }
    start + first.len_utf8()
}

/// A regular expression's parse error in a line: the regex crate's
/// message is the pattern drawn with a caret under the fault and the
/// reason on the last line, and the reason is what fits in the bar.
fn describe(error: &regex::Error) -> String {
    let text = error.to_string();
    let reason = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().trim_start_matches("error: "))
        .unwrap_or("invalid regular expression");
    let mut chars = reason.chars();
    let first = chars
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    first + chars.as_str()
}

/// Find matches in the checkout's nonignored text files, including untracked
/// files. A cancelled scan returns the matches collected so far.
pub fn search(
    worktree: &Path,
    query: &str,
    options: SearchOptions,
    cancelled: impl Fn() -> bool,
) -> Result<SearchResults, String> {
    search_with_changes(
        worktree,
        query,
        options,
        &[],
        &Rev::Worktree,
        |_| Ok(None),
        cancelled,
    )
}

/// Search changed paths first, using the same head the editor displays.
/// This includes tracked files matched by an ignore rule on disk and scoped
/// files which only exist in the index or a commit.
pub fn search_with_changes(
    worktree: &Path,
    query: &str,
    options: SearchOptions,
    changed: &[ChangedFile],
    head: &Rev,
    mut read_blob: impl FnMut(&str) -> Result<Option<Vec<u8>>, String>,
    cancelled: impl Fn() -> bool,
) -> Result<SearchResults, String> {
    let Some(regex) = pattern(query, options)? else {
        return Ok(SearchResults::default());
    };
    let mut scan = Scan {
        regex,
        whole_word: options.whole_word,
        cancelled,
        count: 0,
        results: SearchResults::default(),
    };
    let open = open_in_worktree(worktree).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    let changed: BTreeMap<_, _> = changed.iter().map(|f| (f.path.as_str(), f)).collect();
    for (&path, &file) in &changed {
        if scan.done() {
            break;
        }
        if file.binary || file.status == ChangeStatus::Deleted {
            continue;
        }
        if let Some(spec) = head.blob_spec(path) {
            if let Some(bytes) = read_blob(&spec)? {
                scan.file(path, &bytes);
            }
        } else {
            scan.disk_file(path, &open, &mut bytes);
        }
    }
    if !scan.done() {
        let walker = crate::tree::worktree_walker(worktree)
            .sort_by_file_name(|a, b| a.cmp(b))
            .build();
        for entry in walker {
            if scan.done() {
                break;
            }
            let entry = match entry {
                Err(e) if e.depth() == Some(0) => return Err(e.to_string()),
                Ok(entry) if entry.file_type().is_some_and(|t| t.is_file()) => entry,
                _ => continue,
            };
            let Ok(relative) = entry.path().strip_prefix(worktree) else {
                continue;
            };
            let Some(path) = relative.to_str() else {
                continue;
            };
            #[cfg(windows)]
            let normalized = path.replace('\\', "/");
            #[cfg(windows)]
            let path = normalized.as_str();
            if changed.contains_key(path) {
                continue;
            }
            scan.disk_file(path, &open, &mut bytes);
        }
    }
    scan.results
        .files
        .sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(scan.results)
}

struct Scan<C> {
    regex: regex::Regex,
    whole_word: bool,
    cancelled: C,
    count: usize,
    results: SearchResults,
}

impl<C: Fn() -> bool> Scan<C> {
    fn done(&self) -> bool {
        (self.cancelled)() || (self.count == MAX_HITS && self.results.truncated)
    }

    fn disk_file(
        &mut self,
        path: &str,
        open: &impl Fn(&Path) -> std::io::Result<File>,
        bytes: &mut Vec<u8>,
    ) {
        let Ok(file) = open(Path::new(path)) else {
            return;
        };
        let Ok(meta) = file.metadata() else { return };
        // Empty files include bwrap mount-point placeholders. A file can
        // also grow while we are reading, so bound the read itself.
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_FILE_BYTES as u64 {
            return;
        }
        bytes.clear();
        if file
            .take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(bytes)
            .is_ok()
        {
            self.file(path, bytes);
        }
    }

    fn file(&mut self, path: &str, bytes: &[u8]) {
        if bytes.len() > MAX_FILE_BYTES || bytes.contains(&0) {
            return;
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            return;
        };
        let mut hits = Vec::new();
        'file: for (line, text) in text.lines().enumerate() {
            if (self.cancelled)() {
                break;
            }
            for (start, end) in
                line_matches_until(&self.regex, text, self.whole_word, &self.cancelled)
            {
                if hits.len() == MAX_HITS_PER_FILE || self.count == MAX_HITS {
                    self.results.truncated = true;
                    break 'file;
                }
                // Trim leading indentation before clipping so deeply indented
                // matches don't carry a bogus ellipsis and blank padding into
                // the narrow drawer, while preserving the exact byte column.
                let prefix = text[..start].trim_start();
                let before = match prefix.char_indices().rev().nth(15) {
                    Some((at, _)) if at > 0 => format!("…{}", &prefix[at..]),
                    _ => prefix.to_string(),
                };
                hits.push(SearchHit {
                    line,
                    column: start,
                    before,
                    matched: excerpt(&text[start..end]),
                    after: excerpt(&text[end..]),
                });
                self.count += 1;
            }
        }
        if !hits.is_empty() {
            self.results.files.push(SearchFile {
                path: path.into(),
                hits,
            });
        }
    }
}

fn excerpt(text: &str) -> String {
    match text.char_indices().nth(60) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// Pin the checkout directory and open each component without following links.
/// A checkout can change between traversal and opening a file, including
/// replacing an enclosing directory with a symlink or a file with a FIFO.
#[cfg(unix)]
fn open_in_worktree(worktree: &Path) -> std::io::Result<impl Fn(&Path) -> std::io::Result<File>> {
    use rustix::fs::{open, openat, Mode, OFlags};

    let directory = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let root = File::from(open(worktree, directory, Mode::empty())?);
    Ok(move |relative: &Path| {
        let mut dir = None;
        let mut parts = relative.components().peekable();
        while let Some(std::path::Component::Normal(name)) = parts.next() {
            let parent = dir.as_ref().unwrap_or(&root);
            if parts.peek().is_none() {
                let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
                return Ok(File::from(openat(parent, name, flags, Mode::empty())?));
            }
            dir = Some(File::from(openat(
                parent,
                name,
                directory | OFlags::NOFOLLOW,
                Mode::empty(),
            )?));
        }
        Err(std::io::ErrorKind::InvalidInput.into())
    })
}

#[cfg(not(unix))]
fn open_in_worktree(worktree: &Path) -> std::io::Result<impl Fn(&Path) -> std::io::Result<File>> {
    std::fs::read_dir(worktree)?;
    let worktree = worktree.to_path_buf();
    Ok(move |relative: &Path| File::open(worktree.join(relative)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn finds_untracked_and_hidden_text_skipping_ignored_large_and_binary_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join(".git")).unwrap();
        fs::write(root.join(".git/config"), "needle").unwrap();
        fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(root.join("ignored.txt"), "needle").unwrap();
        fs::write(root.join("binary"), b"needle\x00").unwrap();
        fs::write(root.join("not-utf8"), b"needle\xff").unwrap();
        fs::write(root.join("large"), "needle".repeat(MAX_FILE_BYTES / 6 + 1)).unwrap();
        fs::write(root.join(".hidden"), "Needle").unwrap();
        fs::write(root.join("untracked"), "first\r\n漢 needle NEEDLE!\r\n").unwrap();
        let found = search(root, "needle", SearchOptions::default(), || false).unwrap();
        assert!(!found.truncated);
        assert_eq!(
            found
                .files
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>(),
            [".hidden", "untracked"]
        );
        let hits = &found.files[1].hits;
        assert_eq!(hits.len(), 2);
        assert_eq!(
            (hits[0].line, hits[0].column, hits[0].after.as_str()),
            (1, 4, " NEEDLE!")
        );
        assert_eq!((hits[1].column, hits[1].matched.as_str()), (11, "NEEDLE"));
    }

    #[test]
    fn query_options_and_clipping_preserve_the_original_position() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = "漢".repeat(500);
        let suffix = "ø".repeat(100);
        fs::write(
            dir.path().join("text"),
            format!("{prefix} XX xxxx x{suffix} xx"),
        )
        .unwrap();
        let options = SearchOptions {
            match_case: true,
            whole_word: true,
            regex: true,
        };
        let found = search(dir.path(), "x{2}", options, || false).unwrap();
        let hits = &found.files[0].hits;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].column, format!("{prefix} XX xxxx x{suffix} ").len());
        assert!(hits[0].before.starts_with('…'));
        assert!(hits[0].before.chars().count() <= 17);
        let long = search(dir.path(), "漢+", options, || false).unwrap();
        assert_eq!(long.files[0].hits[0].matched.chars().count(), 61);
        assert_eq!(long.files[0].hits[0].after.chars().count(), 61);
        assert!(search(dir.path(), "[", options, || false).is_err());
        assert_eq!(
            search(dir.path(), "^", options, || false).unwrap(),
            SearchResults::default()
        );
        assert_eq!(
            search(dir.path(), "", options, || false).unwrap(),
            SearchResults::default()
        );
    }

    #[test]
    fn deeply_indented_lines_trim_leading_whitespace_before_clipping() {
        let dir = tempfile::tempdir().unwrap();
        let indent = " ".repeat(24);
        fs::write(
            dir.path().join("indented.rs"),
            format!("{indent}needle();\n{indent}let x = needle();\n"),
        )
        .unwrap();
        let found = search(dir.path(), "needle", SearchOptions::default(), || false).unwrap();
        let hits = &found.files[0].hits;
        assert_eq!(hits.len(), 2);
        assert_eq!((hits[0].column, hits[0].before.as_str()), (24, ""));
        assert_eq!((hits[1].column, hits[1].before.as_str()), (32, "let x = "));
    }

    #[test]
    fn rejected_whole_words_skip_their_interior_and_still_find_overlaps() {
        let run = "a".repeat(500_000);
        let regex = regex::Regex::new("[a-z]+").unwrap();
        // Left- and right-boundary failures each cost one search through
        // the long run. A per-character retry would exhaust this budget.
        for text in [format!("0{run} yes"), format!("{run}0 yes")] {
            let polls = std::cell::Cell::new(0);
            let found: Vec<_> = line_matches_until(&regex, &text, true, || {
                polls.set(polls.get() + 1);
                polls.get() > 8
            })
            .collect();
            assert_eq!(found, [(text.len() - 3, text.len())]);
        }
        // A punctuation character within the rejected match is a viable
        // start, even when adjacent to a letter on both sides.
        let regex = regex::Regex::new(r"a\.+z|\.+").unwrap();
        assert_eq!(
            line_matches(&regex, "a...zq", true).collect::<Vec<_>>(),
            [(1, 4)]
        );
    }

    #[test]
    fn scoped_files_replace_disk_including_absent_deletions_and_binary_entries() {
        let dir = tempfile::tempdir().unwrap();
        for path in ["edited", "removed", "binary", "other"] {
            fs::write(dir.path().join(path), "match from disk").unwrap();
        }
        let changed = ["edited", "removed", "absent", "binary"].map(|path| ChangedFile {
            path: path.into(),
            status: if path == "removed" {
                ChangeStatus::Deleted
            } else {
                ChangeStatus::Modified
            },
            binary: path == "binary",
            head_blob: None,
            old_path: None,
            additions: 0,
            deletions: 0,
        });
        let result = search_with_changes(
            dir.path(),
            "match",
            SearchOptions::default(),
            &changed,
            &Rev::Sha("commit".into()),
            |spec| {
                assert!(matches!(spec, "commit:edited" | "commit:absent"));
                Ok(Some(b"\n  match from blob".to_vec()))
            },
            || false,
        )
        .unwrap();
        let locations: Vec<_> = result
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.hits[0].line, f.hits[0].column))
            .collect();
        assert_eq!(
            locations,
            [("absent", 1, 2), ("edited", 1, 2), ("other", 0, 0)]
        );
    }

    #[test]
    fn reports_limits_only_when_more_matches_exist_and_keeps_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let query = |root| search(root, "x", SearchOptions::default(), || false).unwrap();
        fs::write(dir.path().join("a"), "x".repeat(MAX_HITS_PER_FILE)).unwrap();
        assert!(!query(dir.path()).truncated);
        fs::write(dir.path().join("a"), "x".repeat(MAX_HITS_PER_FILE + 1)).unwrap();
        fs::write(dir.path().join("z"), "x").unwrap();
        let result = query(dir.path());
        assert!(result.truncated);
        assert_eq!(result.files[0].hits.len(), MAX_HITS_PER_FILE);
        assert_eq!(result.files[1].path, "z");
        for i in 0..MAX_HITS / MAX_HITS_PER_FILE {
            fs::write(
                dir.path().join(i.to_string()),
                "x".repeat(MAX_HITS_PER_FILE),
            )
            .unwrap();
        }
        let result = query(dir.path());
        assert!(result.truncated);
        assert_eq!(
            result.files.iter().map(|f| f.hits.len()).sum::<usize>(),
            MAX_HITS
        );
    }

    #[test]
    fn a_cancelled_search_stops_before_reading_the_next_file() {
        let dir = tempfile::tempdir().unwrap();
        let cancelled = std::cell::Cell::new(false);
        let changes: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|path| ChangedFile {
                path: path.into(),
                old_path: None,
                status: ChangeStatus::Added,
                binary: false,
                head_blob: None,
                additions: 0,
                deletions: 0,
            })
            .collect();
        let result = search_with_changes(
            dir.path(),
            "needle",
            SearchOptions::default(),
            &changes,
            &Rev::Sha("commit".into()),
            |spec| {
                assert_eq!(spec, "commit:a");
                cancelled.set(true);
                Ok(Some(b"needle".to_vec()))
            },
            || cancelled.get(),
        )
        .unwrap();
        assert!(result.files.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn never_follows_a_link_to_a_file_or_an_enclosing_directory() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("file"), "needle").unwrap();
        symlink(outside.path(), root.path().join("subdir")).unwrap();
        symlink(outside.path().join("file"), root.path().join("link")).unwrap();
        assert!(
            search(root.path(), "needle", SearchOptions::default(), || false)
                .unwrap()
                .files
                .is_empty()
        );
        // The changed list can still name regular files from a previous
        // refresh, even after a link replaces one of their components.
        let changed = ["link", "subdir/file"].map(|path| ChangedFile {
            path: path.into(),
            old_path: None,
            status: ChangeStatus::Modified,
            binary: false,
            head_blob: None,
            additions: 0,
            deletions: 0,
        });
        let found = search_with_changes(
            root.path(),
            "needle",
            SearchOptions::default(),
            &changed,
            &Rev::Worktree,
            |_| panic!("worktree changes are read from disk"),
            || false,
        )
        .unwrap();
        assert!(found.files.is_empty());
    }
}

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

const MAX_FILE: u64 = 1024 * 1024;
const MAX_CHANGES: usize = 24;

#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Create {
        path: PathBuf,
        content: String,
    },
    Edit {
        path: PathBuf,
        before: String,
        after: String,
    },
    #[serde(skip)]
    Replace {
        path: PathBuf,
        before: Option<String>,
        after: Option<String>,
    },
    Copy {
        path: PathBuf,
        to: PathBuf,
    },
    Move {
        path: PathBuf,
        to: PathBuf,
    },
    Delete {
        path: PathBuf,
    },
}

#[derive(Clone)]
pub(in crate::native) struct FileChange {
    pub(in crate::native) path: PathBuf,
    pub(in crate::native) before: Option<String>,
    pub(in crate::native) after: Option<String>,
}

#[derive(Clone)]
pub struct Batch {
    root: PathBuf,
    files: Vec<FileChange>,
}

pub(in crate::native) fn checked_path(root: &Path, rel: &Path) -> Result<PathBuf> {
    checked(root, rel)
}

fn checked(root: &Path, rel: &Path) -> Result<PathBuf> {
    ensure!(crate::identity::valid(rel), "Use a relative project path");
    ensure!(
        !super::permissions::protected(rel),
        "Protected project path"
    );
    let mut path = root.to_owned();
    for part in rel.components() {
        let name = part.as_os_str().to_string_lossy().to_ascii_lowercase();
        ensure!(
            !name.contains([':', '\\', '\0'])
                && !name.ends_with(['.', ' '])
                && !matches!(name.as_str(), ".git" | ".env" | "profile" | "auth.json")
                && !name.starts_with(".env."),
            "Protected project path"
        );
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta) => ensure!(!crate::safe_files::is_link(&meta), "Links are not followed"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(path)
}

fn read(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                meta.is_file() && !crate::safe_files::is_link(&meta),
                "Expected a regular file"
            );
            let mut data = String::new();
            fs::File::open(path)?
                .take(MAX_FILE + 1)
                .read_to_string(&mut data)?;
            ensure!(
                data.len() as u64 <= MAX_FILE && !data.contains('\0'),
                "Expected UTF-8 text up to 1 MiB"
            );
            Ok(Some(data))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn snapshot_text(root: &Path, path: &Path) -> Result<Option<String>> {
    read(&checked(root, path)?)
}

pub(super) fn unified_patch(root: &Path, path: &Path, text: &str) -> Result<Change> {
    ensure!(text.len() <= MAX_FILE as usize, "Patch exceeds 1 MiB");
    let before = snapshot_text(root, path)?.context("Patch target does not exist")?;
    let patch = diffy::Patch::from_str(text).context("Expected a unified diff for one file")?;
    let after = diffy::apply(&before, &patch).context("Patch does not match the current file")?;
    Ok(Change::Replace {
        path: path.to_owned(),
        before: Some(before),
        after: Some(after),
    })
}

// Compose the preview in memory. Keep the first on-disk version for conflict
// checks and undo, including when a later step consumes an intermediate copy.
fn merge_step(files: &mut Vec<FileChange>, step: FileChange) -> Result<()> {
    if let Some(content) = &step.after {
        ensure!(
            content.len() as u64 <= MAX_FILE && !content.contains('\0'),
            "{}",
            tr!(
                "Нужен UTF-8 текст до 1 МиБ",
                "Expected UTF-8 text up to 1 MiB"
            )
        );
    }
    if let Some(previous) = files.iter_mut().find(|f| f.path == step.path) {
        ensure!(
            previous.after == step.before,
            "{}",
            tr!("Конфликт операций в группе", "Conflicting changes in batch")
        );
        previous.after = step.after;
    } else {
        files.push(step);
    }
    Ok(())
}

impl Batch {
    pub fn prepare(root: &Path, changes: Vec<Change>) -> Result<Self> {
        ensure!(
            !changes.is_empty() && changes.len() <= MAX_CHANGES,
            "Expected between 1 and 24 changes"
        );
        let root = root.canonicalize()?;
        let mut files: Vec<FileChange> = Vec::new();
        for change in changes {
            let current = |path: &Path| -> Result<Option<String>> {
                let target = checked(&root, path)?;
                if let Some(previous) = files.iter().find(|f| f.path == path) {
                    return Ok(previous.after.clone());
                }
                read(&target)
            };
            let item = match change {
                Change::Create { path, content } => {
                    ensure!(
                        current(&path)?.is_none(),
                        "File already exists: {}",
                        path.display()
                    );
                    FileChange {
                        path,
                        before: None,
                        after: Some(content),
                    }
                }
                Change::Edit {
                    path,
                    before,
                    after,
                } => {
                    let original = current(&path)?
                        .context(tr!("Файл не существует", "File does not exist"))?;
                    let (before, after) = if original.contains("\r\n") {
                        (
                            before.replace("\r\n", "\n").replace('\n', "\r\n"),
                            after.replace("\r\n", "\n").replace('\n', "\r\n"),
                        )
                    } else {
                        (before, after)
                    };
                    ensure!(
                        !before.is_empty(),
                        "{}",
                        tr!("Исходный фрагмент пуст", "Original excerpt is empty")
                    );
                    ensure!(
                        before != after,
                        "{}",
                        tr!(
                            "Замена совпадает с исходным текстом",
                            "Replacement equals original text"
                        )
                    );
                    let count = original.match_indices(&before).count();
                    if count == 0 {
                        let hint = nearest_line_hint(&original, &before);
                        anyhow::bail!(
                            "{}",
                            trf!(
                                "Фрагмент не найден в {}. Перечитай файл или используй search.{}",
                                "Fragment not found in {}. Read the file or use search.{}",
                                path.display(),
                                hint
                            )
                        );
                    }
                    ensure!(
                        count == 1,
                        "{}",
                        trf!(
                            "В {} найдено совпадений: {count}. Добавь соседние строки.",
                            "Found {count} matches in {}. Include adjacent lines.",
                            path.display()
                        )
                    );
                    let updated = original.replacen(&before, &after, 1);
                    FileChange {
                        path,
                        before: Some(original),
                        after: Some(updated),
                    }
                }
                Change::Delete { path } => {
                    let original = current(&path)?
                        .context(tr!("Файл не существует", "File does not exist"))?;
                    FileChange {
                        path,
                        before: Some(original),
                        after: None,
                    }
                }
                Change::Replace {
                    path,
                    before,
                    after,
                } => {
                    ensure!(
                        current(&path)? == before,
                        "File changed while the command ran: {}",
                        path.display()
                    );
                    FileChange {
                        path,
                        before,
                        after,
                    }
                }
                Change::Copy { ref path, ref to } | Change::Move { ref path, ref to } => {
                    let original = current(path)?.context(tr!(
                        "Исходный файл не существует",
                        "Source file does not exist"
                    ))?;
                    ensure!(current(to)?.is_none(), "Destination already exists");
                    ensure!(
                        path != to,
                        "{}",
                        tr!(
                            "Укажи другой путь назначения",
                            "Choose a different destination"
                        )
                    );
                    merge_step(
                        &mut files,
                        FileChange {
                            path: to.clone(),
                            before: None,
                            after: Some(original.clone()),
                        },
                    )?;
                    if matches!(change, Change::Copy { .. }) {
                        continue;
                    }
                    FileChange {
                        path: path.clone(),
                        before: Some(original),
                        after: None,
                    }
                }
            };
            merge_step(&mut files, item)?;
        }
        let mut used = HashSet::new();
        for file in &files {
            let name = file
                .path
                .to_string_lossy()
                .to_lowercase()
                .replace('\\', "/");
            ensure!(used.insert(name), "A file can only appear once in a group");
        }
        files.retain(|file| file.before != file.after);
        ensure!(
            !files.is_empty(),
            "{}",
            tr!("Нет изменений для применения", "No changes to apply")
        );
        Ok(Self { root, files })
    }

    pub fn line_counts(&self) -> Vec<(PathBuf, usize, usize)> {
        self.files
            .iter()
            .map(|file| {
                let (added, removed) =
                    diff_line_counts(file.before.as_deref(), file.after.as_deref());
                (file.path.clone(), added, removed)
            })
            .collect()
    }

    pub fn preview(&self) -> String {
        let mut result = String::new();
        for file in &self.files {
            use std::fmt::Write as _;
            let before = file.before.as_deref().unwrap_or("");
            let after = file.after.as_deref().unwrap_or("");
            let (plus, minus) = diff_line_counts(file.before.as_deref(), file.after.as_deref());
            let _ = writeln!(
                result,
                "\n{} {}  (+{plus} -{minus})",
                match (&file.before, &file.after) {
                    (None, _) => "+",
                    (_, None) => "-",
                    _ => "~",
                },
                file.path.display()
            );
            let patch = diffy::create_patch(before, after);
            let mut emitted = false;
            for hunk in patch.hunks() {
                emitted = true;
                let _ = writeln!(
                    result,
                    "@@ -{},{} +{},{} @@",
                    hunk.old_range().start(),
                    hunk.old_range().len(),
                    hunk.new_range().start(),
                    hunk.new_range().len()
                );
                for line in hunk.lines() {
                    match line {
                        diffy::Line::Context(text) => {
                            let _ = write!(result, "  {text}");
                            if !text.ends_with('\n') {
                                result.push('\n');
                            }
                        }
                        diffy::Line::Delete(text) => {
                            let _ = write!(result, "- {text}");
                            if !text.ends_with('\n') {
                                result.push('\n');
                            }
                        }
                        diffy::Line::Insert(text) => {
                            let _ = write!(result, "+ {text}");
                            if !text.ends_with('\n') {
                                result.push('\n');
                            }
                        }
                    }
                }
            }
            if !emitted && before != after {
                result.push_str(tr!(
                    "Изменены окончания строк.\n",
                    "Line endings changed.\n"
                ));
            }
        }
        result
    }

    pub(in crate::native) fn root(&self) -> &Path {
        &self.root
    }

    pub(in crate::native) fn files(&self) -> &[FileChange] {
        &self.files
    }

    #[allow(dead_code)]
    pub fn apply(self) -> Result<Self> {
        self.apply_ref_checked(|_| Ok(()))
    }

    /// Applies this batch without consuming it on failure, running `pre_write` immediately before
    /// every individual file mutation. On error, rolls back only files whose current disk contents
    /// still match what this batch wrote, never clobbering an unexpected external modification.
    pub(in crate::native) fn apply_ref_checked<F>(&self, mut pre_write: F) -> Result<Self>
    where
        F: FnMut(&FileChange) -> Result<()>,
    {
        for file in &self.files {
            pre_write(file)?;
            ensure!(
                read(&checked(&self.root, &file.path)?)? == file.before,
                "File changed since preview: {}",
                file.path.display()
            );
        }
        let mut dirs = Vec::new();
        for (index, file) in self.files.iter().enumerate() {
            let step_result = pre_write(file).and_then(|()| self.write(file, false, &mut dirs));
            if let Err(error) = step_result {
                let mut failures = Vec::new();
                for done in self.files[..index].iter().rev() {
                    if let Err(error) = self.write(done, true, &mut dirs) {
                        failures.push(format!("{}: {error}", done.path.display()));
                    }
                }
                for dir in dirs.iter().rev() {
                    let _ = fs::remove_dir(dir);
                }
                if failures.is_empty() {
                    bail!(
                        "{}: {error}. Earlier changes rolled back.",
                        file.path.display()
                    );
                }
                bail!(
                    "{}: {error}. Could not roll back: {}",
                    file.path.display(),
                    failures.join("; ")
                );
            }
        }
        let mut inverse = self.clone();
        for file in &mut inverse.files {
            std::mem::swap(&mut file.before, &mut file.after);
        }
        inverse.files.reverse();
        Ok(inverse)
    }

    fn write(&self, item: &FileChange, reverse: bool, dirs: &mut Vec<PathBuf>) -> Result<()> {
        let (before, after) = if reverse {
            (&item.after, &item.before)
        } else {
            (&item.before, &item.after)
        };
        let path = checked(&self.root, &item.path)?;
        ensure!(&read(&path)? == before, "File changed since preview");
        let Some(content) = after else {
            fs::remove_file(path)?;
            return Ok(());
        };
        let parent = path.parent().context(tr!(
            "Родительская папка не найдена",
            "Missing parent directory"
        ))?;
        let mut current = self.root.clone();
        for component in parent.strip_prefix(&self.root)?.components() {
            current.push(component);
            match fs::create_dir(&current) {
                Ok(()) => dirs.push(current.clone()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
            let meta = fs::symlink_metadata(&current)?;
            ensure!(
                meta.is_dir() && !crate::safe_files::is_link(&meta),
                "Invalid parent directory"
            );
        }
        let stage = tempfile::tempdir_in(parent)?;
        crate::platform::protect(stage.path())?;
        let draft = stage.path().join("draft");
        let mut file = fs::File::create_new(&draft)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        ensure!(
            checked(&self.root, &item.path)? == path && &read(&path)? == before,
            "File changed since preview"
        );
        if before.is_some() {
            crate::safe_files::replace(&path, &draft, stage)?;
        } else {
            fs::hard_link(&draft, &path).or_else(|error| {
                // FAT and exFAT do not implement hard links. Use the same exclusive
                // operation on a temporary file that can be renamed without overwrite.
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    return Err(error);
                }
                let mut draft = tempfile::NamedTempFile::new_in(parent)?;
                draft.write_all(content.as_bytes())?;
                draft.as_file().sync_all()?;
                draft
                    .persist_noclobber(&path)
                    .map(|_| ())
                    .map_err(|error| error.error)
            })?;
        }
        Ok(())
    }
}

fn diff_line_counts(before: Option<&str>, after: Option<&str>) -> (usize, usize) {
    let old = before.unwrap_or("");
    let new = after.unwrap_or("");
    if old == new {
        return (0, 0);
    }
    let patch = diffy::create_patch(old, new);
    let mut added = 0usize;
    let mut removed = 0usize;
    for hunk in patch.hunks() {
        for line in hunk.lines() {
            match line {
                diffy::Line::Insert(_) => added += 1,
                diffy::Line::Delete(_) => removed += 1,
                diffy::Line::Context(_) => {}
            }
        }
    }
    (added, removed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::native) enum FileChangeKind {
    Created,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) enum DiffRow {
    HunkHeader(String),
    Context {
        old: usize,
        new: usize,
        text: String,
    },
    Added {
        new: usize,
        text: String,
    },
    Removed {
        old: usize,
        text: String,
    },
    Note(String),
}

#[derive(Clone, Debug)]
pub(in crate::native) struct FileDiffView {
    pub path: PathBuf,
    pub kind: FileChangeKind,
    pub added: usize,
    pub removed: usize,
    pub rows: Vec<DiffRow>,
}

fn strip_line_ending(s: &str) -> String {
    s.trim_end_matches(['\r', '\n']).replace('\t', "    ")
}

/// Finds the closest matching line in `original` to the first non-empty line of `needle`
/// so a failed `edit` immediately shows the actual file text/indentation near the mismatch.
fn nearest_line_hint(original: &str, needle: &str) -> String {
    let target = needle
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if target.len() < 3 {
        return String::new();
    }
    let target_lower = target.to_lowercase();
    let target_tokens: Vec<&str> = target_lower
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|tok| tok.len() >= 2)
        .collect();
    let mut best: Option<(usize, usize, &str)> = None;
    for (idx, raw) in original.lines().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_lowercase();
        let score = if lower == target_lower {
            1_000
        } else if lower.contains(&target_lower) || target_lower.contains(&lower) {
            500 + trimmed.len().min(target.len())
        } else if !target_tokens.is_empty() {
            let hits = target_tokens
                .iter()
                .filter(|&&tok| lower.contains(tok))
                .count();
            if hits == 0 {
                0
            } else {
                hits * 100 / target_tokens.len()
            }
        } else {
            0
        };
        if score >= 50 && best.is_none_or(|(b_score, _, _)| score > b_score) {
            best = Some((score, idx + 1, trimmed));
        }
    }
    let Some((_, line_no, snippet)) = best else {
        return String::new();
    };
    let clipped: String = snippet.chars().take(100).collect();
    trf!(
        " Ближайшая строка L{line_no}: `{clipped}`.",
        " Nearest line L{line_no}: `{clipped}`."
    )
}

fn build_file_diff(path: PathBuf, before: Option<&str>, after: Option<&str>) -> FileDiffView {
    let kind = match (before, after) {
        (None, Some(_)) => FileChangeKind::Created,
        (Some(_), None) => FileChangeKind::Deleted,
        _ => FileChangeKind::Modified,
    };
    let (added, removed) = diff_line_counts(before, after);
    let mut rows = Vec::new();
    match (before, after) {
        (None, Some(new_text)) => {
            for (idx, line) in new_text.lines().enumerate() {
                rows.push(DiffRow::Added {
                    new: idx + 1,
                    text: strip_line_ending(line),
                });
            }
            if rows.is_empty() {
                rows.push(DiffRow::Note(
                    tr!("Создан пустой файл.", "Created an empty file.").to_owned(),
                ));
            }
        }
        (Some(old_text), None) => {
            for (idx, line) in old_text.lines().enumerate() {
                rows.push(DiffRow::Removed {
                    old: idx + 1,
                    text: strip_line_ending(line),
                });
            }
            if rows.is_empty() {
                rows.push(DiffRow::Note(
                    tr!("Удалён пустой файл.", "Deleted an empty file.").to_owned(),
                ));
            }
        }
        (Some(old_text), Some(new_text)) => {
            let patch = diffy::create_patch(old_text, new_text);
            for hunk in patch.hunks() {
                let mut old_ln = hunk.old_range().start();
                let mut new_ln = hunk.new_range().start();
                rows.push(DiffRow::HunkHeader(format!(
                    "@@ -{},{} +{},{} @@",
                    hunk.old_range().start(),
                    hunk.old_range().len(),
                    hunk.new_range().start(),
                    hunk.new_range().len()
                )));
                for line in hunk.lines() {
                    match line {
                        diffy::Line::Context(text) => {
                            rows.push(DiffRow::Context {
                                old: old_ln,
                                new: new_ln,
                                text: strip_line_ending(text),
                            });
                            old_ln += 1;
                            new_ln += 1;
                        }
                        diffy::Line::Delete(text) => {
                            rows.push(DiffRow::Removed {
                                old: old_ln,
                                text: strip_line_ending(text),
                            });
                            old_ln += 1;
                        }
                        diffy::Line::Insert(text) => {
                            rows.push(DiffRow::Added {
                                new: new_ln,
                                text: strip_line_ending(text),
                            });
                            new_ln += 1;
                        }
                    }
                }
            }
            if rows.is_empty() {
                if old_text != new_text {
                    rows.push(DiffRow::Note(
                        tr!("Изменены окончания строк.", "Line endings changed.").to_owned(),
                    ));
                } else {
                    rows.push(DiffRow::Note(
                        tr!("Нет текстовых отличий.", "No textual differences.").to_owned(),
                    ));
                }
            }
        }
        (None, None) => {
            rows.push(DiffRow::Note(
                tr!("Нет данных для сравнения.", "No diff data available.").to_owned(),
            ));
        }
    }
    FileDiffView {
        path,
        kind,
        added,
        removed,
        rows,
    }
}

#[derive(Clone, Debug)]
struct TrackedFile {
    /// First applied baseline (`None` if base is unknown, `Some(None)` if file didn't exist).
    first_base: Option<Option<String>>,
    latest: Option<String>,
}

/// Tracks net applied KarryCode edits per file from first applied baseline to latest version.
#[derive(Clone, Debug, Default)]
pub(in crate::native) struct ChangeLog {
    files: BTreeMap<PathBuf, TrackedFile>,
}

impl ChangeLog {
    /// Records an undo batch returned by `Batch::apply()` (where `file.after` was the
    /// pre-edit content and `file.before` is the newly applied content).
    pub(in crate::native) fn record_applied(&mut self, undo_batch: &Batch) {
        for file in &undo_batch.files {
            let applied_before = file.after.clone();
            let applied_after = file.before.clone();
            let entry = self
                .files
                .entry(file.path.clone())
                .or_insert_with(|| TrackedFile {
                    first_base: Some(applied_before),
                    latest: None,
                });
            entry.latest = applied_after;
            if entry.first_base.as_ref() == Some(&entry.latest) {
                self.files.remove(&file.path);
            }
        }
    }

    pub(in crate::native) fn clear(&mut self) {
        self.files.clear();
    }

    pub(in crate::native) fn file_diff(&self, index: usize) -> Option<FileDiffView> {
        let (path, tracked) = self.files.iter().nth(index)?;
        let Some(base) = &tracked.first_base else {
            return Some(FileDiffView {
                path: path.clone(),
                kind: FileChangeKind::Modified,
                added: 0,
                removed: 0,
                rows: vec![DiffRow::Note(
                    tr!(
                        "Исходная версия файла не сохранена.",
                        "Original baseline for this file is unavailable."
                    )
                    .to_owned(),
                )],
            });
        };
        Some(build_file_diff(
            path.clone(),
            base.as_deref(),
            tracked.latest.as_deref(),
        ))
    }

    pub(in crate::native) fn entries(&self) -> Vec<(PathBuf, Option<(usize, usize)>)> {
        self.files
            .iter()
            .map(|(path, tracked)| {
                let counts = tracked
                    .first_base
                    .as_ref()
                    .map(|base| diff_line_counts(base.as_deref(), tracked.latest.as_deref()));
                (path.clone(), counts)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chained_copy_move_create_is_one_reversible_change() -> Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path();
        fs::write(root.join("a"), "seed")?;
        let batch = Batch::prepare(
            root,
            vec![
                Change::Copy {
                    path: "a".into(),
                    to: "tmp".into(),
                },
                Change::Move {
                    path: "tmp".into(),
                    to: "b".into(),
                },
                Change::Create {
                    path: "c".into(),
                    content: "ok".into(),
                },
            ],
        )?;
        assert_eq!(batch.files().len(), 2);
        let undo = batch.apply()?;
        assert_eq!(fs::read_to_string(root.join("b"))?, "seed");
        assert!(!root.join("tmp").exists());
        undo.apply()?;
        assert!(!root.join("b").exists() && !root.join("c").exists());
        assert_eq!(fs::read_to_string(root.join("a"))?, "seed");
        Ok(())
    }

    #[test]
    fn partial_batch_failure_rolls_back_prior_creates() -> Result<()> {
        let root = tempfile::tempdir()?;
        let items = ["first.txt", "blocking-item", "blocking-item/child.txt"]
            .into_iter()
            .map(|path| Change::Create {
                path: path.into(),
                content: "fixture".into(),
            })
            .collect();
        let batch = Batch::prepare(root.path(), items)?;
        assert!(batch.apply().is_err());
        assert!(!root.path().join("first.txt").exists());
        assert!(!root.path().join("blocking-item").exists());
        Ok(())
    }

    #[test]
    fn batch_checks_conflicts_before_any_write_and_reverts_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::write(root.path().join("old.txt"), "one")?;
        let changes = || {
            vec![
                Change::Create {
                    path: "sub/new.txt".into(),
                    content: "two".into(),
                },
                Change::Edit {
                    path: "old.txt".into(),
                    before: "one".into(),
                    after: "three".into(),
                },
            ]
        };
        let batch = Batch::prepare(root.path(), changes())?;
        fs::write(root.path().join("old.txt"), "changed")?;
        assert!(batch.apply().is_err());
        assert!(!root.path().join("sub").exists());
        fs::write(root.path().join("old.txt"), "one")?;
        let undo = Batch::prepare(root.path(), changes())?.apply()?;
        assert_eq!(fs::read_to_string(root.path().join("sub/new.txt"))?, "two");
        undo.apply()?;
        assert_eq!(fs::read_to_string(root.path().join("old.txt"))?, "one");
        assert!(!root.path().join("sub/new.txt").exists());
        assert!(
            Batch::prepare(
                root.path(),
                vec![Change::Create {
                    path: "../escape".into(),
                    content: "bad".into()
                }]
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn tui12_10_batch_line_counts_and_undo_tracking() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::write(root.path().join("app.rs"), "line1\nline2\nline3\n")?;
        let batch = Batch::prepare(
            root.path(),
            vec![Change::Edit {
                path: "app.rs".into(),
                before: "line2".into(),
                after: "line2_a\nline2_b".into(),
            }],
        )?;
        assert_eq!(batch.line_counts(), vec![(PathBuf::from("app.rs"), 2, 1)]);

        let undo = batch.apply()?;
        let mut log = ChangeLog::default();
        log.record_applied(&undo);
        assert_eq!(log.entries(), vec![(PathBuf::from("app.rs"), Some((2, 1)))]);

        let view = log.file_diff(0).expect("file diff view");
        assert_eq!(view.kind, FileChangeKind::Modified);
        assert_eq!((view.added, view.removed), (2, 1));
        assert!(
            view.rows
                .iter()
                .any(|r| matches!(r, DiffRow::HunkHeader(_)))
        );
        assert!(view.rows.iter().any(|r| matches!(r, DiffRow::Added { .. })));
        assert!(
            view.rows
                .iter()
                .any(|r| matches!(r, DiffRow::Removed { .. }))
        );

        // Undoing reverts net diff back to original baseline -> entry disappears!
        let redo = undo.apply()?;
        log.record_applied(&redo);
        assert!(log.entries().is_empty());

        // Mismatched edit includes nearest-line diagnostic hint
        let err = Batch::prepare(
            root.path(),
            vec![Change::Edit {
                path: PathBuf::from("app.rs"),
                before: "line2_missing".into(),
                after: "line2_new".into(),
            }],
        )
        .err()
        .expect("mismatch error");
        assert!(err.to_string().contains("L2"), "{err}");
        Ok(())
    }
}

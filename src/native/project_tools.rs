use super::{changes, field, files, model_config, read_file};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{collections::VecDeque, fs, io::Read, path::Path};

const INLINE: usize = 6 * 1024;
const RESULT_BYTES: usize = 1024 * 1024;
const RESULTS_CACHE_BYTES: usize = 8 * 1024 * 1024;
const RESULTS_MAX_ENTRIES: usize = 64;
const PERSISTED_RESULTS_BYTES: usize = 256 * 1024;
const PERSISTED_RESULTS_ENTRIES: usize = 6;
const RANGE_CHUNK_BYTES: usize = 8 * 1024;

fn utf8_start(text: &str, mut index: usize) -> usize {
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn utf8_end(text: &str, mut index: usize) -> usize {
    while !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

fn read_range(
    root: &Path,
    relative: &str,
    offset: usize,
    limit: usize,
    auto: bool,
) -> Result<String> {
    let path = files::safe_path(root, relative)?;
    files::check_not_credentials(&path)?;
    let meta = fs::metadata(&path)?;
    if meta.is_dir() {
        anyhow::bail!(tr!(
            "Это папка, а не файл. Используй list для просмотра содержимого.",
            "This path is a directory, not a file. Use list to inspect it."
        ));
    }
    ensure!(
        meta.is_file(),
        tr!(
            "Этот объект не является обычным файлом",
            "This path is not a regular file"
        )
    );

    let mut file = fs::File::open(&path)?;
    let mut chunk = [0u8; RANGE_CHUNK_BYTES];
    let mut pending_utf8: Vec<u8> = Vec::with_capacity(4);
    let mut line_index: usize = 0;
    let mut collected: usize = 0;
    let mut output = String::new();
    let mut current_line = String::new();
    let mut current_line_truncated = false;
    let mut truncated_by_budget = false;
    let mut has_more_lines = false;
    let mut saw_any_byte_on_line = false;

    let flush_line = |output: &mut String,
                      line_num: usize,
                      line: &mut String,
                      line_truncated: &mut bool,
                      collected: &mut usize,
                      truncated_by_budget: &mut bool|
     -> bool {
        if line.ends_with('\r') {
            line.pop();
        }
        let prefix = if output.is_empty() {
            format!("{line_num}: ")
        } else {
            format!("\n{line_num}: ")
        };
        let suffix = if *line_truncated {
            " …[line truncated]"
        } else {
            ""
        };
        let remaining = RESULT_BYTES.saturating_sub(output.len());
        if remaining < prefix.len() + suffix.len() {
            *truncated_by_budget = true;
            line.clear();
            *line_truncated = false;
            return false;
        }
        let allowed_body = remaining - prefix.len() - suffix.len();
        output.push_str(&prefix);
        if line.len() > allowed_body {
            let cut = utf8_start(line, allowed_body);
            output.push_str(&line[..cut]);
            output.push_str(" …[line truncated]");
            *truncated_by_budget = true;
        } else {
            output.push_str(line);
            output.push_str(suffix);
        }
        line.clear();
        *line_truncated = false;
        *collected += 1;
        true
    };

    'read: loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            if !pending_utf8.is_empty() {
                anyhow::bail!(tr!("Файл не в кодировке UTF-8", "File is not valid UTF-8"));
            }
            if saw_any_byte_on_line && line_index >= offset && collected < limit {
                flush_line(
                    &mut output,
                    line_index + 1,
                    &mut current_line,
                    &mut current_line_truncated,
                    &mut collected,
                    &mut truncated_by_budget,
                );
            }
            break;
        }
        let slice = &chunk[..n];
        ensure!(
            !slice.contains(&0),
            tr!(
                "Файл содержит двоичные данные (NUL)",
                "File contains binary data (NUL)"
            )
        );
        let mut combined = Vec::with_capacity(pending_utf8.len() + n);
        combined.extend_from_slice(&pending_utf8);
        combined.extend_from_slice(slice);
        pending_utf8.clear();

        let valid_len = match std::str::from_utf8(&combined) {
            Ok(_) => combined.len(),
            Err(err) if err.error_len().is_none() => {
                pending_utf8.extend_from_slice(&combined[err.valid_up_to()..]);
                err.valid_up_to()
            }
            Err(_) => anyhow::bail!(tr!("Файл не в кодировке UTF-8", "File is not valid UTF-8")),
        };
        let text = &std::str::from_utf8(&combined[..valid_len])?;
        let mut rest = if line_index == 0 && current_line.is_empty() {
            text.strip_prefix('\u{feff}').unwrap_or(text)
        } else {
            *text
        };
        while !rest.is_empty() {
            if let Some(nl) = rest.find('\n') {
                let segment = &rest[..nl];
                rest = &rest[nl + 1..];
                if line_index >= offset {
                    if collected >= limit {
                        has_more_lines = true;
                        break 'read;
                    }
                    let line_cap = RESULT_BYTES.saturating_sub(output.len()).min(RESULT_BYTES);
                    if current_line.len() < line_cap {
                        let room = line_cap - current_line.len();
                        if segment.len() <= room {
                            current_line.push_str(segment);
                        } else {
                            let cut = utf8_start(segment, room);
                            current_line.push_str(&segment[..cut]);
                            current_line_truncated = true;
                            truncated_by_budget = true;
                        }
                    } else if !segment.is_empty() {
                        current_line_truncated = true;
                        truncated_by_budget = true;
                    }
                    let ok = flush_line(
                        &mut output,
                        line_index + 1,
                        &mut current_line,
                        &mut current_line_truncated,
                        &mut collected,
                        &mut truncated_by_budget,
                    );
                    if !ok {
                        has_more_lines = true;
                        break 'read;
                    }
                }
                line_index += 1;
                saw_any_byte_on_line = false;
                if collected >= limit {
                    // Check if more data remains in rest or file
                    if !rest.is_empty() {
                        has_more_lines = true;
                        break 'read;
                    }
                    // Continue loop one step only to see if EOF vs more bytes
                    let mut peek = [0u8; 1];
                    if file.read(&mut peek)? > 0 {
                        has_more_lines = true;
                    }
                    break 'read;
                }
            } else {
                saw_any_byte_on_line = true;
                if line_index >= offset {
                    if collected >= limit {
                        has_more_lines = true;
                        break 'read;
                    }
                    let line_cap = RESULT_BYTES.saturating_sub(output.len()).min(RESULT_BYTES);
                    if current_line.len() < line_cap {
                        let room = line_cap - current_line.len();
                        if rest.len() <= room {
                            current_line.push_str(rest);
                        } else {
                            let cut = utf8_start(rest, room);
                            current_line.push_str(&rest[..cut]);
                            current_line_truncated = true;
                            truncated_by_budget = true;
                        }
                    } else {
                        current_line_truncated = true;
                        truncated_by_budget = true;
                    }
                }
                break;
            }
        }
    }

    if auto && has_more_lines && !truncated_by_budget {
        output.push_str(&format!(
            "\n[More lines · next offset: {}]",
            offset + collected
        ));
    }
    if truncated_by_budget {
        let next_offset = offset + collected.max(1);
        let note = if has_more_lines {
            format!("\n[Truncated at 1 MiB · next offset: {next_offset}]")
        } else {
            format!("\n[Truncated at 1 MiB · end reached after line {next_offset}]")
        };
        if output.len() + note.len() > RESULT_BYTES {
            let keep = utf8_start(&output, RESULT_BYTES.saturating_sub(note.len()));
            output.truncate(keep);
        }
        output.push_str(&note);
    }

    Ok(output)
}

pub(super) fn read(root: &Path, arguments: &Value) -> Result<String> {
    let path = field(arguments, "path");
    let auto = arguments.get("offset").is_none() && arguments.get("limit").is_none();
    if auto && fs::metadata(files::safe_path(root, path)?)?.len() <= files::TEXT_ATTACHMENT_LIMIT {
        let mut text = read_file(root, path)?;
        if text.starts_with('\u{feff}') {
            text.remove(0);
        }
        return Ok(text);
    }
    let offset = arguments["offset"].as_u64().unwrap_or(0).min(100_000) as usize;
    let limit = arguments["limit"].as_u64().unwrap_or(200).clamp(1, 2_000) as usize;
    read_range(root, path, offset, limit, auto)
}

pub(super) fn read_many(root: &Path, arguments: &Value) -> Result<String> {
    let files = arguments["files"]
        .as_array()
        .context("Supply files to read")?;
    ensure!((1..=12).contains(&files.len()), "Supply 1–12 files");
    let mut output = String::new();
    for file in files {
        let path = field(file, "path");
        let result = read(root, file).unwrap_or_else(|error| format!("Could not read: {error:#}"));
        output.push_str(&format!("\n## {path}\n{result}\n"));
    }
    Ok(output)
}

pub(super) fn patch(root: &Path, arguments: &Value) -> Result<Vec<changes::Change>> {
    let files = arguments["files"]
        .as_array()
        .context("Supply files to patch")?;
    ensure!((1..=24).contains(&files.len()), "Supply 1–24 patches");
    files
        .iter()
        .map(|file| {
            changes::unified_patch(root, Path::new(field(file, "path")), field(file, "patch"))
        })
        .collect()
}

#[derive(Clone, Default)]
pub(super) struct Results {
    entries: VecDeque<(String, String)>,
    bytes: usize,
}

fn normalize_result_id(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("Result ")
        .or_else(|| trimmed.strip_prefix("result "))
        .unwrap_or(trimmed)
        .trim()
}

impl Results {
    pub fn from_persisted(items: &[(String, String)]) -> Self {
        let mut out = Self::default();
        for (id, text) in items {
            if id.is_empty() || text.is_empty() || text.len() > RESULT_BYTES {
                continue;
            }
            if out.entries.iter().any(|(existing, _)| existing == id) {
                continue;
            }
            while out.bytes + text.len() > RESULTS_CACHE_BYTES
                || out.entries.len() >= RESULTS_MAX_ENTRIES
            {
                let Some((_, removed)) = out.entries.pop_front() else {
                    break;
                };
                out.bytes -= removed.len();
            }
            out.bytes += text.len();
            out.entries.push_back((id.clone(), text.clone()));
        }
        out
    }

    pub fn to_persisted(&self) -> Vec<(String, String)> {
        let mut kept = Vec::new();
        let mut total = 0usize;
        for (id, text) in self.entries.iter().rev() {
            if kept.len() >= PERSISTED_RESULTS_ENTRIES {
                break;
            }
            if total + text.len() > PERSISTED_RESULTS_BYTES {
                continue;
            }
            total += text.len();
            kept.push((id.clone(), text.clone()));
        }
        kept.reverse();
        kept
    }

    pub fn inline(&mut self, mut text: String) -> String {
        if text.len() <= INLINE {
            return text;
        }
        let truncated = text.len() > RESULT_BYTES;
        text.truncate(utf8_start(&text, RESULT_BYTES.min(text.len())));
        let id = model_config::hash(text.as_bytes())[..16].to_owned();
        let preview = format!(
            "{}\n\n[Result {id} · {} bytes{} · use read_tool_result(id, offset, limit) for more]",
            &text[..utf8_start(&text, INLINE)],
            text.len(),
            if truncated { ", capped at 1 MiB" } else { "" },
        );
        if let Some(pos) = self.entries.iter().position(|(current, _)| current == &id) {
            if let Some(entry) = self.entries.remove(pos) {
                self.entries.push_back(entry);
            }
        } else {
            while self.bytes + text.len() > RESULTS_CACHE_BYTES
                || self.entries.len() >= RESULTS_MAX_ENTRIES
            {
                let Some((_, removed)) = self.entries.pop_front() else {
                    break;
                };
                self.bytes -= removed.len();
            }
            self.bytes += text.len();
            self.entries.push_back((id, text));
        }
        preview
    }

    pub fn read(&mut self, arguments: &Value) -> Result<String> {
        let raw_id = normalize_result_id(field(arguments, "id"));
        let pos = self
            .entries
            .iter()
            .position(|(key, _)| key == raw_id)
            .or_else(|| {
                if raw_id.len() < 8 {
                    return None;
                }
                let mut matches = self
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, (key, _))| key.starts_with(raw_id));
                let (idx, _) = matches.next()?;
                matches.next().is_none().then_some(idx)
            })
            .context(
                "Result expired or is unavailable in this chat. Rerun the source tool if appropriate.",
            )?;
        // Refresh LRU recency on every successful page read.
        if let Some(entry) = self.entries.remove(pos) {
            self.entries.push_back(entry);
        }
        let (id, text) = self.entries.back().expect("just reinserted");
        let offset = arguments["offset"]
            .as_u64()
            .unwrap_or(0)
            .min(text.len() as u64) as usize;
        let limit = arguments["limit"]
            .as_u64()
            .unwrap_or(INLINE as u64)
            .clamp(1, INLINE as u64) as usize;
        let start = utf8_start(text, offset);
        let end = utf8_end(text, (start + limit).min(text.len()));
        Ok(format!(
            "[Result {id}, bytes {start}–{end} of {}]\n{}",
            text.len(),
            &text[start..end]
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn directory_reads_suggest_list_in_both_read_modes() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::create_dir(root.path().join("folder"))?;
        for args in [
            json!({"path":"folder"}),
            json!({"path":"folder", "offset":0}),
        ] {
            let error = read(root.path(), &args).unwrap_err().to_string();
            assert!(error.contains("list"), "{error}");
        }
        assert!(read(root.path(), &json!({"path":"../folder"})).is_err());
        Ok(())
    }

    #[test]
    fn preserves_unicode_across_cached_result_pages() -> Result<()> {
        let data = "ёж".repeat(4_000);
        let id = model_config::hash(data.as_bytes());
        let mut cache = Results::default();
        assert!(cache.inline(data.clone()).contains(&id[..16]));
        let tail = cache.read(&json!({"id": &id[..16], "offset":3_001, "limit":7}))?;
        assert!(tail.ends_with(&data[3_000..3_008]));
        // Normalized "Result <prefix>" lookup works too.
        let prefixed =
            cache.read(&json!({"id": format!("Result {}", &id[..10]), "offset":0, "limit":4}))?;
        assert!(prefixed.contains(&id[..16]));
        // Multiple large entries (> 1 MiB combined) stay cached without evicting each other.
        let big_a = "a".repeat(700 * 1024);
        let id_a = model_config::hash(big_a.as_bytes())[..16].to_owned();
        let big_b = "b".repeat(700 * 1024);
        let id_b = model_config::hash(big_b.as_bytes())[..16].to_owned();
        cache.inline(big_a);
        cache.inline(big_b);
        assert!(
            cache
                .read(&json!({"id": id_a, "offset": 0, "limit": 8}))
                .is_ok()
        );
        assert!(
            cache
                .read(&json!({"id": id_b, "offset": 0, "limit": 8}))
                .is_ok()
        );
        // Compact persistence restores recent moderate entries across restarts.
        let persisted = cache.to_persisted();
        assert!(persisted.iter().any(|(k, _)| k == &id[..16]));
        let mut restored = Results::from_persisted(&persisted);
        assert!(
            restored
                .read(&json!({"id": &id[..16], "offset": 0, "limit": 8}))
                .is_ok()
        );
        Ok(())
    }

    #[test]
    fn prepared_patch_conflicts_if_file_changes_before_review() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("file.txt");
        std::fs::write(&path, "old\n")?;
        let changes = patch(
            root.path(),
            &json!({"files":[{"path":"file.txt","patch":"--- a/file.txt\n+++ b/file.txt\n@@ -1 +1 @@\n-old\n+new\n"}]}),
        )?;
        let batch = changes::Batch::prepare(root.path(), changes)?;
        std::fs::write(&path, "external edit\n")?;
        assert!(batch.apply().is_err());
        assert_eq!(std::fs::read_to_string(path)?, "external edit\n");
        Ok(())
    }

    #[test]
    fn tui12_04_bounded_range_and_huge_line() -> Result<()> {
        let root = tempfile::tempdir()?;
        // 1. Huge single line > 1 MiB + following line: bounded buffer does not fail or exceed 1 MiB
        let mut huge = "a".repeat(1_200_000);
        huge.push_str("\nsecond line\n");
        std::fs::write(root.path().join("huge.log"), huge)?;
        let line2 = read(
            root.path(),
            &json!({"path": "huge.log", "offset": 1, "limit": 1}),
        )?;
        assert_eq!(line2, "2: second line");

        let line1 = read(
            root.path(),
            &json!({"path": "huge.log", "offset": 0, "limit": 1}),
        )?;
        assert!(line1.len() <= RESULT_BYTES);
        assert!(line1.contains("Truncated"));
        assert!(line1.contains("next offset: 1"));

        // 2. read_many with two files where one fails keeps the other readable
        std::fs::write(root.path().join("ok.txt"), "hello\nworld\n")?;
        let many = read_many(
            root.path(),
            &json!({"files": [
                {"path": "ok.txt", "offset": 1, "limit": 1},
                {"path": "missing.txt", "offset": 0, "limit": 5}
            ]}),
        )?;
        assert!(many.contains("2: world"));
        assert!(many.contains("Could not read"));

        let page = read(root.path(), &json!({"path":"huge.log"}))?;
        assert!(page.contains("Truncated") && page.len() <= RESULT_BYTES);
        let text = format!("\u{feff}{}needle\n", "первая строка\n".repeat(9000));
        fs::write(root.path().join("big.txt"), text)?;
        let page = read(root.path(), &json!({"path":"big.txt"}))?;
        assert!(page.starts_with("1: первая") && page.contains("next offset: 200"));
        for query in [
            json!({"query":"needle"}),
            json!({"query":"nee.le","path":"big.txt","regex":true}),
        ] {
            assert!(files::search_project(root.path(), &query)?.contains("big.txt:9001 needle"));
        }
        assert!(files::read_file(root.path(), "big.txt").is_err());
        Ok(())
    }
}

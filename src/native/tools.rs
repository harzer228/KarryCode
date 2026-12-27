use super::{Provider, RequestMode, permissions};
use serde_json::{Map, Value, json};

/// Name of the single tool used before per-action tools; it carries `action` in its arguments.
pub(in crate::native) const LEGACY_TOOL: &str = "project";

const ALL_ACTIONS: &[&str] = &[
    "read",
    "read_many",
    "read_tool_result",
    "list",
    "search",
    "glob",
    "stat",
    "preview",
    "inspect_project",
    "git_status",
    "git_diff",
    "plan",
    "skill",
    "ask_user",
    "web_search",
    "web_fetch",
    "browser",
    "computer_observe",
    "computer_list",
    "computer_input",
    "edit",
    "create_file",
    "apply_changes",
    "apply_patch",
    "extension_author",
    "request_permissions",
    "run",
    "run_task",
    "shell",
    "wait",
    "mcp",
    "delegate",
];

const ROOT_TOOLS: &[&str] = &[
    "read",
    "read_many",
    "list",
    "search",
    "glob",
    "stat",
    "create_file",
    "apply_changes",
    "apply_patch",
    "edit",
];

const TASKS: &[&str] = &[
    "cargo-test",
    "cargo-check",
    "cargo-build",
    "cargo-run",
    "cargo-fetch",
    "node-test",
    "npm-test",
    "npm-build",
    "npm-lint",
    "npm-start",
    "npm-dev",
    "npm-ci",
    "npm-install",
    "python-test",
    "python-run",
    "python-install",
];

/// Actions the model may request in this mode; the dispatch in `run` handles each of them.
pub(super) fn actions(mode: RequestMode) -> Vec<&'static str> {
    let RequestMode {
        diagnose,
        planning,
        worker,
        delegate_limit,
        desktop,
        headless,
        creator,
        browser,
        search,
        mcp,
        sandbox_network: _,
        direct_shell: _,
        greeting: _,
    } = mode;
    if worker {
        return permissions::WORKER_ACTIONS.to_vec();
    }
    if planning {
        let mut actions = permissions::PLAN_ACTIONS.to_vec();
        if headless {
            actions.retain(|name| *name != "ask_user");
        }
        if !search {
            actions.retain(|name| *name != "web_search");
        }
        return actions;
    }
    let mut actions = vec![
        "read",
        "read_many",
        "read_tool_result",
        "list",
        "search",
        "glob",
        "stat",
        "preview",
        "inspect_project",
        "git_status",
        "git_diff",
        "plan",
        "skill",
        "ask_user",
        "web_search",
        "web_fetch",
        "browser",
    ];
    if desktop {
        actions.extend(["computer_observe", "computer_list"]);
    }
    if !diagnose {
        if desktop {
            actions.push("computer_input");
        }
        actions.extend([
            "edit",
            "create_file",
            "apply_changes",
            "apply_patch",
            "request_permissions",
            "run",
            "run_task",
            "shell",
            "wait",
            "mcp",
        ]);
        if delegate_limit > 0 {
            actions.push("delegate");
        }
        if creator && !headless {
            actions.push("extension_author");
        }
    }
    if headless {
        actions.retain(|name| {
            !matches!(
                *name,
                "ask_user"
                    | "request_permissions"
                    | "delegate"
                    | "computer_list"
                    | "computer_observe"
                    | "computer_input"
                    | "mcp"
            )
        });
    }
    actions.retain(|name| match *name {
        "browser" => browser,
        "web_search" => search,
        "mcp" => mcp,
        _ => true,
    });
    actions
}

/// `run` and `run_task` dispatch identically, so the model sees only `run_task`.
fn tool_name(action: &str) -> &str {
    if action == "run" { "run_task" } else { action }
}

/// Tool names exposed to the model in this mode.
pub(super) fn names(mode: RequestMode) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    for action in actions(mode) {
        let name = tool_name(action);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

pub(super) fn known(name: &str) -> bool {
    name.is_empty()
        || name == LEGACY_TOOL
        || ALL_ACTIONS.contains(&name)
        || super::extensions::tool_name(name)
}

fn object(properties: Value, required: &[&str]) -> Value {
    let mut schema = json!({"type":"object","properties":properties});
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema
}

fn string(description: &str) -> Value {
    json!({"type":"string","description":description})
}

fn definition(name: &str, mode: RequestMode) -> (String, Value) {
    let text = json!({"type":"string"});
    let integer = json!({"type":"integer"});
    let (description, mut schema) = match name {
        "read" => (
            "Read a project file. path must be relative to the selected project root, e.g. src/main.rs; avoid absolute paths and parent components (..). For directories use list. Up to 64 KiB directly; use 0-based offset and limit for line ranges of larger UTF-8 files.",
            object(
                json!({"path":text,"offset":integer,"limit":integer}),
                &["path"],
            ),
        ),
        "read_many" => (
            "Read up to 12 UTF-8 project files or bounded line ranges. Each path must be relative to the selected project root, without ..; use list for directories. Offset is zero based.",
            object(
                json!({"files":{"type":"array","maxItems":12,"items":object(json!({
                "path":text,"offset":integer,"limit":integer
            }), &["path"])}}),
                &["files"],
            ),
        ),
        "read_tool_result" => (
            "Read more of a recent tool result using its ID and a UTF-8 byte offset.",
            object(json!({"id":text,"offset":integer,"limit":integer}), &["id"]),
        ),
        "list" => (
            "List a project folder. Use a path relative to the selected project root, without ..; omit path or use . for the root.",
            object(json!({"path":text}), &[]),
        ),
        "search" => (
            "Search text in project files. path is a file or folder relative to the selected project root, without ..; omit it for the root. pattern: glob filter; regex: query is a regex.",
            object(
                json!({"query":text,"path":text,"pattern":text,"regex":{"type":"boolean"}}),
                &["query"],
            ),
        ),
        "glob" => (
            "Find project files by glob, e.g. **/*.rs. path is a folder relative to the selected project root, without ..; omit it for the root.",
            object(json!({"pattern":text,"path":text}), &["pattern"]),
        ),
        "stat" => (
            "Show file or folder type and size. path must be relative to the selected project root, without ..; use . for the root.",
            object(json!({"path":text}), &["path"]),
        ),
        "preview" => (
            "Start/stop local preview serving the project root (entry defaults to index.html; supports subdirs, web MIME types, no-store cache). Pair with browser.",
            object(
                json!({"operation":{"type":"string","enum":["start","stop"]},"entry":text}),
                &[],
            ),
        ),
        "inspect_project" => (
            "Summarize the project and read AGENTS.md.",
            object(json!({}), &[]),
        ),
        "git_status" => ("Show git status.", object(json!({}), &[])),
        "git_diff" => (
            "Show the git diff.",
            object(json!({"staged":{"type":"boolean"}}), &[]),
        ),
        "plan" => {
            let mut fields = json!({
                "operation":{"type":"string","enum":["define"]},
                "goal":text,
                "constraints":{"type":"array","maxItems":12,"items":text}
            });
            let mut step = json!({"id":text,"title":text,"acceptance":text});
            let description = if mode.planning {
                "Draft or revise the complete plan with operation='define', a goal, constraints and ordered steps. Give each step a title and an acceptance check. All steps stay pending until execution."
            } else {
                let status =
                    json!({"type":"string","enum":["pending","in_progress","completed","blocked"]});
                fields["operation"]["enum"] = json!(["define", "update"]);
                fields["id"] = text.clone();
                fields["status"] = status.clone();
                fields["evidence"] = text.clone();
                step["status"] = status;
                step["evidence"] = text;
                "Define a plan with a goal and steps. For an existing plan use operation='update' with id and status or a steps array. Mark work in_progress when it starts. Include evidence for completed or blocked steps."
            };
            fields["steps"] = json!({"type":"array","maxItems":24,"items":object(step, &[])});
            (description, object(fields, &["operation"]))
        }
        "apply_patch" => (
            "Apply a batch of single-file unified diffs to existing project files. Conflicting hunks stop the batch.",
            object(
                json!({"files":{"type":"array","maxItems":24,"items":object(
                    json!({"path":text,"patch":text}), &["path", "patch"]
                )}}),
                &["files"],
            ),
        ),
        "extension_author" => (
            "Inspect, validate, test or propose installing a draft package under .karrycode/extensions/<id>.",
            object(
                json!({
                    "operation":{"type":"string","enum":["guide","validate","test","install"]},
                    "id":text
                }),
                &["operation"],
            ),
        ),
        "skill" => (
            "Load a skill by name, or its resource file by path.",
            object(json!({"name":text,"path":text}), &["name"]),
        ),
        "ask_user" => (
            "Ask the user either one question (text + optional string options) OR a grouped questionnaire (questions array; set multi_select=true for checkboxes). Do not mix formats.",
            object(
                json!({
                    "text": text,
                    "options": {"type": "array", "items": text, "maxItems": 5},
                    "multi_select": {"type": "boolean"},
                    "questions": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 12,
                        "items": object(
                            json!({
                                "title": text,
                                "text": text,
                                "multi_select": {"type": "boolean"},
                                "options": {
                                    "type": "array",
                                    "maxItems": 8,
                                    "items": object(
                                        json!({
                                            "label": text,
                                            "description": text,
                                            "recommended": {"type": "boolean"}
                                        }),
                                        &["label"],
                                    )
                                }
                            }),
                            &["title", "text"],
                        )
                    }
                }),
                &[],
            ),
        ),
        "web_search" => (
            "Search the internet. Keep queries free of private project data.",
            object(json!({"query":text}), &["query"]),
        ),
        "web_fetch" => (
            "Fetch a web page as text.",
            object(json!({"url":text}), &["url"]),
        ),
        "browser" => (
            "Headless host Chrome/Edge (never use shell or computer_list for web pages). Supports resize, eval (JS DOM/overflow check), snapshot, console, screenshot.",
            object(
                json!({
                    "operation":{"type":"string","enum":["navigate","snapshot","console","tabs","new_tab","select_tab","close_tab","click","type","fill","scroll","resize","eval","screenshot"]},
                    "url":text,"node":integer,"selector":text,"text":text,"tab":text,"delta":integer,
                    "width":integer,"height":integer,"mobile":{"type":"boolean"},"expression":text
                }),
                &["operation"],
            ),
        ),
        "computer_list" => (
            "Desktop GUI automation ONLY: use ONLY when explicitly asked to inspect/control external desktop windows; never for coding or web pages (use preview/browser). Lists window IDs; set browsers=true with a short reason for personal browser consent.",
            object(json!({"browsers":{"type":"boolean"},"reason":text}), &[]),
        ),
        "computer_observe" => (
            "Desktop GUI automation ONLY (only when explicitly asked to inspect/control an external desktop app). Read a window tree or screenshot, or focus it. window=desktop shows permitted windows; give a reason for desktop/browsers. Focus before input.",
            object(
                json!({
                    "window":string("ID from computer_list"),
                    "operation":{"type":"string","enum":["tree","screenshot","focus","desktop"]},"reason":text
                }),
                &["window", "operation"],
            ),
        ),
        "computer_input" => (
            "Desktop GUI automation ONLY (only when explicitly asked to control an external desktop app). Send input to the focused, freshly observed window by tree element index or x/y. Verify the returned tree next. Use Ctrl+S/Shift+Tab for shortcuts.",
            object(
                json!({
                    "observation":{"type":"integer","description":"ID from computer_observe"},
                    "operation":{"type":"string","enum":["click","double_click","right_click","scroll","drag","type","key"]},
                    "window":text,"element":integer,"x":integer,"y":integer,"end_x":integer,"end_y":integer,
                    "delta":integer,"text":text,"key":text
                }),
                &["window", "observation", "operation"],
            ),
        ),
        "edit" => (
            "Replace one exact text fragment in a file.",
            object(
                json!({"path":text,"before":text,"after":text,"reason":text}),
                &["path", "before", "after", "reason"],
            ),
        ),
        "create_file" => (
            "Create a file with the given content.",
            object(json!({"path":text,"content":text}), &["path", "content"]),
        ),
        "apply_changes" => (
            "Apply several file changes: create (content), edit (before, after), copy or move (to), delete.",
            object(
                json!({"changes":{"type":"array","minItems":1,"items":object(
                    json!({
                        "kind":{"type":"string","enum":["create","edit","copy","move","delete"]},
                        "path":text,"to":text,"content":text,"before":text,"after":text
                    }),
                    &["kind", "path"],
                )}}),
                &["changes"],
            ),
        ),
        "request_permissions" => (
            "Ask the user to change the permission mode; respect a refusal.",
            object(
                json!({"mode":{"type":"string","enum":["ask","auto","full"]},"reason":text}),
                &["mode", "reason"],
            ),
        ),
        "run_task" => (
            "Run a standard project task; omit task to list them. Set direct=true with reason when host network or real node_modules/dist are required.",
            object(
                json!({"task":{"type":"string","enum":TASKS},"path":text,"direct":{"type":"boolean"},"reason":text}),
                &[],
            ),
        ),
        "shell" => (
            "Run a command in a fresh shell (path relative to project root). Isolated by default; set direct=true with reason for host network, npm/git, or Playwright.",
            object(
                json!({
                    "command":text,
                    "path":string("Working folder"),
                    "timeout":{"type":"integer","description":"Seconds, max 300"},
                    "direct":{"type":"boolean"},
                    "reason":text
                }),
                &["command"],
            ),
        ),
        "wait" => (
            "Pause for 1..=300 seconds to wait for a build, server startup, or external process. The user can interrupt early.",
            object(
                json!({
                    "seconds":{"type":"integer","minimum":1,"maximum":300,"description":"Seconds to wait (1..=300)"},
                    "reason":string("Short reason shown in the live countdown")
                }),
                &["seconds"],
            ),
        ),
        "mcp" => (
            "Call a tool of a connected MCP server.",
            object(
                json!({"server":text,"tool":text,"arguments":{"type":"object"}}),
                &["server", "tool"],
            ),
        ),
        "delegate" => {
            let limit = mode.delegate_limit;
            return (
                format!(
                    "Propose up to {limit} read-only subagents for parallel investigation; the user approves."
                ),
                object(
                    json!({"tasks":{"type":"array","minItems":1,"maxItems":limit,"items":object(
                        json!({
                            "role":{"type":"string","enum":["researcher","reviewer"]},
                            "task":{"type":"string","minLength":1,"maxLength":1000}
                        }),
                        &["role", "task"],
                    )}}),
                    &["tasks"],
                ),
            );
        }
        _ => unreachable!("tool without a definition: {name}"),
    };
    if ROOT_TOOLS.contains(&name) && !mode.planning && !mode.worker {
        schema["properties"]["root"] = json!({"type":"string"});
    }
    (description.to_owned(), schema)
}

/// The `tools` array of a request in the provider's wire format.
pub(super) fn request_tools(
    provider: &Provider,
    mode: RequestMode,
    extensions: &[super::extensions::Tool],
) -> Value {
    let builtin = names(mode).into_iter().map(|name| {
        let (description, parameters) = definition(name, mode);
        (name, description, parameters)
    });
    builtin.chain(extensions.iter().map(|tool| (tool.name.as_str(), tool.description.clone(), tool.schema.clone())))
        .map(|(name, description, parameters)| {
            if provider.responses() {
                json!({"type":"function","name":name,"description":description,"parameters":parameters,"strict":false})
            } else if provider.anthropic() {
                json!({"name":name,"description":description,"input_schema":parameters})
            } else {
                json!({"type":"function","function":{"name":name,"description":description,"parameters":parameters}})
            }
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::native) enum DecodeError {
    Truncated,
    Malformed(String),
}

fn strip_markdown_fence(text: &str) -> &str {
    let trimmed = text.trim();
    if let Some(after_open) = trimmed.strip_prefix("```")
        && let Some(nl) = after_open.find('\n')
        && let Some(inner) = after_open[nl + 1..].trim_end().strip_suffix("```")
    {
        return inner.trim();
    }
    trimmed
}

fn escape_control_chars_in_strings(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    let mut in_string = false;
    let mut escaped = false;
    for ch in input.chars() {
        if in_string {
            if escaped {
                out.push(ch);
                escaped = false;
            } else if ch == '\\' {
                out.push(ch);
                escaped = true;
            } else if ch == '"' {
                out.push(ch);
                in_string = false;
            } else {
                match ch {
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if (c as u32) < 0x20 => {
                        let _ = std::fmt::Write::write_fmt(
                            &mut out,
                            format_args!("\\u{:04x}", c as u32),
                        );
                    }
                    other => out.push(other),
                }
            }
        } else {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
        }
    }
    out
}

fn strip_trailing_commas(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let ch = input[i..].chars().next().unwrap();
        let len = ch.len_utf8();
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if ch == ',' {
            let mut look = i + len;
            while look < bytes.len() && bytes[look].is_ascii_whitespace() {
                look += 1;
            }
            if look < bytes.len() && matches!(bytes[look], b'}' | b']') {
                i += len;
                continue;
            }
            out.push(ch);
        } else {
            out.push(ch);
        }
        i += len;
    }
    out
}

fn escape_invalid_json_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    while let Some(ch) = chars.next() {
        if !in_string {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
            continue;
        }
        if ch == '"' {
            in_string = false;
            out.push(ch);
            continue;
        }
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(&next) = chars.peek() else {
            out.push(ch);
            break;
        };
        if matches!(next, '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't') {
            out.push(ch);
            out.push(chars.next().unwrap());
        } else if next == 'u' {
            let mut look = chars.clone();
            look.next();
            let valid_hex = (0..4).all(|_| look.next().is_some_and(|c| c.is_ascii_hexdigit()));
            if valid_hex {
                out.push(ch);
                out.push(chars.next().unwrap());
            } else {
                out.push_str("\\\\");
                out.push(chars.next().unwrap());
            }
        } else {
            out.push_str("\\\\");
            out.push(chars.next().unwrap());
        }
    }
    out
}

fn normalize_non_json_literals(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let ch = input[i..].chars().next().unwrap();
        let len = ch.len_utf8();
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += len;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            i += len;
            continue;
        }
        if ch.is_ascii_alphabetic() {
            let start = i;
            let mut end = i + len;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            let ident = &input[start..end];
            match ident {
                "undefined" | "NaN" | "Infinity" | "None" => out.push_str("null"),
                "True" => out.push_str("true"),
                "False" => out.push_str("false"),
                _ => out.push_str(ident),
            }
            i = end;
            continue;
        }
        out.push(ch);
        i += len;
    }
    out
}

fn is_harmless_tool_trailer(rest: &str) -> bool {
    let rest = rest.trim();
    if rest.is_empty() {
        return true;
    }
    if rest.chars().all(|ch| ch == '}' || ch.is_whitespace()) {
        return true;
    }
    if !rest.contains('{')
        && (rest.starts_with("</tool_call>")
            || rest.starts_with("<|")
            || rest.starts_with("<\u{ff5c}")
            || rest.starts_with("```"))
    {
        return true;
    }
    false
}

fn extract_object_with_harmless_trailer(candidate: &str) -> Option<Value> {
    let mut de = serde_json::Deserializer::from_str(candidate).into_iter::<Value>();
    let first = de.next()?.ok()?;
    if !first.is_object() {
        return None;
    }
    let rest = &candidate[de.byte_offset()..];
    is_harmless_tool_trailer(rest).then_some(first)
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn parse_tool_object(arguments: &str, depth: u8) -> Result<Value, DecodeError> {
    let text = strip_markdown_fence(arguments.trim_start_matches('\u{feff}'));
    if text.is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Null) => Ok(json!({})),
        Ok(value @ Value::Object(_)) => Ok(value),
        Ok(Value::String(inner)) if depth < 2 => parse_tool_object(&inner, depth + 1),
        Ok(other) => Err(DecodeError::Malformed(format!(
            "expected a JSON object, got {}",
            json_type_name(&other)
        ))),
        Err(err) if err.is_eof() => Err(DecodeError::Truncated),
        Err(err) => {
            // Deterministic, non-inventive cleanup for common complete-but-noisy gateway/model
            // JSON artifacts (bare newlines in strings, invalid escapes, JS/Python literals,
            // trailing commas, leaked stop tags). Never runs for EOF/truncated payloads.
            let escaped = escape_control_chars_in_strings(text);
            let fixed_escapes = escape_invalid_json_escapes(&escaped);
            let cleaned = strip_trailing_commas(&fixed_escapes);
            let normalized = normalize_non_json_literals(&cleaned);
            for candidate in [
                escaped.as_str(),
                fixed_escapes.as_str(),
                cleaned.as_str(),
                normalized.as_str(),
            ] {
                if let Ok(value) = serde_json::from_str::<Value>(candidate) {
                    if value.is_object() {
                        return Ok(value);
                    }
                    if let Value::String(inner) = value
                        && depth < 2
                        && let Ok(unwrapped) = parse_tool_object(&inner, depth + 1)
                    {
                        return Ok(unwrapped);
                    }
                }
                if let Some(obj) = extract_object_with_harmless_trailer(candidate) {
                    return Ok(obj);
                }
            }
            Err(DecodeError::Malformed(err.to_string()))
        }
    }
}

/// Converts a native tool call into the action value handled by `run`, distinguishing
/// truncated/EOF JSON (which must never execute) from syntactically malformed JSON.
pub(in crate::native) fn decode_checked(name: &str, arguments: &str) -> Result<Value, DecodeError> {
    if name.is_empty() || name == LEGACY_TOOL {
        let mut value = parse_tool_object(arguments, 0)?;
        if value.get("action").and_then(Value::as_str).is_some() {
            return Ok(value);
        }
        if let Some(parsed) = super::parse_action(arguments) {
            return Ok(parsed);
        }
        value
            .as_object_mut()
            .filter(|obj| obj.get("action").and_then(Value::as_str).is_some())
            .ok_or_else(|| DecodeError::Malformed("missing string 'action' field".into()))?;
        return Ok(value);
    }
    let mut value = parse_tool_object(arguments, 0)?;
    if super::extensions::tool_name(name) {
        if !value.is_object() {
            return Err(DecodeError::Malformed("expected a JSON object".into()));
        }
        return Ok(json!({"action":name,"input":value}));
    }
    let Some(object) = value.as_object_mut() else {
        return Err(DecodeError::Malformed("expected a JSON object".into()));
    };
    if name == "edit" && !object.get("edit").is_some_and(Value::is_object) {
        let edit: Map<String, Value> = ["path", "before", "after", "reason"]
            .into_iter()
            .filter_map(|key| object.remove(key).map(|value| (key.to_owned(), value)))
            .collect();
        object.insert("edit".into(), Value::Object(edit));
    }
    object.insert("action".into(), json!(name));
    Ok(value)
}

/// Converts a native tool call into the action value handled by `run`.
/// Returns `None` when the arguments are not a JSON object.
#[cfg(test)]
pub(super) fn decode(name: &str, arguments: &str) -> Option<Value> {
    decode_checked(name, arguments).ok()
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Name and arguments to send back to the provider for a recorded call. Older sessions
/// recorded every call as `project` with `action` inside its arguments.
pub(super) fn replay(name: &str, arguments: &str) -> (String, Value) {
    let mut input = serde_json::from_str::<Value>(arguments)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let Value::Object(object) = &mut input else {
        unreachable!()
    };
    let action = object
        .remove("action")
        .and_then(|action| action.as_str().map(str::to_owned));
    let name = match action.as_deref() {
        Some(action) if ALL_ACTIONS.contains(&action) => tool_name(action).to_owned(),
        _ if valid_name(name) && name != LEGACY_TOOL => name.to_owned(),
        Some(action) if valid_name(action) => action.to_owned(),
        _ => LEGACY_TOOL.to_owned(),
    };
    if name == "edit"
        && let Some(Value::Object(edit)) = object.remove("edit")
    {
        for (key, value) in edit {
            object.entry(key).or_insert(value);
        }
    }
    if super::extensions::tool_name(&name)
        && let Some(args) = object.remove("input").filter(Value::is_object)
    {
        return (name, args);
    }
    (name, input)
}

/// A before-hook may rewrite arguments. Check the provider-facing shape again
/// before resolving the project root and asking for any execution permissions.
pub(super) fn validate_rewrite(
    original: &Value,
    action: &Value,
    mode: RequestMode,
    offered: &[super::extensions::Tool],
) -> anyhow::Result<()> {
    if original == action {
        return Ok(());
    }
    let invalid = || {
        anyhow::anyhow!(
            "{}",
            tr!(
                "Плагин вернул недопустимые аргументы инструмента.",
                "The plugin returned invalid tool arguments."
            )
        )
    };
    let name = action["action"].as_str().ok_or_else(invalid)?;
    if original["action"] != name {
        return Err(invalid());
    }
    if super::extensions::tool_name(name) {
        let tool = offered
            .iter()
            .find(|t| t.name == name)
            .ok_or_else(invalid)?;
        return super::extensions::validate_input(&tool.schema, &action["input"])
            .map_err(|_| invalid());
    }
    if !actions(mode).contains(&name) {
        return Err(invalid());
    }
    let mut args = action.clone();
    let obj = args.as_object_mut().ok_or_else(invalid)?;
    obj.remove("action");
    if name == "edit" {
        let Some(Value::Object(edit)) = obj.remove("edit") else {
            return Err(invalid());
        };
        for (k, v) in edit {
            if obj.insert(k, v).is_some() {
                return Err(invalid());
            }
        }
    }
    // The MCP server owns its nested argument schema. The wrapper must still
    // have an object here and match the advertised server/tool fields.
    if name == "mcp"
        && let Some(Value::Object(value)) = obj.get_mut("arguments")
    {
        value.clear();
    }
    let (_, schema) = definition(tool_name(name), mode);
    super::extensions::validate_input(&schema, &args).map_err(|_| invalid())
}

/// Error for a call whose tool name is not one of KarryCode's tools.
pub(super) fn unknown(action: &Value) -> Option<anyhow::Error> {
    let name = action["action"].as_str().unwrap_or_default();
    (!ALL_ACTIONS.contains(&name) && !super::extensions::tool_name(name)).then(|| {
        anyhow::anyhow!(trf!(
            "Неизвестный инструмент «{}». Вызови один из доступных инструментов.",
            "Unknown tool '{}'. Call one of the provided tools.",
            name
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_rewrites_must_match_the_offered_tool() {
        let mode = RequestMode::default();
        let original = json!({"action":"read","path":"one"});
        let check = |action| validate_rewrite(&original, &action, mode, &[]);
        assert!(check(json!({"action":"read","path":"two","offset":0})).is_ok());
        assert!(check(json!({"action":"read","path":true})).is_err());
        assert!(check(json!({"action":"read","path":"x","hidden":true})).is_err());
        assert!(check(json!({"action":"list","path":"two"})).is_err());
        assert!(check(json!({"action":"read","limit":1})).is_err());
        let edit =
            json!({"action":"edit","edit":{"path":"a","before":"A","after":"B","reason":"test"}});
        let mut modified = edit.clone();
        modified["edit"]["after"] = json!("C");
        assert!(validate_rewrite(&edit, &modified, mode, &[]).is_ok());
        modified["after"] = json!("D");
        assert!(validate_rewrite(&edit, &modified, mode, &[]).is_err());
    }

    #[test]
    fn custom_tool_arguments_cannot_override_dispatch_and_round_trip_on_the_wire() {
        let name = "ext_translations_check";
        let inputs = r#"{"key":"greet","action":"shell","input":{"value":"test"}}"#;
        let action = decode(name, inputs).unwrap();
        assert_eq!(action["action"], name);
        assert_eq!(action["input"]["action"], "shell");
        assert_eq!(
            replay(name, &action.to_string()),
            (name.to_owned(), serde_json::from_str(inputs).unwrap())
        );
    }

    #[test]
    fn every_action_has_a_tool_and_every_tool_decodes_to_an_allowed_action() {
        for mode in [
            RequestMode::default(),
            RequestMode {
                desktop: true,
                ..Default::default()
            },
            RequestMode {
                diagnose: true,
                desktop: true,
                ..Default::default()
            },
            RequestMode {
                planning: true,
                ..Default::default()
            },
            RequestMode {
                worker: true,
                ..Default::default()
            },
            RequestMode {
                delegate_limit: 0,
                ..Default::default()
            },
        ] {
            let actions = actions(mode);
            let names = names(mode);
            for action in &actions {
                assert!(ALL_ACTIONS.contains(action));
                assert!(names.contains(&tool_name(action)), "{action}");
            }
            for name in &names {
                let action = decode(name, "{}").unwrap();
                assert!(actions.contains(&action["action"].as_str().unwrap()));
                let (description, schema) = definition(name, mode);
                assert!(!description.is_empty() && description.len() <= 260);
                assert_eq!(schema["type"], "object");
                for required in schema["required"].as_array().into_iter().flatten() {
                    assert!(
                        schema["properties"]
                            .get(required.as_str().unwrap())
                            .is_some()
                    );
                }
            }
        }
    }

    #[test]
    fn plan_tool_only_offers_progress_updates_during_execution() {
        for planning in [true, false] {
            let mode = RequestMode {
                planning,
                ..Default::default()
            };
            let (_, schema) = definition("plan", mode);
            let fields = &schema["properties"];
            let operations = &fields["operation"]["enum"];
            if planning {
                assert_eq!(operations, &json!(["define"]));
            } else {
                assert_eq!(operations, &json!(["define", "update"]));
            }
            for key in ["status", "evidence"] {
                assert_eq!(fields.get(key).is_some(), !planning);
                assert_eq!(
                    fields["steps"]["items"]["properties"].get(key).is_some(),
                    !planning
                );
            }
        }
    }

    #[test]
    fn root_is_offered_exactly_where_tool_root_accepts_it() {
        let project = std::env::temp_dir();
        for name in names(RequestMode {
            desktop: true,
            ..Default::default()
        }) {
            let mut action = decode(name, "{}").unwrap();
            action["root"] = json!("relative");
            let error = permissions::tool_root(permissions::Mode::Full, &project, &action)
                .unwrap_err()
                .to_string();
            let accepted = error != "External folders are available for file tools";
            let offered = definition(name, RequestMode::default()).1["properties"]
                .get("root")
                .is_some();
            assert_eq!(accepted, offered, "{name}");
        }
    }

    #[test]
    fn edit_arguments_are_flat_on_the_wire_and_nested_for_dispatch() {
        let action = decode(
            "edit",
            r#"{"path":"a.rs","before":"x","after":"y","reason":"fix","root":"/srv/p"}"#,
        )
        .unwrap();
        assert_eq!(
            action,
            json!({"action":"edit","root":"/srv/p","edit":{"path":"a.rs","before":"x","after":"y","reason":"fix"}})
        );
        let (name, input) = replay("edit", &action.to_string());
        assert_eq!(name, "edit");
        assert_eq!(
            input,
            json!({"path":"a.rs","before":"x","after":"y","reason":"fix","root":"/srv/p"})
        );
        let legacy =
            r#"{"action":"edit","edit":{"path":"a.rs","before":"x","after":"y","reason":"fix"}}"#;
        assert_eq!(
            decode(LEGACY_TOOL, legacy).unwrap(),
            decode("edit", legacy).unwrap()
        );
    }

    #[test]
    fn legacy_and_unknown_calls_replay_under_valid_names() {
        assert_eq!(
            replay(LEGACY_TOOL, r#"{"action":"read","path":"README.md"}"#),
            ("read".into(), json!({"path":"README.md"}))
        );
        assert_eq!(
            replay(LEGACY_TOOL, r#"{"action":"run","task":"cargo-test"}"#),
            ("run_task".into(), json!({"task":"cargo-test"}))
        );
        assert_eq!(
            replay(LEGACY_TOOL, r#"{"action":"git status"}"#),
            (LEGACY_TOOL.into(), json!({}))
        );
        assert_eq!(
            replay("teleport", r#"{"action":"teleport","to":"moon"}"#),
            ("teleport".into(), json!({"to":"moon"}))
        );
        assert_eq!(replay("read", "not json"), ("read".into(), json!({})));
        let action = decode("teleport", r#"{"to":"moon"}"#).unwrap();
        assert!(unknown(&action).is_some());
        assert!(unknown(&decode("git_status", "").unwrap()).is_none());
        assert!(decode("read", "[1]").is_none());
        assert!(decode("read", r#"{"path":"#).is_none());
        assert!(known("run") && known(LEGACY_TOOL) && !known("teleport"));
    }

    #[test]
    fn tui12_14_ask_user_schema_and_headless_omission() {
        let (_, schema) = definition("ask_user", RequestMode::default());
        let q_props = &schema["properties"]["questions"]["items"]["properties"];
        assert!(q_props.get("title").is_some());
        assert!(q_props.get("text").is_some());
        let opt_props = &q_props["options"]["items"]["properties"];
        assert!(opt_props.get("label").is_some());
        assert!(opt_props.get("description").is_some());
        assert!(opt_props.get("recommended").is_some());
        assert!(q_props.get("multi_select").is_some());

        // Legacy fields preserved
        assert!(schema["properties"].get("text").is_some());
        assert!(schema["properties"].get("options").is_some());
        assert!(schema["properties"].get("multi_select").is_some());

        // Plan mode allows read-only web_fetch always, and web_search when search is enabled
        let plan_with_search = names(RequestMode {
            planning: true,
            search: true,
            ..Default::default()
        });
        assert!(plan_with_search.contains(&"web_search"));
        assert!(plan_with_search.contains(&"web_fetch"));
        let plan_without_search = names(RequestMode {
            planning: true,
            search: false,
            ..Default::default()
        });
        assert!(!plan_without_search.contains(&"web_search"));
        assert!(plan_without_search.contains(&"web_fetch"));

        // Never offered in -p headless mode (normal or planning)
        assert!(
            !names(RequestMode {
                headless: true,
                ..Default::default()
            })
            .contains(&"ask_user")
        );
        assert!(
            !names(RequestMode {
                headless: true,
                planning: true,
                ..Default::default()
            })
            .contains(&"ask_user")
        );
    }

    #[test]
    fn decode_checked_handles_gateway_artifacts_and_never_accepts_truncated_json() {
        // Double-encoded JSON string
        let double = decode_checked("read", r#""{\"path\":\"README.md\"}""#).unwrap();
        assert_eq!(double, json!({"action": "read", "path": "README.md"}));

        // Markdown fence
        let fenced = decode_checked("read", "```json\n{\"path\":\"src/main.rs\"}\n```").unwrap();
        assert_eq!(fenced, json!({"action": "read", "path": "src/main.rs"}));

        // Trailing comma
        let comma = decode_checked("read", r#"{"path":"a.rs",}"#).unwrap();
        assert_eq!(comma, json!({"action": "read", "path": "a.rs"}));

        // Raw newline/tab inside string literal
        let raw_nl = decode_checked(
            "create_file",
            "{\"path\":\"a.txt\",\"content\":\"line1\nline2\t!\"}",
        )
        .unwrap();
        assert_eq!(raw_nl["content"], "line1\nline2\t!");

        // Harmless DeepSeek trailing brace / stop tag after complete JSON object
        let extra_brace = decode_checked("read", r#"{"path":"a.rs"}}"#).unwrap();
        assert_eq!(extra_brace, json!({"action": "read", "path": "a.rs"}));
        let stop_tag = decode_checked("read", r#"{"path":"a.rs"}</tool_call>"#).unwrap();
        assert_eq!(stop_tag, json!({"action": "read", "path": "a.rs"}));
        let ds_tag =
            decode_checked("read", "{\"path\":\"a.rs\"}<\u{ff5c}tool_call_end\u{ff5c}>").unwrap();
        assert_eq!(ds_tag, json!({"action": "read", "path": "a.rs"}));

        // JS/Python literals and invalid regex/Windows escapes inside code arguments
        let js_lit = decode_checked(
            "ext_ctx_execute",
            r#"{"language":"javascript","code":"const re = /\d+\s\w+/; const p = 'C:\Users\demo';","timeout":undefined,"flag":True,"empty":None}"#,
        )
        .unwrap();
        assert_eq!(js_lit["action"], "ext_ctx_execute");
        assert_eq!(js_lit["input"]["language"], "javascript");
        assert!(js_lit["input"]["timeout"].is_null());
        assert_eq!(js_lit["input"]["flag"], true);
        assert!(js_lit["input"]["empty"].is_null());
        assert!(
            js_lit["input"]["code"]
                .as_str()
                .unwrap()
                .contains(r"\d+\s\w+")
        );

        // Truncated EOF JSON MUST remain Truncated (never executed or repaired)
        assert_eq!(
            decode_checked("read", r#"{"path":"a"#).unwrap_err(),
            DecodeError::Truncated
        );
        assert_eq!(
            decode_checked("read", r#""{\"path\":\"a""#).unwrap_err(),
            DecodeError::Truncated
        );

        // Non-EOF malformed JSON or concatenated distinct objects -> Malformed
        assert!(matches!(
            decode_checked("read", "[1, 2]"),
            Err(DecodeError::Malformed(_))
        ));
        assert!(matches!(
            decode_checked("read", r#"{"path":"a" "b"}"#),
            Err(DecodeError::Malformed(_))
        ));
        assert!(matches!(
            decode_checked("read", r#"{"path":"a"}{"path":"b"}"#),
            Err(DecodeError::Malformed(_))
        ));
    }

    #[test]
    fn wait_tool_is_offered_in_code_and_headless_only_with_bounded_schema() {
        let code = actions(RequestMode::default());
        assert!(code.contains(&"wait"));
        let headless = actions(RequestMode {
            headless: true,
            ..Default::default()
        });
        assert!(headless.contains(&"wait"));
        for restricted in [
            RequestMode {
                planning: true,
                ..Default::default()
            },
            RequestMode {
                diagnose: true,
                ..Default::default()
            },
            RequestMode {
                worker: true,
                ..Default::default()
            },
        ] {
            assert!(!actions(restricted).contains(&"wait"));
        }
        let (desc, schema) = definition("wait", RequestMode::default());
        assert!(desc.len() <= 260, "{desc}");
        assert_eq!(schema["required"], json!(["seconds"]));
        assert_eq!(schema["properties"]["seconds"]["minimum"], 1);
        assert_eq!(schema["properties"]["seconds"]["maximum"], 300);
        let decoded = decode("wait", r#"{"seconds":15,"reason":"build finish"}"#).unwrap();
        assert_eq!(decoded["action"], "wait");
        assert_eq!(decoded["seconds"], 15);
        assert_eq!(decoded["reason"], "build finish");
    }
}

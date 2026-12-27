use super::super::{field, subagents, tools};
use super::http::provider_stream_closed;
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    io::BufRead,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) enum Delta {
    Content(String),
    Reasoning(String),
    ToolStream { name: String, bytes: usize },
}

#[derive(Clone, Debug, Default)]
pub(in crate::native) struct Reply {
    pub(in crate::native) content: String,
    pub(in crate::native) reasoning: Option<String>,
    pub(in crate::native) public_summary: Option<String>,
    pub(in crate::native) raw_reasoning: String,
    pub(in crate::native) calls: Vec<ToolCall>,
    pub(in crate::native) wire_blocks: Vec<Value>,
    pub(in crate::native) usage: Usage,
}

#[derive(Clone, Debug, Default)]
pub(in crate::native) struct Usage {
    pub(in crate::native) input: Option<u32>,
    pub(in crate::native) output: Option<u32>,
    pub(in crate::native) cached: Option<u32>,
    pub(in crate::native) cache_write: Option<u32>,
    // Anthropic reports ordinary input and cache counters in separate fields.
    // Keep the original value across partial, possibly repeated SSE events.
    ordinary_input: Option<u32>,
    separate_cache: bool,
    pub(in crate::native) reasoning: Option<u32>,
}

impl Usage {
    fn update(&mut self, value: &Value, anthropic: bool) {
        if !value.is_object() {
            return;
        }
        let number = |name| value[name].as_u64().and_then(|n| u32::try_from(n).ok());
        let nested = |group, name| {
            value[group][name]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
        };
        let merge_nonzero = |next: Option<u32>, prev: Option<u32>| match (next, prev) {
            (Some(n), _) if n > 0 => Some(n),
            (Some(0), Some(p)) if p > 0 => Some(p),
            (Some(0), None) => Some(0),
            (None, p) => p,
            _ => prev,
        };
        let read = number("cache_read_input_tokens");
        let write = number("cache_creation_input_tokens");
        // Only Anthropic Messages reports `input_tokens` separately from cache read/write tokens.
        // OpenAI-compatible proxies may mirror `cache_read_input_tokens` alongside total `prompt_tokens`.
        if anthropic && (read.is_some() || write.is_some()) {
            self.separate_cache = true;
        }
        let raw_input = number("input_tokens").or_else(|| number("prompt_tokens"));
        self.ordinary_input = merge_nonzero(raw_input, self.ordinary_input);
        self.cached = read
            .or_else(|| number("prompt_cache_hit_tokens"))
            .or_else(|| nested("prompt_tokens_details", "cached_tokens"))
            .or_else(|| nested("input_tokens_details", "cached_tokens"))
            .or(self.cached);
        self.cache_write = write
            .or_else(|| nested("prompt_tokens_details", "cache_write_tokens"))
            .or_else(|| nested("input_tokens_details", "cache_write_tokens"))
            .or(self.cache_write);
        let computed_input = self.ordinary_input.map(|n| {
            if self.separate_cache {
                n.saturating_add(self.cached.unwrap_or_default())
                    .saturating_add(self.cache_write.unwrap_or_default())
            } else {
                n
            }
        });
        // Treat a zero total prompt count as unmeasured placeholder so callers keep the estimate.
        self.input = computed_input.filter(|&n| n > 0).or(self.input);
        let raw_output = number("output_tokens").or_else(|| number("completion_tokens"));
        self.output = merge_nonzero(raw_output, self.output);
        self.reasoning = nested("completion_tokens_details", "reasoning_tokens")
            .or_else(|| nested("output_tokens_details", "reasoning_tokens"))
            .filter(|&n| n > 0)
            .or(self.reasoning);
    }
}

#[derive(Debug)]
pub(in crate::native) struct InterruptedStream(pub Option<String>);

impl std::fmt::Display for InterruptedStream {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            // After the one retry the user sees this detail instead of a wrong "disconnected".
            Some(detail) if !detail.is_empty() => out.write_str(detail),
            _ => out.write_str(tr!(
                "Поток ответа провайдера оборвался.",
                "The provider's response stream disconnected."
            )),
        }
    }
}

impl std::error::Error for InterruptedStream {}

#[derive(Debug)]
pub(super) struct OutputTruncated {
    pub(super) output: Option<u32>,
    pub(super) reasoning: Option<u32>,
}

impl std::fmt::Display for OutputTruncated {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(tr!(
            "Сервер прервал ответ по лимиту токенов. Проверь «Выход» в /model.",
            "Provider output limit reached. Check Output in /model."
        ))
    }
}

impl std::error::Error for OutputTruncated {}

#[derive(Clone, Debug, Default)]
pub(in crate::native) struct ToolCall {
    pub(in crate::native) id: String,
    pub(in crate::native) name: String,
    pub(in crate::native) arguments: String,
    pub(in crate::native) malformed_error: Option<String>,
}

fn chat_delta_reasoning(delta: &Value) -> Option<String> {
    if let Some(part) = ["reasoning_content", "reasoning", "thinking"]
        .into_iter()
        .find_map(|field| delta[field].as_str())
        .filter(|part| !part.is_empty())
    {
        return Some(part.to_owned());
    }
    let details = delta["reasoning_details"].as_array()?;
    let mut combined = String::new();
    for item in details {
        if let Some(part) = item["text"]
            .as_str()
            .or_else(|| item["summary"].as_str())
            .filter(|s| !s.is_empty())
        {
            combined.push_str(part);
        }
    }
    (!combined.is_empty()).then_some(combined)
}

fn push_reasoning(reasoning: &mut String, sender: &mpsc::Sender<Delta>, text: &str) {
    if text.is_empty() {
        return;
    }
    // Always stream live reasoning deltas to the UI even past the persisted 32 KiB cap.
    let _ = sender.send(Delta::Reasoning(text.to_owned()));
    if reasoning.len() >= 32 * 1024 {
        return;
    }
    let mut part = String::new();
    for character in text.chars() {
        if reasoning.len() + part.len() + character.len_utf8() > 32 * 1024 {
            break;
        }
        part.push(character);
    }
    reasoning.push_str(&part);
}

fn emit_tool_stream(
    sender: &mpsc::Sender<Delta>,
    name: &str,
    bytes: usize,
    last_name: &mut String,
    last_bytes: &mut usize,
) {
    let changed_name = !name.is_empty() && name != last_name.as_str();
    let advanced = bytes.saturating_sub(*last_bytes) >= 512;
    if changed_name || advanced {
        if !name.is_empty() {
            *last_name = name.to_owned();
        }
        *last_bytes = bytes;
        let _ = sender.send(Delta::ToolStream {
            name: last_name.clone(),
            bytes,
        });
    }
}

pub(super) const STREAM_BYTE_LIMIT: usize = 64 * 1024 * 1024;

#[cfg(test)]
pub(in crate::native) fn decode_stream(
    reader: impl BufRead,
    anthropic: bool,
    canceled: &AtomicBool,
    sender: mpsc::Sender<Delta>,
) -> Result<Reply> {
    decode_stream_mode(reader, anthropic, false, canceled, sender)
}
pub(in crate::native) fn decode_stream_mode(
    mut reader: impl BufRead,
    anthropic: bool,
    responses: bool,
    canceled: &AtomicBool,
    sender: mpsc::Sender<Delta>,
) -> Result<Reply> {
    let mut output = String::new();
    let mut reasoning = String::new();
    let mut public_summary = String::new();
    let mut line = Vec::new();
    let started = std::time::Instant::now();
    let mut complete = false;
    let mut raw_reasoning = String::new();
    let mut tools = std::collections::BTreeMap::<u64, ToolCall>::new();
    let mut last_tool_index: Option<u64> = None;
    let mut wire_blocks = std::collections::BTreeMap::<u64, Value>::new();
    let mut usage = Usage::default();
    let mut tool_stream_name = String::new();
    let mut tool_stream_bytes = 0usize;
    // A provider that ignores `stream: true` answers with one plain body, which
    // has no `data:` lines; keep a capped copy so its error text can be shown.
    let mut plain = String::new();
    let mut saw_event = false;
    let mut pending_data = String::new();
    let mut first_line = true;
    let mut io_failure: Option<std::io::ErrorKind> = None;
    let mut cut_mid_line = false;
    let mut total_bytes = 0usize;
    let mut body_cap_hit = false;
    loop {
        if canceled.load(Ordering::Relaxed) {
            bail!("Canceled");
        }
        ensure!(
            started.elapsed() < Duration::from_secs(900),
            "Provider response exceeded 15 minutes"
        );
        line.clear();
        let eof = match reader.read_until(b'\n', &mut line) {
            Ok(0) => true,
            Ok(n) => {
                total_bytes = total_bytes.saturating_add(n);
                if total_bytes > STREAM_BYTE_LIMIT {
                    body_cap_hit = true;
                    break;
                }
                false
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::UnexpectedEof
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::InvalidData
                        | std::io::ErrorKind::InvalidInput
                        | std::io::ErrorKind::NotConnected
                ) =>
            {
                io_failure = Some(error.kind());
                break;
            }
            Err(error) => return Err(error.into()),
        };
        let event = if eof {
            let trimmed = pending_data.trim();
            if trimmed.is_empty() {
                break;
            }
            if trimmed == "[DONE]" {
                complete = true;
                break;
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(event) => {
                    pending_data.clear();
                    event
                }
                Err(_) => {
                    cut_mid_line = true;
                    break;
                }
            }
        } else {
            let raw_line = match std::str::from_utf8(&line) {
                Ok(line) => line,
                Err(error) if error.error_len().is_none() => {
                    cut_mid_line = true;
                    break;
                }
                Err(error) => {
                    return Err(anyhow::Error::new(error).context(tr!(
                        "Некорректная кодировка UTF-8 в потоке провайдера",
                        "Invalid UTF-8 in provider stream"
                    )));
                }
            };
            let raw_line = if first_line {
                first_line = false;
                raw_line.strip_prefix('\u{feff}').unwrap_or(raw_line)
            } else {
                raw_line
            };
            let ended_with_newline = raw_line.ends_with('\n');
            let stripped = raw_line.trim_end_matches(['\r', '\n']);
            if stripped.is_empty() {
                if pending_data.is_empty() {
                    continue;
                }
                let trimmed = pending_data.trim();
                let parsed = if trimmed == "[DONE]" {
                    complete = true;
                    break;
                } else {
                    serde_json::from_str::<Value>(trimmed)
                };
                pending_data.clear();
                match parsed {
                    Ok(event) => event,
                    Err(error) if error.is_eof() => {
                        cut_mid_line = true;
                        break;
                    }
                    Err(error) => {
                        return Err(anyhow::Error::new(error).context(tr!(
                            "Некорректное событие в потоке провайдера",
                            "Invalid provider stream event"
                        )));
                    }
                }
            } else if stripped.starts_with(':')
                || stripped.starts_with("event:")
                || stripped.starts_with("id:")
                || stripped.starts_with("retry:")
            {
                continue;
            } else if let Some(data) = stripped.strip_prefix("data:") {
                let payload = data.strip_prefix(' ').unwrap_or(data);
                let trimmed = payload.trim();
                if pending_data.is_empty() {
                    if trimmed.is_empty() {
                        continue;
                    }
                    if trimmed == "[DONE]" {
                        complete = true;
                        break;
                    }
                } else {
                    pending_data.push('\n');
                }
                if pending_data.len() + payload.len() > 4 * 1024 * 1024 {
                    return Err(anyhow::anyhow!(tr!(
                        "Событие в потоке провайдера превысило допустимый размер.",
                        "A provider stream event exceeded the maximum size."
                    )));
                }
                pending_data.push_str(payload);
                match serde_json::from_str::<Value>(pending_data.trim()) {
                    Ok(event) => {
                        pending_data.clear();
                        event
                    }
                    Err(error) if error.is_eof() => {
                        if !ended_with_newline {
                            cut_mid_line = true;
                            break;
                        }
                        continue;
                    }
                    Err(_) if !ended_with_newline => {
                        cut_mid_line = true;
                        break;
                    }
                    Err(error) => {
                        return Err(anyhow::Error::new(error).context(tr!(
                            "Некорректное событие в потоке провайдера",
                            "Invalid provider stream event"
                        )));
                    }
                }
            } else {
                if !saw_event && plain.len() < 8192 {
                    plain.push_str(raw_line);
                }
                continue;
            }
        };
        saw_event = true;
        usage.update(&event["usage"], anthropic);
        usage.update(&event["message"]["usage"], anthropic);
        usage.update(&event["response"]["usage"], anthropic);
        if let Some(error) = event.get("error").filter(|error| !error.is_null()) {
            let detail = error["message"]
                .as_str()
                .or(error.as_str())
                .unwrap_or("Provider returned a stream error");
            if provider_stream_closed(detail) {
                let short = detail.chars().take(200).collect::<String>();
                return Err(InterruptedStream(Some(trf!(
                    "Провайдер закрыл поток ответа: {short}",
                    "Provider closed the response stream: {short}"
                )))
                .into());
            }
            let detail = detail.chars().take(1200).collect::<String>();
            if let Some(error) =
                subagents::ConcurrencyError::parse(&event.to_string(), detail.clone())
            {
                return Err(error.into());
            }
            bail!("{detail}");
        }
        if event["type"] == "error" {
            // Responses-style error events carry the text in `message`, not `error`.
            let detail = event["message"].as_str().unwrap_or(tr!(
                "Провайдер вернул ошибку потока",
                "Provider returned a stream error"
            ));
            bail!("{}", detail.chars().take(1200).collect::<String>());
        }
        // The last Chat Completions event can also contain the final text delta.
        // Publish the text, but never return a truncated tool call as a Reply.
        let finish_reason = event["choices"][0]["finish_reason"]
            .as_str()
            .map(str::to_ascii_lowercase);
        let finish_reason = finish_reason.as_deref();
        let truncated = event["delta"]["stop_reason"] == "max_tokens"
            || matches!(finish_reason, Some("length" | "max_tokens"));
        if event["type"] == "message_stop"
            || (event["type"] == "message_delta"
                && matches!(
                    event["delta"]["stop_reason"].as_str(),
                    Some("end_turn" | "tool_use" | "stop_sequence")
                ))
        {
            complete = true;
        }
        if responses {
            match event["type"].as_str() {
                Some("response.output_text.delta") => {
                    if let Some(part) = event["delta"].as_str() {
                        output.push_str(part);
                        let _ = sender.send(Delta::Content(part.to_owned()));
                    }
                }
                Some("response.reasoning_summary_text.delta") => {
                    if let Some(part) = event["delta"].as_str() {
                        push_reasoning(&mut public_summary, &sender, part);
                        if reasoning.len() < 32 * 1024 {
                            reasoning.push_str(part);
                        }
                    }
                }
                Some("response.output_item.added" | "response.output_item.done")
                    if event["item"]["type"] == "function_call" =>
                {
                    let index = event["output_index"].as_u64().unwrap_or(0);
                    let call = tools.entry(index).or_default();
                    let item = &event["item"];
                    if let Some(id) = item["call_id"].as_str() {
                        call.id = id.to_owned();
                    }
                    if let Some(name) = item["name"].as_str() {
                        call.name = name.to_owned();
                    }
                    if let Some(arguments) =
                        item["arguments"].as_str().filter(|arg| !arg.is_empty())
                    {
                        call.arguments = arguments.to_owned();
                    }
                    emit_tool_stream(
                        &sender,
                        &call.name,
                        call.arguments.len(),
                        &mut tool_stream_name,
                        &mut tool_stream_bytes,
                    );
                }
                Some(
                    "response.function_call_arguments.delta"
                    | "response.function_call_arguments.done",
                ) => {
                    let call = tools
                        .entry(event["output_index"].as_u64().unwrap_or(0))
                        .or_default();
                    if let Some(part) = event["delta"].as_str() {
                        call.arguments.push_str(part);
                    } else if let Some(arguments) = event["arguments"].as_str() {
                        call.arguments = arguments.to_owned();
                    }
                    emit_tool_stream(
                        &sender,
                        &call.name,
                        call.arguments.len(),
                        &mut tool_stream_name,
                        &mut tool_stream_bytes,
                    );
                }
                Some("response.output_item.done") if event["item"]["type"] == "reasoning" => {
                    wire_blocks.insert(
                        event["output_index"].as_u64().unwrap_or(0),
                        event["item"].clone(),
                    );
                }
                Some("response.completed") => {
                    complete = true;
                    break;
                }
                Some("response.incomplete")
                    if event["response"]["incomplete_details"]["reason"] == "max_output_tokens" =>
                {
                    return Err(OutputTruncated {
                        output: usage.output,
                        reasoning: usage.reasoning,
                    }
                    .into());
                }
                Some("response.failed" | "response.incomplete") => {
                    bail!(
                        "{}",
                        event["response"]["error"]["message"]
                            .as_str()
                            .unwrap_or("Provider did not complete the response")
                            .chars()
                            .take(1200)
                            .collect::<String>()
                    );
                }
                _ => {}
            }
        } else if anthropic {
            let index = event["index"].as_u64().unwrap_or(0);
            if event["type"] == "content_block_start" {
                let block = &event["content_block"];
                match block["type"].as_str() {
                    Some("tool_use") => {
                        let call = tools.entry(index).or_default();
                        call.id = field(block, "id").to_owned();
                        call.name = field(block, "name").to_owned();
                        if let Some(input) = block.get("input").filter(|input| {
                            input.as_object().is_some_and(|object| !object.is_empty())
                        }) {
                            call.arguments = input.to_string();
                        }
                        emit_tool_stream(
                            &sender,
                            &call.name,
                            call.arguments.len(),
                            &mut tool_stream_name,
                            &mut tool_stream_bytes,
                        );
                    }
                    Some("thinking" | "redacted_thinking") => {
                        wire_blocks.insert(index, block.clone());
                    }
                    _ => {}
                }
            }
            let delta = &event["delta"];
            if let Some(part) = delta["partial_json"].as_str() {
                let call = tools.entry(index).or_default();
                call.arguments.push_str(part);
                emit_tool_stream(
                    &sender,
                    &call.name,
                    call.arguments.len(),
                    &mut tool_stream_name,
                    &mut tool_stream_bytes,
                );
            }
            match delta["type"].as_str() {
                Some("thinking_delta") => {
                    if let Some(part) = delta["thinking"].as_str() {
                        push_reasoning(&mut reasoning, &sender, part);
                        if let Some(block) = wire_blocks.get_mut(&index) {
                            block["thinking"] =
                                json!(format!("{}{part}", field(block, "thinking")));
                        }
                    }
                }
                Some("signature_delta") => {
                    if let Some(block) = wire_blocks.get_mut(&index) {
                        let previous = field(block, "signature");
                        block["signature"] =
                            json!(format!("{previous}{}", field(delta, "signature")));
                    }
                }
                Some("text_delta") => {
                    if let Some(part) = delta["text"].as_str() {
                        output.push_str(part);
                        let _ = sender.send(Delta::Content(part.to_owned()));
                    }
                }

                _ => {}
            }
        } else {
            if matches!(
                finish_reason,
                Some(
                    "stop"
                        | "tool_calls"
                        | "tool_use"
                        | "function_call"
                        | "end_turn"
                        | "stop_sequence"
                        | "eos"
                )
            ) {
                complete = true;
            }
            let delta = &event["choices"][0]["delta"];
            if let Some(part) = chat_delta_reasoning(delta) {
                raw_reasoning.push_str(&part);
                push_reasoning(&mut reasoning, &sender, &part);
            }
            if let Some(text) = delta["content"].as_str() {
                output.push_str(text);
                let _ = sender.send(Delta::Content(text.to_owned()));
            }
            if let Some(calls) = delta["tool_calls"].as_array() {
                for delta in calls {
                    let delta_id = delta["id"].as_str().filter(|id| !id.is_empty());
                    let mut index = if let Some(explicit) = delta["index"].as_u64() {
                        explicit
                    } else if let Some(id) = delta_id {
                        tools
                            .iter()
                            .find_map(|(&idx, existing)| (existing.id == id).then_some(idx))
                            .unwrap_or_else(|| tools.keys().next_back().map_or(0, |k| k + 1))
                    } else {
                        last_tool_index.unwrap_or(0)
                    };
                    if let Some(id) = delta_id
                        && let Some(existing) = tools.get(&index)
                        && !existing.id.is_empty()
                        && existing.id != id
                    {
                        index = tools
                            .iter()
                            .find_map(|(&idx, item)| (item.id == id).then_some(idx))
                            .unwrap_or_else(|| tools.keys().next_back().map_or(0, |k| k + 1));
                    }
                    last_tool_index = Some(index);
                    let call = tools.entry(index).or_default();
                    if let Some(id) = delta_id {
                        call.id = id.to_owned();
                    }
                    if let Some(name) = delta["function"]["name"]
                        .as_str()
                        .filter(|name| !name.is_empty())
                    {
                        if call.name.is_empty() {
                            call.name = name.to_owned();
                        } else if call.name != name {
                            call.name.push_str(name);
                        }
                    }
                    let raw_args = &delta["function"]["arguments"];
                    if let Some(part) = raw_args.as_str() {
                        call.arguments.push_str(part);
                    } else if raw_args.is_object() && call.arguments.is_empty() {
                        call.arguments = raw_args.to_string();
                    }
                    emit_tool_stream(
                        &sender,
                        &call.name,
                        call.arguments.len(),
                        &mut tool_stream_name,
                        &mut tool_stream_bytes,
                    );
                }
            }
            if finish_reason == Some("content_filter") {
                bail!(
                    "{}",
                    tr!(
                        "Провайдер прервал ответ фильтром содержимого.",
                        "The provider stopped the response due to a content filter."
                    )
                );
            }
            if finish_reason == Some("error") {
                let detail = event["choices"][0]["error"]["message"]
                    .as_str()
                    .or_else(|| event["choices"][0]["native_finish_reason"].as_str())
                    .unwrap_or(tr!(
                        "Провайдер прервал генерацию с ошибкой.",
                        "The provider stopped generation with an error."
                    ));
                bail!("{}", detail.chars().take(1200).collect::<String>());
            }
        }
        if truncated {
            return Err(OutputTruncated {
                output: usage.output,
                reasoning: usage.reasoning,
            }
            .into());
        }
        if eof {
            break;
        }
    }
    if !complete || (output.is_empty() && reasoning.is_empty() && tools.is_empty()) {
        if body_cap_hit {
            bail!(
                "{}",
                tr!(
                    "Поток ответа провайдера превысил лимит 64 МиБ. Снизь уровень рассуждений в /reasoning или разбей задачу.",
                    "The provider response stream exceeded the 64 MiB limit. Lower /reasoning or split the task."
                )
            );
        }
        let body = plain.trim();
        if !saw_event && (body.starts_with('{') || body.starts_with('<')) {
            bail!("{}", super::http::http_error_text(200, body, ""));
        }
        // A finished but empty reply is retried once like a break, but after the
        // retry the user is told it finished empty instead of disconnected.
        let detail = if complete {
            Some(
                tr!(
                    "Провайдер завершил ответ без содержимого.",
                    "The provider finished without any content."
                )
                .to_owned(),
            )
        } else {
            match io_failure {
                Some(std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => Some(
                    tr!(
                        "Истекло время ожидания следующей части ответа провайдера.",
                        "Timed out waiting for the next part of the provider's response."
                    )
                    .to_owned(),
                ),
                Some(
                    std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::NotConnected,
                ) => Some(
                    tr!(
                        "Провайдер сбросил соединение во время передачи ответа.",
                        "The provider reset the connection while streaming the response."
                    )
                    .to_owned(),
                ),
                Some(std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::InvalidData) => Some(
                    tr!(
                        "Провайдер неожиданно закрыл TLS-соединение до завершения ответа.",
                        "The provider closed the TLS connection unexpectedly before finishing."
                    )
                    .to_owned(),
                ),
                Some(std::io::ErrorKind::InvalidInput) => Some(
                    tr!(
                        "Провайдер оборвал HTTP-чанк во время передачи ответа.",
                        "The provider truncated an HTTP chunk while streaming the response."
                    )
                    .to_owned(),
                ),
                None if cut_mid_line => Some(
                    tr!(
                        "Поток ответа провайдера оборвался посреди события SSE.",
                        "The provider's response stream ended mid-SSE event."
                    )
                    .to_owned(),
                ),
                None if saw_event => Some(
                    tr!(
                        "Провайдер закрыл поток до маркера завершения ответа.",
                        "The provider closed the stream before sending a completion marker."
                    )
                    .to_owned(),
                ),
                _ => None,
            }
        };
        return Err(InterruptedStream(detail).into());
    }
    ensure!(
        tools.len() <= 32,
        "Provider returned more than 32 tool calls"
    );
    let mut ids = std::collections::BTreeSet::new();
    for (&slot, call) in &mut tools {
        if call.id.is_empty() {
            let mut candidate = format!("call_{slot}");
            let mut suffix = 1usize;
            while ids.contains(&candidate) {
                candidate = format!("call_{slot}_{suffix}");
                suffix += 1;
            }
            call.id = candidate;
        }
        ensure!(
            ids.insert(call.id.clone()),
            "Provider returned invalid tool call identifiers"
        );
        match tools::decode_checked(&call.name, &call.arguments) {
            Ok(action) => {
                call.arguments = action.to_string();
            }
            Err(tools::DecodeError::Truncated) => {
                return Err(InterruptedStream(Some(
                    tr!(
                        "Поток оборвался посреди аргументов вызова инструмента.",
                        "The stream ended mid-tool-call arguments."
                    )
                    .to_owned(),
                ))
                .into());
            }
            Err(tools::DecodeError::Malformed(reason)) => {
                let safe_name = if call.name.is_empty() {
                    tools::LEGACY_TOOL
                } else {
                    call.name.as_str()
                };
                call.arguments = json!({"action": safe_name}).to_string();
                call.malformed_error = Some(reason);
            }
        }
    }
    Ok(Reply {
        content: output,
        reasoning: (!reasoning.is_empty()).then_some(reasoning),
        public_summary: (!public_summary.is_empty()).then_some(public_summary),
        raw_reasoning,
        calls: tools.into_values().collect(),
        wire_blocks: wire_blocks.into_values().collect(),
        usage,
    })
}

#[cfg(test)]
mod summary_tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn length_stop_preserves_text_but_never_returns_a_truncated_call() {
        let cancel = AtomicBool::new(false);
        for (anthropic, responses, event) in [
            (
                false,
                false,
                json!({"choices":[{"finish_reason":"length","delta":{
                    "content":"partial text","tool_calls":[{"id":"cut","function":{"name":"project","arguments":"{"}}]
                }}]}),
            ),
            (
                true,
                false,
                json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"}}),
            ),
            (
                false,
                true,
                json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}),
            ),
        ] {
            let (tx, rx) = mpsc::channel();
            let err = decode_stream_mode(
                Cursor::new(format!("data: {event}\n")),
                anthropic,
                responses,
                &cancel,
                tx,
            )
            .unwrap_err();
            assert!(err.is::<OutputTruncated>(), "{err}");
            if !anthropic && !responses {
                assert_eq!(
                    rx.try_recv().unwrap(),
                    Delta::Content("partial text".into())
                );
            }
        }
    }

    #[test]
    fn tui12_12_public_summary_isolated_from_raw_reasoning() -> Result<()> {
        let cancel = AtomicBool::new(false);

        // 1. OpenAI Responses explicit reasoning_summary_text -> populates public_summary
        let responses_sse = concat!(
            "data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"Short summary.\"}\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Done.\"}\n",
            "data: {\"type\":\"response.completed\"}\n"
        );
        let (tx, _rx) = mpsc::channel();
        let reply = decode_stream_mode(Cursor::new(responses_sse), false, true, &cancel, tx)?;
        assert_eq!(reply.public_summary.as_deref(), Some("Short summary."));
        assert_eq!(reply.content, "Done.");

        // 2. ChatCompletions raw reasoning_content -> stays in raw_reasoning, NEVER public_summary
        let chat_sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hidden cot\"}}]}\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Answer\"},\"finish_reason\":\"stop\"}]}\n",
            "data: [DONE]\n"
        );
        let (tx, _rx) = mpsc::channel();
        let reply = decode_stream_mode(Cursor::new(chat_sse), false, false, &cancel, tx)?;
        assert_eq!(reply.raw_reasoning, "hidden cot");
        assert_eq!(reply.public_summary, None);

        // 3. Anthropic thinking_delta -> preserved in wire_blocks, NEVER public_summary
        let anthropic_sse = concat!(
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"internal\"}}\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n",
            "data: {\"type\":\"message_stop\"}\n"
        );
        let (tx, _rx) = mpsc::channel();
        let reply = decode_stream_mode(Cursor::new(anthropic_sse), true, false, &cancel, tx)?;
        assert_eq!(reply.wire_blocks.len(), 1);
        assert_eq!(reply.public_summary, None);
        assert_eq!(reply.reasoning.as_deref(), Some("internal"));

        // 4. OpenRouter / Gemini reasoning_details array populates reasoning without touching public_summary
        let details_sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_details\":[{\"type\":\"reasoning.text\",\"text\":\"Checking HTML layout.\"}]}}]}\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Ready.\"},\"finish_reason\":\"stop\"}]}\n",
            "data: [DONE]\n"
        );
        let (tx, _rx) = mpsc::channel();
        let reply = decode_stream_mode(Cursor::new(details_sse), false, false, &cancel, tx)?;
        assert_eq!(reply.reasoning.as_deref(), Some("Checking HTML layout."));
        assert_eq!(reply.public_summary, None);

        // 5. Non-reasoning model (e.g. standard ChatGPT / Gemini) leaves both None
        let plain_sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Plain reply.\"},\"finish_reason\":\"stop\"}]}\n",
            "data: [DONE]\n"
        );
        let (tx, _rx) = mpsc::channel();
        let reply = decode_stream_mode(Cursor::new(plain_sse), false, false, &cancel, tx)?;
        assert_eq!(reply.reasoning, None);
        assert_eq!(reply.public_summary, None);

        // 6. Live Delta::Reasoning continues past the 32 KiB stored history cap
        let mut stored = "a".repeat(32 * 1024);
        let (tx, rx) = mpsc::channel();
        push_reasoning(&mut stored, &tx, "tail after 32k");
        assert_eq!(stored.len(), 32 * 1024);
        assert_eq!(
            rx.try_recv().unwrap(),
            Delta::Reasoning("tail after 32k".into())
        );

        // 7. Streaming tool-call arguments emit Delta::ToolStream progress events
        let big_content = "x".repeat(600);
        let args = json!({"path":"index.html","content":big_content}).to_string();
        let tool_sse = format!(
            "data: {}\n\
             data: {}\n\
             data: {}\n\
             data: [DONE]\n",
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"create_file","arguments":""}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":args}}]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
        );
        let (tx, rx) = mpsc::channel();
        let reply = decode_stream_mode(Cursor::new(tool_sse), false, false, &cancel, tx)?;
        assert_eq!(reply.calls.len(), 1);
        let deltas: Vec<Delta> = rx.try_iter().collect();
        assert!(deltas.iter().any(|d| matches!(
            d,
            Delta::ToolStream { name, bytes } if name == "create_file" && *bytes >= 600
        )));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_error_event_keeps_the_provider_message() {
        let body =
            b"data: {\"type\":\"error\",\"code\":\"rate_limit_exceeded\",\"message\":\"slow down\"}\n\n";
        let (sender, _receiver) = mpsc::channel();
        let error = decode_stream_mode(&body[..], false, true, &AtomicBool::new(false), sender)
            .unwrap_err();
        assert!(error.to_string().contains("slow down"));
    }

    #[test]
    fn a_plain_error_body_is_shown_instead_of_a_disconnect() {
        let body = b"{\"error\":{\"message\":\"model is overloaded\"}}\n";
        let (sender, _receiver) = mpsc::channel();
        let error = decode_stream_mode(&body[..], false, false, &AtomicBool::new(false), sender)
            .unwrap_err();
        assert!(!error.is::<InterruptedStream>());
        assert!(error.to_string().contains("model is overloaded"));
    }

    #[test]
    fn a_finished_empty_reply_is_interrupted_with_its_reason() {
        let body =
            b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let (sender, _receiver) = mpsc::channel();
        let error = decode_stream_mode(&body[..], false, false, &AtomicBool::new(false), sender)
            .unwrap_err();
        assert!(error.is::<InterruptedStream>());
        let interrupted = error.downcast_ref::<InterruptedStream>().unwrap();
        assert!(
            interrupted
                .0
                .as_deref()
                .is_some_and(|detail| !detail.is_empty())
        );
    }

    #[test]
    fn context_status_partial_and_repeated_usage() {
        let mut usage = Usage::default();
        usage.update(&json!({"input_tokens":500}), true);
        assert_eq!(usage.cached, None);
        usage.update(&json!({"cache_creation_input_tokens":100}), true);
        for _ in 0..2 {
            usage.update(&json!({"cache_read_input_tokens":400}), true);
            usage.update(&json!({"input_tokens":500,"output_tokens":30}), true);
        }
        assert_eq!(
            (usage.input, usage.cached, usage.cache_write),
            (Some(1000), Some(400), Some(100))
        );
        for (total, details) in [
            ("prompt_tokens", "prompt_tokens_details"),
            ("input_tokens", "input_tokens_details"),
        ] {
            let mut u = Usage::default();
            u.update(
                &json!({total:1200, details:{"cached_tokens":800,"cache_write_tokens":100}}),
                false,
            );
            assert_eq!(
                (u.input, u.cached, u.cache_write),
                (Some(1200), Some(800), Some(100))
            );
            u.update(&json!({details:{"cached_tokens":0}}), false);
            assert_eq!(
                (u.input, u.cached, u.cache_write),
                (Some(1200), Some(0), Some(100))
            );
        }
    }

    #[test]
    fn usage_parses_cached_and_reasoning_tokens_across_protocols() {
        let mut chat = Usage::default();
        chat.update(
            &json!({
                "prompt_tokens": 1200,
                "completion_tokens": 420,
                "prompt_tokens_details": { "cached_tokens": 800 },
                "completion_tokens_details": { "reasoning_tokens": 150 }
            }),
            false,
        );
        assert_eq!(chat.input, Some(1200));
        assert_eq!(chat.output, Some(420));
        assert_eq!(chat.cached, Some(800));
        assert_eq!(chat.reasoning, Some(150));

        let mut responses = Usage::default();
        responses.update(
            &json!({
                "input_tokens": 900,
                "output_tokens": 300,
                "input_tokens_details": { "cached_tokens": 250 },
                "output_tokens_details": { "reasoning_tokens": 90 }
            }),
            false,
        );
        assert_eq!(responses.input, Some(900));
        assert_eq!(responses.output, Some(300));
        assert_eq!(responses.cached, Some(250));
        assert_eq!(responses.reasoning, Some(90));

        let mut anthropic = Usage::default();
        anthropic.update(
            &json!({
                "input_tokens": 500,
                "cache_creation_input_tokens": 100,
                "cache_read_input_tokens": 400,
                "output_tokens": 120
            }),
            true,
        );
        assert_eq!(anthropic.input, Some(1000));
        assert_eq!(anthropic.output, Some(120));
        assert_eq!(anthropic.cached, Some(400));
        assert_eq!(anthropic.reasoning, None);
    }

    #[test]
    fn empty_data_keepalives_and_multiline_sse_json_do_not_disconnect() -> Result<()> {
        let sse = concat!(
            "\u{feff}: OPENROUTER PROCESSING\n",
            "data:\n",
            "data:   \r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
            "data: \n",
            "data: {\"choices\":[{\"delta\":\n",
            "data: {\"content\":\"world!\"},\"finish_reason\":\"end_turn\"}]}\n\n"
        );
        let (tx, _rx) = mpsc::channel();
        let reply = decode_stream_mode(
            std::io::Cursor::new(sse),
            false,
            false,
            &AtomicBool::new(false),
            tx,
        )?;
        assert_eq!(reply.content, "Hello world!");
        Ok(())
    }

    #[test]
    fn io_timeout_and_reset_report_specific_interruption_reason() {
        struct FailAfterChunk {
            sent: bool,
            kind: std::io::ErrorKind,
        }
        impl std::io::Read for FailAfterChunk {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if !self.sent {
                    self.sent = true;
                    let chunk = b"data: {\"choices\":[{\"delta\":{\"content\":\"part\"}}]}\n\n";
                    buf[..chunk.len()].copy_from_slice(chunk);
                    return Ok(chunk.len());
                }
                Err(std::io::Error::new(self.kind, "simulated"))
            }
        }
        for (kind, expected_ru, expected_en) in [
            (std::io::ErrorKind::TimedOut, "время ожидания", "Timed out"),
            (
                std::io::ErrorKind::ConnectionReset,
                "сбросил соединение",
                "reset the connection",
            ),
            (
                std::io::ErrorKind::UnexpectedEof,
                "TLS-соединение",
                "TLS connection unexpectedly",
            ),
        ] {
            let (tx, _rx) = mpsc::channel();
            let err = decode_stream_mode(
                std::io::BufReader::new(FailAfterChunk { sent: false, kind }),
                false,
                false,
                &AtomicBool::new(false),
                tx,
            )
            .unwrap_err();
            assert!(err.is::<InterruptedStream>());
            let msg = err.to_string();
            assert!(
                msg.contains(expected_ru) || msg.contains(expected_en),
                "{msg}"
            );
        }
    }

    #[test]
    fn case_insensitive_finish_reason_tool_use_and_empty_delta_id_succeed() -> Result<()> {
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"\",\"function\":{\"arguments\":\"\\\"a.rs\\\"}\"}}]},\"finish_reason\":\"TOOL_USE\"}]}\n\n"
        );
        let (tx, _rx) = mpsc::channel();
        let reply = decode_stream_mode(
            std::io::Cursor::new(sse),
            false,
            false,
            &AtomicBool::new(false),
            tx,
        )?;
        assert_eq!(reply.calls.len(), 1);
        assert_eq!(reply.calls[0].id, "call_1");
        assert_eq!(reply.calls[0].name, "read");
        Ok(())
    }

    #[test]
    fn premature_eof_and_truncated_tool_args_report_specific_reasons() {
        let premature =
            b"data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thinking\"}}]}\n\n";
        let (tx, _rx) = mpsc::channel();
        let err = decode_stream_mode(&premature[..], false, false, &AtomicBool::new(false), tx)
            .unwrap_err();
        assert!(err.is::<InterruptedStream>());
        let msg = err.to_string();
        assert!(
            msg.contains("маркера завершения") || msg.contains("completion marker"),
            "{msg}"
        );

        let cut_args = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_2\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n";
        let (tx, _rx) = mpsc::channel();
        let err = decode_stream_mode(
            std::io::Cursor::new(cut_args),
            false,
            false,
            &AtomicBool::new(false),
            tx,
        )
        .unwrap_err();
        assert!(err.is::<InterruptedStream>());
        let msg = err.to_string();
        assert!(
            msg.contains("аргументов") || msg.contains("tool-call arguments"),
            "{msg}"
        );
    }

    #[test]
    fn chat_tool_calls_handle_repeated_names_colliding_indices_object_args_and_malformed_recovery()
    -> Result<()> {
        // 1. Repeated function.name + colliding index:0 with distinct IDs + object arguments
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"read\",\"arguments\":\"\\\"a.rs\\\"}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c2\",\"function\":{\"name\":\"stat\",\"arguments\":{\"path\":\"b.rs\"}}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n"
        );
        let (tx, _rx) = mpsc::channel();
        let reply = decode_stream_mode(
            std::io::Cursor::new(sse),
            false,
            false,
            &AtomicBool::new(false),
            tx,
        )?;
        assert_eq!(reply.calls.len(), 2);
        assert_eq!(reply.calls[0].id, "c1");
        assert_eq!(reply.calls[0].name, "read");
        assert!(reply.calls[0].malformed_error.is_none());
        assert_eq!(reply.calls[1].id, "c2");
        assert_eq!(reply.calls[1].name, "stat");
        assert!(reply.calls[1].malformed_error.is_none());
        assert!(reply.calls[1].arguments.contains("\"path\":\"b.rs\""));

        // 2. Completed non-EOF malformed JSON becomes recoverable malformed_error (never crashes turn)
        let bad_sse = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"create_file\",\"arguments\":\"{\\\"path\\\": \\\"a.html\\\" \\\"broken\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n";
        let (tx, _rx) = mpsc::channel();
        let reply = decode_stream_mode(
            std::io::Cursor::new(bad_sse),
            false,
            false,
            &AtomicBool::new(false),
            tx,
        )?;
        assert_eq!(reply.calls.len(), 1);
        assert_eq!(reply.calls[0].id, "call_0");
        assert!(reply.calls[0].malformed_error.is_some());
        assert_eq!(reply.calls[0].arguments, r#"{"action":"create_file"}"#);

        // 3. Mid-stream Interrupted continues; InvalidData maps to InterruptedStream
        struct InterruptedThenOk {
            stage: u8,
        }
        impl std::io::Read for InterruptedThenOk {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                match self.stage {
                    0 => {
                        self.stage = 1;
                        Err(std::io::Error::new(
                            std::io::ErrorKind::Interrupted,
                            "eintr",
                        ))
                    }
                    1 => {
                        self.stage = 2;
                        let chunk = b"data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n";
                        buf[..chunk.len()].copy_from_slice(chunk);
                        Ok(chunk.len())
                    }
                    _ => Ok(0),
                }
            }
        }
        let (tx, _rx) = mpsc::channel();
        let reply = decode_stream_mode(
            std::io::BufReader::new(InterruptedThenOk { stage: 0 }),
            false,
            false,
            &AtomicBool::new(false),
            tx,
        )?;
        assert_eq!(reply.content, "ok");

        struct FailInvalidData;
        impl std::io::Read for FailInvalidData {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "tls alert",
                ))
            }
        }
        let (tx, _rx) = mpsc::channel();
        let err = decode_stream_mode(
            std::io::BufReader::new(FailInvalidData),
            false,
            false,
            &AtomicBool::new(false),
            tx,
        )
        .unwrap_err();
        assert!(err.is::<InterruptedStream>(), "{err}");
        Ok(())
    }

    #[test]
    fn usage_update_guards_protocol_cache_deepseek_and_zero_overwrites() {
        // OpenAI-compatible proxy mirroring cache_read_input_tokens alongside total prompt_tokens
        // must NOT double-count cache tokens when anthropic == false.
        let mut proxy = Usage::default();
        proxy.update(
            &json!({
                "prompt_tokens": 3000,
                "completion_tokens": 250,
                "cache_read_input_tokens": 1000
            }),
            false,
        );
        assert_eq!(proxy.input, Some(3000));
        assert_eq!(proxy.cached, Some(1000));
        assert_eq!(proxy.output, Some(250));

        // Trailing zero chunk must not clobber real input/output usage.
        proxy.update(&json!({"prompt_tokens": 0, "completion_tokens": 0}), false);
        assert_eq!(proxy.input, Some(3000));
        assert_eq!(proxy.output, Some(250));

        // DeepSeek top-level prompt_cache_hit_tokens populates cached.
        let mut deepseek = Usage::default();
        deepseek.update(
            &json!({
                "prompt_tokens": 5000,
                "completion_tokens": 400,
                "prompt_cache_hit_tokens": 3200
            }),
            false,
        );
        assert_eq!(deepseek.input, Some(5000));
        assert_eq!(deepseek.cached, Some(3200));

        // Standalone prompt_tokens: 0 stays unmeasured (None).
        let mut empty = Usage::default();
        empty.update(&json!({"prompt_tokens": 0, "completion_tokens": 50}), false);
        assert_eq!(empty.input, None);
        assert_eq!(empty.output, Some(50));

        // Anthropic 100% cache hit (`input_tokens: 0` + `cache_read_input_tokens: 4000`) sums to 4000.
        let mut anth = Usage::default();
        anth.update(
            &json!({"input_tokens": 0, "cache_read_input_tokens": 4000, "output_tokens": 12}),
            true,
        );
        assert_eq!(anth.input, Some(4000));
        assert_eq!(anth.cached, Some(4000));
    }

    #[test]
    fn invalid_input_chunk_error_is_retryable_and_complete_reply_survives_trailing_cutoff()
    -> Result<()> {
        struct FailInvalidInput;
        impl std::io::Read for FailInvalidInput {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "malformed chunk size",
                ))
            }
        }
        let (tx, _rx) = mpsc::channel();
        let err = decode_stream_mode(
            std::io::BufReader::new(FailInvalidInput),
            false,
            false,
            &AtomicBool::new(false),
            tx,
        )
        .unwrap_err();
        assert!(err.is::<InterruptedStream>(), "{err}");

        // Already-complete reply followed by truncated trailing chunk still succeeds.
        struct CompleteThenCut {
            stage: u8,
        }
        impl std::io::Read for CompleteThenCut {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                match self.stage {
                    0 => {
                        self.stage = 1;
                        let chunk = b"data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n";
                        buf[..chunk.len()].copy_from_slice(chunk);
                        Ok(chunk.len())
                    }
                    1 => {
                        self.stage = 2;
                        let partial = b"data: {\"usage\":{\"prompt_tokens\":10";
                        buf[..partial.len()].copy_from_slice(partial);
                        Ok(partial.len())
                    }
                    _ => Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "truncated trailer",
                    )),
                }
            }
        }
        let (tx, _rx) = mpsc::channel();
        let reply = decode_stream_mode(
            std::io::BufReader::new(CompleteThenCut { stage: 0 }),
            false,
            false,
            &AtomicBool::new(false),
            tx,
        )?;
        assert_eq!(reply.content, "done");
        Ok(())
    }
}

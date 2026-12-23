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
}

#[derive(Debug)]
pub(in crate::native) struct Reply {
    pub(in crate::native) content: String,
    pub(in crate::native) reasoning: Option<String>,
    pub(in crate::native) public_summary: Option<String>,
    pub(in crate::native) raw_reasoning: String,
    pub(in crate::native) calls: Vec<ToolCall>,
    pub(in crate::native) wire_blocks: Vec<Value>,
    pub(in crate::native) usage: Usage,
}

#[derive(Debug, Default)]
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
    fn update(&mut self, value: &Value) {
        let number = |name| value[name].as_u64().and_then(|n| u32::try_from(n).ok());
        let nested = |group, name| {
            value[group][name]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
        };
        let read = number("cache_read_input_tokens");
        let write = number("cache_creation_input_tokens");
        self.separate_cache |= read.is_some() || write.is_some();
        self.ordinary_input = number("input_tokens")
            .or_else(|| number("prompt_tokens"))
            .or(self.ordinary_input);
        self.cached = read
            .or_else(|| nested("prompt_tokens_details", "cached_tokens"))
            .or_else(|| nested("input_tokens_details", "cached_tokens"))
            .or(self.cached);
        self.cache_write = write
            .or_else(|| nested("prompt_tokens_details", "cache_write_tokens"))
            .or_else(|| nested("input_tokens_details", "cache_write_tokens"))
            .or(self.cache_write);
        self.input = self.ordinary_input.map(|n| {
            if self.separate_cache {
                n.saturating_add(self.cached.unwrap_or_default())
                    .saturating_add(self.cache_write.unwrap_or_default())
            } else {
                n
            }
        });
        self.output = number("output_tokens")
            .or_else(|| number("completion_tokens"))
            .or(self.output);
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
pub(super) struct OutputTruncated;

impl std::fmt::Display for OutputTruncated {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(tr!(
            "Сервер прервал ответ по лимиту токенов. Проверь «Выход» в /model.",
            "Provider output limit reached. Check Output in /model."
        ))
    }
}

impl std::error::Error for OutputTruncated {}

#[derive(Debug, Default)]
pub(in crate::native) struct ToolCall {
    pub(in crate::native) id: String,
    pub(in crate::native) name: String,
    pub(in crate::native) arguments: String,
}

fn push_reasoning(reasoning: &mut String, sender: &mpsc::Sender<Delta>, text: &str) {
    if text.is_empty() || reasoning.len() >= 32 * 1024 {
        return;
    }
    let mut part = String::new();
    for character in text.chars() {
        if reasoning.len() + part.len() + character.len_utf8() > 32 * 1024 {
            break;
        }
        part.push(character);
    }
    if part.is_empty() {
        return;
    }
    reasoning.push_str(&part);
    let _ = sender.send(Delta::Reasoning(part));
}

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
    let mut wire_blocks = std::collections::BTreeMap::<u64, Value>::new();
    let mut usage = Usage::default();
    // A provider that ignores `stream: true` answers with one plain body, which
    // has no `data:` lines; keep a capped copy so its error text can be shown.
    let mut plain = String::new();
    let mut saw_event = false;
    let mut pending_data = String::new();
    let mut first_line = true;
    let mut io_failure: Option<std::io::ErrorKind> = None;
    let mut cut_mid_line = false;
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
            Ok(_) => false,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::UnexpectedEof
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::BrokenPipe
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
        usage.update(&event["usage"]);
        usage.update(&event["message"]["usage"]);
        usage.update(&event["response"]["usage"]);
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
                    return Err(OutputTruncated.into());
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
                    }
                    Some("thinking" | "redacted_thinking") => {
                        wire_blocks.insert(index, block.clone());
                    }
                    _ => {}
                }
            }
            let delta = &event["delta"];
            if let Some(part) = delta["partial_json"].as_str() {
                tools.entry(index).or_default().arguments.push_str(part);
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
            if let Some(calls) = event["choices"][0]["delta"]["tool_calls"].as_array() {
                for delta in calls {
                    let index = delta["index"].as_u64().unwrap_or(0);
                    let call = tools.entry(index).or_default();
                    if let Some(id) = delta["id"].as_str().filter(|id| !id.is_empty()) {
                        call.id = id.to_owned();
                    }
                    if let Some(name) = delta["function"]["name"].as_str() {
                        call.name.push_str(name);
                    }
                    if let Some(part) = delta["function"]["arguments"].as_str() {
                        call.arguments.push_str(part);
                    }
                }
            }
            let delta = &event["choices"][0]["delta"];
            if let Some(part) = ["reasoning_content", "reasoning", "thinking"]
                .into_iter()
                .find_map(|field| delta[field].as_str())
            {
                raw_reasoning.push_str(part);
                push_reasoning(&mut reasoning, &sender, part);
            }
            if let Some(text) = delta["content"].as_str() {
                output.push_str(text);
                let _ = sender.send(Delta::Content(text.to_owned()));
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
            return Err(OutputTruncated.into());
        }
        if eof {
            break;
        }
    }
    if !complete || (output.is_empty() && reasoning.is_empty() && tools.is_empty()) {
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
                    | std::io::ErrorKind::BrokenPipe,
                ) => Some(
                    tr!(
                        "Провайдер сбросил соединение во время передачи ответа.",
                        "The provider reset the connection while streaming the response."
                    )
                    .to_owned(),
                ),
                Some(std::io::ErrorKind::UnexpectedEof) => Some(
                    tr!(
                        "Провайдер неожиданно закрыл TLS-соединение до завершения ответа.",
                        "The provider closed the TLS connection unexpectedly before finishing."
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
    for call in tools.values_mut() {
        ensure!(
            !call.id.is_empty() && ids.insert(call.id.clone()),
            "Provider returned invalid tool call identifiers"
        );
        let Some(action) = tools::decode(&call.name, &call.arguments) else {
            if serde_json::from_str::<Value>(&call.arguments).is_err_and(|error| error.is_eof()) {
                return Err(InterruptedStream(Some(
                    tr!(
                        "Поток оборвался посреди аргументов вызова инструмента.",
                        "The stream ended mid-tool-call arguments."
                    )
                    .to_owned(),
                ))
                .into());
            }
            bail!(tr!(
                "Провайдер вернул некорректные аргументы инструмента",
                "Provider returned invalid tool arguments"
            ));
        };
        call.arguments = action.to_string();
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
        usage.update(&json!({"input_tokens":500}));
        assert_eq!(usage.cached, None);
        usage.update(&json!({"cache_creation_input_tokens":100}));
        for _ in 0..2 {
            usage.update(&json!({"cache_read_input_tokens":400}));
            usage.update(&json!({"input_tokens":500,"output_tokens":30}));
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
            u.update(&json!({total:1200, details:{"cached_tokens":800,"cache_write_tokens":100}}));
            assert_eq!(
                (u.input, u.cached, u.cache_write),
                (Some(1200), Some(800), Some(100))
            );
            u.update(&json!({details:{"cached_tokens":0}}));
            assert_eq!(
                (u.input, u.cached, u.cache_write),
                (Some(1200), Some(0), Some(100))
            );
        }
    }

    #[test]
    fn usage_parses_cached_and_reasoning_tokens_across_protocols() {
        let mut chat = Usage::default();
        chat.update(&json!({
            "prompt_tokens": 1200,
            "completion_tokens": 420,
            "prompt_tokens_details": { "cached_tokens": 800 },
            "completion_tokens_details": { "reasoning_tokens": 150 }
        }));
        assert_eq!(chat.input, Some(1200));
        assert_eq!(chat.output, Some(420));
        assert_eq!(chat.cached, Some(800));
        assert_eq!(chat.reasoning, Some(150));

        let mut responses = Usage::default();
        responses.update(&json!({
            "input_tokens": 900,
            "output_tokens": 300,
            "input_tokens_details": { "cached_tokens": 250 },
            "output_tokens_details": { "reasoning_tokens": 90 }
        }));
        assert_eq!(responses.input, Some(900));
        assert_eq!(responses.output, Some(300));
        assert_eq!(responses.cached, Some(250));
        assert_eq!(responses.reasoning, Some(90));

        let mut anthropic = Usage::default();
        anthropic.update(&json!({
            "input_tokens": 500,
            "cache_creation_input_tokens": 100,
            "cache_read_input_tokens": 400,
            "output_tokens": 120
        }));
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
}

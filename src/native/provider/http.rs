use super::super::{Provider, Reasoning, ReasoningApi, models::Protocol, prompts, subagents};
use super::request::{RequestPlan, apply_reasoning, constrain_request, output_field};
use super::stream::{Delta, InterruptedStream, OutputTruncated, Reply, decode_stream_mode};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    error::Error as _,
    io::{BufReader, ErrorKind as IoKind, Read},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

static NO_STREAM_OPTIONS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

pub(in crate::native) fn stream_options_supported(url: &str) -> bool {
    NO_STREAM_OPTIONS
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .map(|set| !set.contains(url))
        .unwrap_or(true)
}

fn mark_stream_options_unsupported(url: &str) {
    if let Ok(mut set) = NO_STREAM_OPTIONS
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
    {
        set.insert(url.to_owned());
    }
}

fn should_retry_without_stream_options(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("stream_options")
        || lower.contains("include_usage")
        || lower.contains("extra_forbidden")
        || lower.contains("unrecognized")
        || lower.contains("unknown field")
        || lower.contains("unknown parameter")
        || lower.contains("additional properties")
}

fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 500 | 502..=504 | 520..=524 | 529)
}

fn map_request_error(error: ureq::Error, key: &str) -> anyhow::Error {
    let interrupted =
        matches!(&error, ureq::Error::Status(status, _) if is_retryable_status(*status));
    let error = provider_transport_error(error, key);
    if interrupted && !error.is::<subagents::ConcurrencyError>() {
        InterruptedStream(Some(error.to_string())).into()
    } else {
        error
    }
}

pub(in crate::native) fn http_error_text(status: u16, body: &str, key: &str) -> String {
    let mut detail = String::new();
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        for candidate in [
            value.get("error").and_then(|error| error.get("message")),
            value.get("message"),
            value.get("error"),
            value.get("detail"),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(text) = candidate.as_str() {
                detail = text.to_owned();
                break;
            }
        }
    }
    if detail.is_empty() {
        detail = body.to_owned();
    }
    let mut detail: String = detail
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .take(1200)
        .collect();
    detail = detail.trim().to_owned();
    if !key.is_empty() {
        detail = detail.replace(key, "<key>");
    }
    if detail.is_empty() {
        format!("Provider HTTP {status}")
    } else {
        format!("Provider HTTP {status}: {detail}")
    }
}

fn transport_io_details(error: &ureq::Transport) -> (Option<IoKind>, bool, bool) {
    let mut deepest_io = None;
    let mut tls_hint = error
        .message()
        .is_some_and(|msg| msg.to_ascii_lowercase().contains("tls"));
    let mut header_too_large = false;
    let mut current: Option<&(dyn std::error::Error + 'static)> = error.source();
    for _ in 0..8 {
        let Some(err) = current else {
            break;
        };
        if let Some(io_err) = err.downcast_ref::<std::io::Error>() {
            deepest_io = Some(io_err.kind());
            if io_err.kind() == IoKind::Other
                && io_err.to_string().contains("header field longer than")
            {
                header_too_large = true;
            }
        } else if let Some(ureq::Error::Transport(inner)) = err.downcast_ref::<ureq::Error>()
            && inner
                .message()
                .is_some_and(|msg| msg.to_ascii_lowercase().contains("tls"))
        {
            tls_hint = true;
        }
        current = err.source();
    }
    (deepest_io, tls_hint, header_too_large)
}

// Never display the raw transport or URL: either can include credentials.
fn connection_failure(error: &ureq::Transport) -> (String, bool) {
    use ureq::ErrorKind as Kind;
    let (io, tls, header_too_large) = transport_io_details(error);
    match (error.kind(), io) {
        (Kind::Dns, _) => (
            tr!(
                "DNS не нашёл адрес провайдера. Проверь имя сервера.",
                "DNS could not resolve the provider hostname."
            )
            .to_owned(),
            true,
        ),
        (Kind::InvalidUrl | Kind::UnknownScheme | Kind::InsecureRequestHttpsOnly, _) => (
            tr!(
                "Некорректный адрес провайдера. Проверь URL в /provider.",
                "Invalid provider URL. Check /provider."
            )
            .to_owned(),
            false,
        ),
        (Kind::ProxyConnect | Kind::ProxyUnauthorized | Kind::InvalidProxyUrl, _) => (
            tr!(
                "Не удалось подключиться через прокси. Проверь настройки прокси.",
                "Proxy connection failed. Check proxy settings."
            )
            .to_owned(),
            false,
        ),
        (Kind::ConnectionFailed, Some(IoKind::ConnectionRefused)) => (
            tr!(
                "Сервер отклонил подключение. Проверь адрес и порт.",
                "Connection refused. Check the server address and port."
            )
            .to_owned(),
            true,
        ),
        (Kind::ConnectionFailed, Some(IoKind::TimedOut | IoKind::WouldBlock)) => (
            tr!(
                "Истекло время подключения к провайдеру.",
                "Timed out connecting to the provider."
            )
            .to_owned(),
            true,
        ),
        (Kind::Io, Some(IoKind::TimedOut | IoKind::WouldBlock)) => (
            tr!(
                "Истекло время ожидания ответа провайдера.",
                "Timed out waiting for the provider response."
            )
            .to_owned(),
            false,
        ),
        (
            Kind::ConnectionFailed | Kind::Io,
            Some(
                IoKind::ConnectionReset
                | IoKind::ConnectionAborted
                | IoKind::UnexpectedEof
                | IoKind::BrokenPipe,
            ),
        ) => (
            tr!(
                "Соединение с провайдером оборвалось до начала ответа.",
                "Provider connection closed before the response started."
            )
            .to_owned(),
            true,
        ),
        (Kind::Io, Some(IoKind::InvalidInput)) => (
            tr!(
                "Провайдер оборвал передачу HTTP-заголовков до начала ответа.",
                "Provider cut off the HTTP response headers before the response started."
            )
            .to_owned(),
            true,
        ),
        (Kind::Io, Some(IoKind::InvalidData)) => (
            tr!(
                "TLS-соединение с провайдером прервалось до начала ответа.",
                "TLS connection to the provider failed before the response started."
            )
            .to_owned(),
            true,
        ),
        (Kind::Io, Some(IoKind::Other)) if header_too_large => (
            tr!(
                "HTTP-заголовки ответа провайдера превысили допустимый размер.",
                "Provider HTTP response headers exceeded the maximum size."
            )
            .to_owned(),
            false,
        ),
        (
            Kind::Io,
            Some(
                IoKind::WriteZero
                | IoKind::Interrupted
                | IoKind::NotConnected
                | IoKind::ConnectionRefused
                | IoKind::HostUnreachable
                | IoKind::NetworkUnreachable
                | IoKind::Other,
            )
            | None,
        ) => (
            tr!(
                "Сетевой сбой при обмене с провайдером до начала ответа.",
                "Network error communicating with the provider before the response started."
            )
            .to_owned(),
            true,
        ),
        (Kind::BadStatus, _) => (
            tr!(
                "Провайдер или прокси вернул некорректную строку HTTP-статуса.",
                "Provider or proxy returned a malformed HTTP status line."
            )
            .to_owned(),
            true,
        ),
        (Kind::BadHeader, _) => (
            tr!(
                "Провайдер или прокси вернул некорректные HTTP-заголовки.",
                "Provider or proxy returned malformed HTTP headers."
            )
            .to_owned(),
            true,
        ),
        (Kind::ConnectionFailed, _) if tls => (
            tr!(
                "Не удалось установить TLS-соединение. Проверь сертификат и адрес сервера.",
                "TLS handshake failed. Check the server certificate and address."
            )
            .to_owned(),
            false,
        ),
        (Kind::ConnectionFailed, _) => (
            tr!(
                "Не удалось установить соединение с сервером провайдера.",
                "Could not connect to the provider server."
            )
            .to_owned(),
            true,
        ),
        (Kind::TooManyRedirects, _) => (
            tr!(
                "Провайдер перенаправляет запрос. Проверь адрес API.",
                "Provider redirected the request. Check the API URL."
            )
            .to_owned(),
            false,
        ),
        _ => (
            trf!(
                "Не удалось прочитать HTTP-ответ провайдера ({}).",
                "Could not read the provider HTTP response ({}).",
                error.kind()
            ),
            false,
        ),
    }
}

pub(in crate::native) fn provider_transport_error(error: ureq::Error, key: &str) -> anyhow::Error {
    match error {
        ureq::Error::Status(status, response) => {
            // `read_to_string` leaves the buffer empty when the 8 KiB cut lands
            // inside a character, which would hide the provider's message.
            let mut raw = Vec::new();
            let _ = response.into_reader().take(8 * 1024).read_to_end(&mut raw);
            let body = String::from_utf8_lossy(&raw).into_owned();
            let detail = http_error_text(status, &body, key);
            if let Some(error) = subagents::ConcurrencyError::parse(&body, detail.clone()) {
                return error.into();
            }
            anyhow::anyhow!("{detail}")
        }
        ureq::Error::Transport(error) => anyhow::anyhow!("{}", connection_failure(&error).0),
    }
}

pub(super) fn provider_stream_closed(detail: &str) -> bool {
    let detail = detail.to_ascii_lowercase();
    [
        "unexpected eof",
        "eof while parsing",
        "tls close_notify",
        "connection reset",
    ]
    .iter()
    .any(|reason| detail.contains(reason))
}

pub(in crate::native) fn request(
    provider: &Provider,
    plan: &RequestPlan,
    canceled: &AtomicBool,
    sender: mpsc::Sender<Delta>,
) -> Result<Reply> {
    request_with_timeout(provider, plan, canceled, sender, 300)
}

pub(in crate::native) fn request_with_timeout(
    provider: &Provider,
    plan: &RequestPlan,
    canceled: &AtomicBool,
    sender: mpsc::Sender<Delta>,
    read_timeout_seconds: u64,
) -> Result<Reply> {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .max_idle_connections(0)
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(read_timeout_seconds))
        .timeout_write(Duration::from_secs(30))
        .build();
    let request = provider.connection.authorize_chat(
        agent
            .post(&format!("{}/{}", provider.connection.url, plan.suffix))
            .set("Content-Type", "application/json")
            .set("Accept", "text/event-stream")
            .set("Accept-Encoding", "identity")
            .set("Cache-Control", "no-cache"),
        plan.session_id,
    )?;
    let send_once = |body: &Value| {
        request
            .clone()
            .send_string(&body.to_string())
            .map_err(Box::new)
    };
    // Bounded pre-header reconnects (at most 2 retries across original + stream_options fallback).
    // Never replay a received stream, an HTTP rejection or a slow inference here.
    const RECONNECT_DELAYS_MS: [u64; 2] = [400, 1200];
    let mut reconnects = 0usize;
    let mut send = |body: &Value| loop {
        let result = send_once(body);
        if reconnects < RECONNECT_DELAYS_MS.len()
            && let Err(error) = &result
            && let ureq::Error::Transport(transport) = error.as_ref()
            && connection_failure(transport).1
        {
            let delay_ms = RECONNECT_DELAYS_MS[reconnects];
            reconnects += 1;
            for _ in 0..(delay_ms / 25) {
                if canceled.load(Ordering::Relaxed) {
                    return result;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            if canceled.load(Ordering::Relaxed) {
                return result;
            }
            continue;
        }
        return result;
    };
    ensure!(!canceled.load(Ordering::Relaxed), "Canceled");
    let response = match send(&plan.body) {
        Ok(response) => response,
        Err(error)
            if matches!(*error, ureq::Error::Status(400 | 422, _))
                && plan.body.get("stream_options").is_some() =>
        {
            let detail = provider_transport_error(*error, &provider.connection.key);
            if should_retry_without_stream_options(&detail.to_string()) {
                mark_stream_options_unsupported(&provider.connection.url);
                let mut fallback = plan.body.clone();
                if let Some(obj) = fallback.as_object_mut() {
                    obj.remove("stream_options");
                }
                send(&fallback).map_err(|err| map_request_error(*err, &provider.connection.key))?
            } else {
                return Err(detail);
            }
        }
        Err(error) => return Err(map_request_error(*error, &provider.connection.key)),
    };
    decode_stream_mode(
        BufReader::new(
            response
                .into_reader()
                .take((super::stream::STREAM_BYTE_LIMIT + 1) as u64),
        ),
        provider.anthropic(),
        provider.responses(),
        canceled,
        sender,
    )
    .map_err(|mut error| {
        let key = &provider.connection.key;
        if let Some(trunc) = error.downcast_ref::<OutputTruncated>() {
            let limit = plan.body[output_field(provider)]
                .as_u64()
                .or_else(|| provider.explicit_output_limit().map(u64::from));
            let detail = match (limit, trunc.output, trunc.reasoning) {
                (Some(limit), Some(actual), Some(reason)) if u64::from(actual) + 1024 < limit => trf!(
                    "{error} Сервер остановил генерацию на {actual} токенах (из них рассуждения: {reason}) при запрошенном лимите {limit} — вероятно, сработал потолок самого провайдера. Снизь уровень рассуждений в /reasoning или разбей задачу.",
                    "{error} Server stopped at {actual} tokens (reasoning: {reason}) with {limit} requested — the provider likely enforced a lower cap. Lower /reasoning or split the task."
                ),
                (Some(limit), Some(actual), None) if u64::from(actual) + 1024 < limit => trf!(
                    "{error} Сервер остановил генерацию на {actual} токенах при запрошенном лимите {limit} — вероятно, сработал потолок самого провайдера. Снизь уровень рассуждений в /reasoning или разбей задачу.",
                    "{error} Server stopped at {actual} tokens with {limit} requested — the provider likely enforced a lower cap. Lower /reasoning or split the task."
                ),
                (Some(limit), Some(actual), Some(reason)) => trf!(
                    "{error} Сгенерировано {actual} токенов (рассуждения: {reason}) из лимита {limit}. Снизь уровень рассуждений или разбей задачу.",
                    "{error} Generated {actual} tokens (reasoning: {reason}) out of {limit}. Reduce reasoning or split the task."
                ),
                (Some(limit), Some(actual), None) => trf!(
                    "{error} Сгенерировано {actual} токенов из лимита {limit} (включая рассуждения). Снизь уровень рассуждений или разбей задачу.",
                    "{error} Generated {actual} tokens out of {limit} (including reasoning). Reduce reasoning or split the task."
                ),
                (Some(limit), None, _) => trf!(
                    "{error} В запросе до {limit} токенов, включая рассуждения. Снизь уровень рассуждений или разбей задачу.",
                    "{error} Requested up to {limit} tokens including reasoning. Reduce reasoning or split the task."
                ),
                (None, Some(actual), Some(reason)) => trf!(
                    "{error} Сервер остановил генерацию на {actual} токенах (рассуждения: {reason}) по собственному потолку модели. Снизь уровень рассуждений в /reasoning или разбей задачу.",
                    "{error} Server stopped at {actual} tokens (reasoning: {reason}) at the model's native cap. Lower /reasoning or split the task."
                ),
                (None, Some(actual), None) => trf!(
                    "{error} Сервер остановил генерацию на {actual} токенах по собственному потолку модели. Снизь уровень рассуждений в /reasoning или разбей задачу.",
                    "{error} Server stopped at {actual} tokens at the model's native cap. Lower /reasoning or split the task."
                ),
                (None, None, _) => trf!(
                    "{error} Провайдер достиг собственного лимита вывода модели. Снизь уровень рассуждений в /reasoning или разбей задачу.",
                    "{error} The provider hit the model's native output cap. Lower /reasoning or split the task."
                ),
            };
            anyhow::anyhow!("{detail}")
        } else if error.is::<InterruptedStream>() || key.is_empty() {
            error
        } else if let Some(concurrency) = error.downcast_mut::<subagents::ConcurrencyError>() {
            concurrency.redact(key);
            error
        } else {
            anyhow::anyhow!("{}", error.to_string().replace(key, "<key>"))
        }
    })
}

pub(in crate::native) fn probe_payload(provider: &Provider) -> Value {
    let field = output_field(provider);
    let mut body = if provider.responses() {
        json!({"model":provider.model,"input":"Reply OK.","store":false})
    } else {
        json!({"model":provider.model,"messages":[{"role":"user","content":"ping"}]})
    };
    let limit = if provider.responses() { 64 } else { 16 };
    body[field] = json!(limit.min(provider.output_limit()));
    body
}

pub(in crate::native) struct Probe {
    pub(in crate::native) seconds: f32,
    pub(in crate::native) reasoning: bool,
}

pub(in crate::native) fn probe_provider(provider: &Provider) -> Result<Probe> {
    let started = std::time::Instant::now();
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(20))
        .timeout_write(Duration::from_secs(8))
        .build();
    let suffix = if provider.responses() {
        "responses"
    } else if provider.anthropic() {
        "messages"
    } else {
        "chat/completions"
    };
    let request = provider.connection.authorize(
        agent
            .post(&format!("{}/{suffix}", provider.connection.url))
            .set("Content-Type", "application/json"),
    );
    let mut payload = probe_payload(provider);
    if !matches!(
        provider.reasoning,
        Reasoning::ProviderDefault | Reasoning::Off
    ) && provider.reasoning_api != ReasoningApi::None
    {
        let limit = if provider.anthropic()
            && !matches!(
                provider.reasoning_api,
                ReasoningApi::Adaptive | ReasoningApi::DeepSeek
            )
            && !provider.uses_deepseek_reasoning()
        {
            provider.reasoning.budget().unwrap_or(255) + 64
        } else {
            256
        };
        let limit_field = output_field(provider);
        let limit = limit.min(provider.output_limit());
        payload[limit_field] = json!(limit);
        let task = format!(
            "{}\nCompute 21 times 17 and reply with just the number.",
            prompts::REASONING
        );
        if provider.responses() {
            payload["input"] = json!(task);
        } else {
            payload["messages"][0]["content"] = json!(task);
        }
    }
    apply_reasoning(provider, &mut payload)?;
    constrain_request(provider, &mut payload)?;
    let response = request
        .send_string(&payload.to_string())
        .map_err(|error| provider_transport_error(error, &provider.connection.key))?;
    let mut raw = Vec::new();
    response
        .into_reader()
        .take(256 * 1024)
        .read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let value: Value = serde_json::from_str(&text)?;
    if value["status"] == "failed" || !value["error"].is_null() {
        bail!("{}", http_error_text(200, &text, &provider.connection.key));
    }
    let result = match provider.connection.protocol {
        Protocol::ChatCompletions => "choices",
        Protocol::Responses => "output",
        Protocol::AnthropicMessages => "content",
    };
    ensure!(
        value[result].is_array(),
        tr!(
            "Неизвестный формат ответа на тест модели.",
            "Unrecognized model test response."
        )
    );
    let reasoning = [
        "/usage/completion_tokens_details/reasoning_tokens",
        "/usage/output_tokens_details/reasoning_tokens",
    ]
    .into_iter()
    .any(|path| {
        value
            .pointer(path)
            .and_then(Value::as_u64)
            .is_some_and(|n| n > 0)
    }) || value["output"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["type"] == "reasoning"))
        || value["content"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["type"] == "thinking"))
        || ["reasoning_content", "reasoning", "thinking"]
            .into_iter()
            .any(|field| {
                value["choices"][0]["message"][field]
                    .as_str()
                    .is_some_and(|text| !text.is_empty())
            });
    Ok(Probe {
        seconds: started.elapsed().as_secs_f32(),
        reasoning,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TitleReasoningMode {
    Disable,
    Low,
    Bare,
}

#[cfg(test)]
pub(in crate::native) fn title_payload(provider: &Provider, user_prompt: &str) -> Result<Value> {
    title_payload_mode(provider, user_prompt, TitleReasoningMode::Disable)
}

fn title_payload_mode(
    provider: &Provider,
    user_prompt: &str,
    mode: TitleReasoningMode,
) -> Result<Value> {
    let mut trimmed = String::new();
    for ch in user_prompt.trim().chars() {
        if trimmed.chars().count() >= 500 {
            break;
        }
        trimmed.push(ch);
    }
    let system = "Generate a concise tab title (2 to 4 words, max 28 characters) summarizing the user's request. \
                  Use the same language as the user's message. \
                  Output ONLY the short title with no quotes, no markdown, no prefixes, and no trailing punctuation.";
    let mut title_provider = provider.clone();
    title_provider.reasoning = Reasoning::Off;
    title_provider.allowed_reasoning.clear();
    title_provider.reasoning_levels = None;
    let field = output_field(&title_provider);
    let mut body = if title_provider.responses() {
        json!({
            "model": title_provider.model,
            "instructions": system,
            "input": [{"role": "user", "content": trimmed}],
            "store": false
        })
    } else if title_provider.anthropic() {
        json!({
            "model": title_provider.model,
            "system": system,
            "messages": [{"role": "user", "content": trimmed}]
        })
    } else {
        json!({
            "model": title_provider.model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": trimmed}
            ]
        })
    };
    let limit = match mode {
        TitleReasoningMode::Disable => 256,
        TitleReasoningMode::Low | TitleReasoningMode::Bare => 2048,
    };
    body[field] = json!(limit.min(title_provider.output_limit()));
    match mode {
        TitleReasoningMode::Disable => {
            if title_provider.uses_deepseek_reasoning() {
                apply_reasoning(&title_provider, &mut body)?;
            } else if title_provider.anthropic() {
                body["thinking"] = json!({"type": "disabled"});
            } else if title_provider.responses() {
                body["reasoning"] = json!({"effort": "none"});
            } else if title_provider.connection.host_is("openrouter.ai")
                || title_provider.reasoning_api == ReasoningApi::Object
            {
                body["reasoning"] = json!({"enabled": false});
            } else if matches!(
                title_provider.reasoning_api,
                ReasoningApi::Auto | ReasoningApi::Effort
            ) {
                body["reasoning_effort"] = json!("none");
            }
        }
        TitleReasoningMode::Low => {
            if title_provider.responses()
                || title_provider.connection.host_is("openrouter.ai")
                || title_provider.reasoning_api == ReasoningApi::Object
            {
                body["reasoning"] = json!({"effort": "low"});
            } else if !title_provider.anthropic()
                && matches!(
                    title_provider.reasoning_api,
                    ReasoningApi::Auto | ReasoningApi::Effort | ReasoningApi::DeepSeek
                )
            {
                body["reasoning_effort"] = json!("low");
            }
        }
        TitleReasoningMode::Bare => {}
    }
    constrain_request(&title_provider, &mut body)?;
    Ok(body)
}

fn extract_non_stream_text(protocol: Protocol, value: &Value) -> Option<String> {
    let raw = match protocol {
        Protocol::ChatCompletions => {
            let content = &value["choices"][0]["message"]["content"];
            if let Some(text) = content.as_str() {
                Some(text.to_owned())
            } else {
                content.as_array().map(|parts| {
                    parts
                        .iter()
                        .filter_map(|p| p["text"].as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
            }
        }
        Protocol::Responses => {
            if let Some(text) = value["output_text"].as_str()
                && !text.trim().is_empty()
            {
                Some(text.to_owned())
            } else {
                value["output"].as_array().map(|items| {
                    items
                        .iter()
                        .filter(|item| item["type"] == "message")
                        .filter_map(|item| item["content"].as_array())
                        .flatten()
                        .filter_map(|part| part["text"].as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
            }
        }
        Protocol::AnthropicMessages => value["content"].as_array().map(|items| {
            items
                .iter()
                .filter(|item| item["type"] == "text")
                .filter_map(|item| item["text"].as_str())
                .collect::<Vec<_>>()
                .join(" ")
        }),
    };
    raw.filter(|text| !text.trim().is_empty())
}

fn send_title_request(provider: &Provider, payload: &Value) -> Result<String> {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(25))
        .timeout_write(Duration::from_secs(8))
        .build();
    let suffix = if provider.responses() {
        "responses"
    } else if provider.anthropic() {
        "messages"
    } else {
        "chat/completions"
    };
    let request = provider.connection.authorize_chat(
        agent
            .post(&format!("{}/{suffix}", provider.connection.url))
            .set("Content-Type", "application/json"),
        None,
    )?;
    let response = request
        .send_string(&payload.to_string())
        .map_err(|error| provider_transport_error(error, &provider.connection.key))?;
    let mut raw = Vec::new();
    response
        .into_reader()
        .take(64 * 1024)
        .read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let value: Value = serde_json::from_str(&text)?;
    if value["status"] == "failed" || !value["error"].is_null() {
        bail!("{}", http_error_text(200, &text, &provider.connection.key));
    }
    let extracted = extract_non_stream_text(provider.connection.protocol, &value)
        .ok_or_else(|| anyhow::anyhow!("Empty tab title response"))?;
    super::super::tabs::sanitize_ai_title(&extracted)
        .ok_or_else(|| anyhow::anyhow!("Unusable tab title response"))
}

pub(in crate::native) fn generate_tab_title(
    provider: &Provider,
    user_prompt: &str,
) -> Result<String> {
    let mut last_err = None;
    for mode in [
        TitleReasoningMode::Disable,
        TitleReasoningMode::Low,
        TitleReasoningMode::Bare,
    ] {
        let payload = title_payload_mode(provider, user_prompt, mode)?;
        match send_title_request(provider, &payload) {
            Ok(title) => return Ok(title),
            Err(err) => {
                last_err = Some(err);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("Tab title generation failed")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, Write},
        net::TcpListener,
        time::Instant,
    };

    fn exercise_server(responses: &[Option<&str>]) -> Result<Reply> {
        exercise_payload(responses, false)
    }

    #[test]
    fn screenshot_reaches_loopback_as_one_image_block() -> Result<()> {
        let response = "data: {\"choices\":[{\"delta\":{\"content\":\"seen\"},\"finish_reason\":\"stop\"}]}\n\n";
        assert_eq!(exercise_payload(&[Some(response)], true)?.content, "seen");
        Ok(())
    }

    fn exercise_payload(responses: &[Option<&str>], screenshot: bool) -> Result<Reply> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let mut provider =
            crate::native::provider_tests::provider("local", "private-test-value", 32000);
        provider.connection.url = format!("http://{}/v1", listener.local_addr()?);
        listener.set_nonblocking(true)?;
        let mut payload = json!({"max_tokens":1234,"messages":[]});
        if screenshot {
            provider.vision = true;
            provider.connection.protocol = Protocol::ChatCompletions;
            super::super::request::attach_image(
                &provider,
                &mut payload,
                &crate::native::Visual {
                    mime: "image/jpeg".into(),
                    data: "/9j/2Q==".into(),
                },
            );
        }
        let plan = RequestPlan {
            session_id: None,
            body: payload,
            input_tokens: 10,
            suffix: "chat/completions",
        };
        let (tx, _) = mpsc::channel();
        std::thread::scope(|scope| {
            let server = scope.spawn(move || -> Result<()> {
                for response in responses {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let mut socket = loop {
                        match listener.accept() {
                            Ok((socket, _)) => break socket,
                            Err(e) if e.kind() == IoKind::WouldBlock && Instant::now() < deadline =>
                                std::thread::sleep(Duration::from_millis(10)),
                            Err(e) => return Err(e.into()),
                        }
                    };
                    socket.set_nonblocking(false)?;
                    socket.set_read_timeout(Some(Duration::from_secs(3)))?;
                    let mut reader = BufReader::new(&socket);
                    let mut size = 0;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line)? == 0 || line == "\r\n" { break; }
                        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                            size = value.trim().parse::<usize>()?;
                        }
                    }
                    let mut body = vec![0; size];
                    reader.read_exact(&mut body)?;
                    let payload=serde_json::from_slice::<Value>(&body)?;
                    assert_eq!(payload["max_tokens"],1234);
                    if screenshot {
                        assert_eq!(payload["messages"][0]["content"][0]["image_url"]["url"],"data:image/jpeg;base64,/9j/2Q==");
                        assert_eq!(payload.to_string().matches("/9j/2Q==").count(),1);
                    }
                    if let Some(response) = response {
                        write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len())?;
                    }
                }
                Ok(())
            });
            let result = request_with_timeout(&provider, &plan, &AtomicBool::new(false), tx, 3);
            server.join().unwrap()?;
            result
        })
    }

    #[test]
    fn reconnects_once_before_headers_and_reports_persistent_failure() -> Result<()> {
        let response =
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n";
        assert_eq!(exercise_server(&[None, Some(response)])?.content, "ok");
        assert_eq!(
            exercise_server(&[None, None, Some(response)])?.content,
            "ok"
        );
        let error = exercise_server(&[None, None, None]).unwrap_err();
        assert!(!error.is::<InterruptedStream>());
        let message = error.to_string();
        assert!(!message.contains("private-test-value") && !message.contains("http://"));
        assert!(
            message.contains("оборвалось") || message.contains("closed"),
            "{message}"
        );
        Ok(())
    }

    fn exercise_raw_responses(raw_responses: &[&[u8]]) -> Result<Reply> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let mut provider =
            crate::native::provider_tests::provider("local", "private-test-value", 32000);
        provider.connection.url = format!("http://{}/v1", listener.local_addr()?);
        listener.set_nonblocking(true)?;
        let plan = RequestPlan {
            session_id: None,
            body: json!({"max_tokens":1234,"messages":[]}),
            input_tokens: 10,
            suffix: "chat/completions",
        };
        let (tx, _) = mpsc::channel();
        std::thread::scope(|scope| {
            let server = scope.spawn(move || -> Result<()> {
                for raw in raw_responses {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let mut socket = loop {
                        match listener.accept() {
                            Ok((socket, _)) => break socket,
                            Err(e)
                                if e.kind() == IoKind::WouldBlock && Instant::now() < deadline =>
                            {
                                std::thread::sleep(Duration::from_millis(10))
                            }
                            Err(e) => return Err(e.into()),
                        }
                    };
                    socket.set_nonblocking(false)?;
                    socket.set_read_timeout(Some(Duration::from_secs(3)))?;
                    let mut reader = BufReader::new(&socket);
                    let mut size = 0;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                            size = value.trim().parse::<usize>()?;
                        }
                    }
                    let mut body = vec![0; size];
                    reader.read_exact(&mut body)?;
                    if !raw.is_empty() {
                        socket.write_all(raw)?;
                    }
                }
                Ok(())
            });
            let result = request_with_timeout(&provider, &plan, &AtomicBool::new(false), tx, 3);
            server.join().unwrap()?;
            result
        })
    }

    #[test]
    fn truncated_headers_and_bad_status_reconnect_and_report_specific_reason() -> Result<()> {
        let ok_sse = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"recovered\"},\"finish_reason\":\"stop\"}]}\n\n";
        // Truncated header without trailing `\n` triggers ureq IoKind::InvalidInput.
        assert_eq!(
            exercise_raw_responses(&[b"HTTP/1.1 200 OK", ok_sse])?.content,
            "recovered"
        );
        // Malformed status line triggers ureq ErrorKind::BadStatus.
        assert_eq!(
            exercise_raw_responses(&[b"NOT_HTTP\r\n\r\n", ok_sse])?.content,
            "recovered"
        );
        let err = exercise_raw_responses(&[
            b"NOT_HTTP\r\n\r\n",
            b"NOT_HTTP\r\n\r\n",
            b"NOT_HTTP\r\n\r\n",
        ])
        .unwrap_err();
        assert!(!err.is::<InterruptedStream>());
        let msg = err.to_string();
        assert!(!msg.contains("private-test-value") && !msg.contains("http://"));
        assert!(
            msg.contains("HTTP-статуса") || msg.contains("HTTP status line"),
            "{msg}"
        );
        Ok(())
    }

    #[test]
    fn transient_http_statuses_map_to_interrupted_stream() -> Result<()> {
        for status in [408, 500, 502, 503, 504, 520, 522, 524, 529] {
            assert!(is_retryable_status(status), "{status}");
        }
        for status in [400, 401, 403, 404, 422] {
            assert!(!is_retryable_status(status), "{status}");
        }
        let body = r#"{"error":{"message":"internal upstream glitch"}}"#;
        let resp_500 = format!(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let err = exercise_raw_responses(&[resp_500.as_bytes()]).unwrap_err();
        assert!(err.is::<InterruptedStream>(), "{err}");
        assert!(err.to_string().contains("500"));
        assert!(err.to_string().contains("internal upstream glitch"));
        Ok(())
    }

    #[test]
    fn length_stop_reports_actual_request_limit() {
        let err = exercise_server(&[Some(
            "data: {\"choices\":[{\"finish_reason\":\"length\"}]}\n\n",
        )])
        .unwrap_err();
        assert!(err.to_string().contains("1234"), "{err}");
        assert!(!err.is::<InterruptedStream>());

        let capped = exercise_server(&[Some(
            "data: {\"choices\":[{\"finish_reason\":\"length\"}],\"usage\":{\"completion_tokens\":100,\"completion_tokens_details\":{\"reasoning_tokens\":90}}}\n\n",
        )])
        .unwrap_err();
        let msg = capped.to_string();
        assert!(
            msg.contains("100") && msg.contains("90") && msg.contains("1234"),
            "{msg}"
        );
        assert!(!capped.is::<InterruptedStream>());
    }

    #[test]
    fn stream_options_rejection_detector_recognizes_provider_errors_and_caches_url() {
        assert!(should_retry_without_stream_options(
            "Provider HTTP 400: Extra inputs are not permitted: stream_options"
        ));
        assert!(should_retry_without_stream_options(
            "Provider HTTP 422: unknown parameter 'include_usage'"
        ));
        assert!(!should_retry_without_stream_options(
            "Provider HTTP 400: context_length_exceeded"
        ));

        let url = "http://127.0.0.1:19999/no-stream-options-test";
        assert!(stream_options_supported(url));
        mark_stream_options_unsupported(url);
        assert!(!stream_options_supported(url));
    }

    #[test]
    fn tab_title_payload_disables_reasoning_and_extracts_all_protocols() -> Result<()> {
        let mut provider =
            crate::native::provider_tests::provider("deepseek-reasoner", "secret-key", 64_000);
        provider.connection.url = "https://api.deepseek.com/v1".into();
        provider.reasoning = Reasoning::Max;
        provider.reasoning_api = ReasoningApi::DeepSeek;

        let payload = title_payload(&provider, "Сделай одностраничный сайт на HTML")?;
        assert_eq!(payload["thinking"]["type"], "disabled");
        assert!(payload.get("tools").is_none());
        assert!(payload.get("stream").is_none());

        assert_eq!(
            extract_non_stream_text(
                Protocol::ChatCompletions,
                &json!({"choices":[{"message":{"content":"\"Лендинг на HTML\""}}]})
            )
            .as_deref(),
            Some("\"Лендинг на HTML\"")
        );
        assert_eq!(
            extract_non_stream_text(
                Protocol::Responses,
                &json!({"output":[{"type":"message","content":[{"type":"output_text","text":"HTML Landing Page"}]}]})
            )
            .as_deref(),
            Some("HTML Landing Page")
        );
        assert_eq!(
            extract_non_stream_text(
                Protocol::AnthropicMessages,
                &json!({"content":[{"type":"text","text":"Одностраничный сайт"}]})
            )
            .as_deref(),
            Some("Одностраничный сайт")
        );

        // End-to-end loopback test for generate_tab_title
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let mut local = crate::native::provider_tests::provider("local", "synthetic-token", 32_000);
        local.connection.url = format!("http://{}/v1", listener.local_addr()?);
        local.reasoning = Reasoning::High;
        std::thread::scope(|scope| {
            let server = scope.spawn(move || -> Result<()> {
                let (mut socket, _) = listener.accept()?;
                let mut reader = BufReader::new(&socket);
                let mut size = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                        size = v.trim().parse()?;
                    }
                }
                let mut body = vec![0u8; size];
                reader.read_exact(&mut body)?;
                let req: Value = serde_json::from_slice(&body)?;
                assert!(req.get("tools").is_none());
                let resp = json!({
                    "choices": [{"message": {"role": "assistant", "content": "Название: «Сайт-визитка.»"}}]
                })
                .to_string();
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                    resp.len()
                )?;
                Ok(())
            });
            let title = generate_tab_title(&local, "Сделай мне красивый сайт-визитку")?;
            server.join().unwrap()?;
            assert_eq!(title, "Сайт-визитка");
            Result::<()>::Ok(())
        })?;

        // Fallback test: first request returns empty content (model burned max_tokens in reasoning),
        // second attempt retries with wider limit and succeeds.
        let listener2 = TcpListener::bind(("127.0.0.1", 0))?;
        let mut gateway = crate::native::provider_tests::provider(
            "deepseek/v4.1-flash",
            "synthetic-token",
            32_000,
        );
        gateway.connection.url = format!("http://{}/v1", listener2.local_addr()?);
        gateway.reasoning_api = ReasoningApi::Object;
        std::thread::scope(|scope| {
            let server = scope.spawn(move || -> Result<()> {
                for attempt in 0..2 {
                    let (mut socket, _) = listener2.accept()?;
                    let mut reader = BufReader::new(&socket);
                    let mut size = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                            size = v.trim().parse()?;
                        }
                    }
                    let mut body = vec![0u8; size];
                    reader.read_exact(&mut body)?;
                    let req: Value = serde_json::from_slice(&body)?;
                    let resp = if attempt == 0 {
                        assert_eq!(req["reasoning"]["enabled"], false);
                        json!({"choices":[{"message":{"role":"assistant","content":"","reasoning_content":"thinking..."},"finish_reason":"length"}]})
                    } else {
                        assert_eq!(req["reasoning"]["effort"], "low");
                        assert_eq!(req["max_tokens"], 2048);
                        json!({"choices":[{"message":{"role":"assistant","content":"3D Plush WebGL"},"finish_reason":"stop"}]})
                    }
                    .to_string();
                    write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                        resp.len()
                    )?;
                }
                Ok(())
            });
            let title = generate_tab_title(&gateway, "Create a realistic 3D plush toy")?;
            server.join().unwrap()?;
            assert_eq!(title, "3D Plush WebGL");
            Ok(())
        })
    }
}

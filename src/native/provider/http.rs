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

fn map_request_error(error: ureq::Error, key: &str) -> anyhow::Error {
    let interrupted = matches!(error, ureq::Error::Status(502..=504, _));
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

// Never display the raw transport or URL: either can include credentials.
fn connection_failure(error: &ureq::Transport) -> (&'static str, bool) {
    use ureq::ErrorKind as Kind;
    let io = error
        .source()
        .and_then(|e| e.downcast_ref::<std::io::Error>())
        .map(std::io::Error::kind);
    let tls = error
        .message()
        .is_some_and(|msg| msg.to_ascii_lowercase().contains("tls"));
    match (error.kind(), io) {
        (Kind::Dns, _) => (
            tr!(
                "DNS не нашёл адрес провайдера. Проверь имя сервера.",
                "DNS could not resolve the provider hostname."
            ),
            true,
        ),
        (Kind::InvalidUrl | Kind::UnknownScheme | Kind::InsecureRequestHttpsOnly, _) => (
            tr!(
                "Некорректный адрес провайдера. Проверь URL в /provider.",
                "Invalid provider URL. Check /provider."
            ),
            false,
        ),
        (Kind::ProxyConnect | Kind::ProxyUnauthorized | Kind::InvalidProxyUrl, _) => (
            tr!(
                "Не удалось подключиться через прокси. Проверь настройки прокси.",
                "Proxy connection failed. Check proxy settings."
            ),
            false,
        ),
        (Kind::ConnectionFailed, Some(IoKind::ConnectionRefused)) => (
            tr!(
                "Сервер отклонил подключение. Проверь адрес и порт.",
                "Connection refused. Check the server address and port."
            ),
            true,
        ),
        (Kind::ConnectionFailed, Some(IoKind::TimedOut | IoKind::WouldBlock)) => (
            tr!(
                "Истекло время подключения к провайдеру.",
                "Timed out connecting to the provider."
            ),
            true,
        ),
        (Kind::Io, Some(IoKind::TimedOut | IoKind::WouldBlock)) => (
            tr!(
                "Истекло время ожидания ответа провайдера.",
                "Timed out waiting for the provider response."
            ),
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
            ),
            true,
        ),
        _ if tls => (
            tr!(
                "Не удалось установить TLS-соединение. Проверь сертификат и адрес сервера.",
                "TLS handshake failed. Check the server certificate and address."
            ),
            false,
        ),
        (Kind::ConnectionFailed, _) => (
            tr!(
                "Не удалось установить соединение с сервером провайдера.",
                "Could not connect to the provider server."
            ),
            true,
        ),
        (Kind::TooManyRedirects, _) => (
            tr!(
                "Провайдер перенаправляет запрос. Проверь адрес API.",
                "Provider redirected the request. Check the API URL."
            ),
            false,
        ),
        _ => (
            tr!(
                "Не удалось прочитать HTTP-ответ провайдера. Проверь адрес API.",
                "Could not read the provider HTTP response. Check the API URL."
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
    request_with_timeout(provider, plan, canceled, sender, 120)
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
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(read_timeout_seconds))
        .timeout_write(Duration::from_secs(15))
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
    // At most one reconnect across the original and the stream_options fallback.
    // Never replay a received stream, an HTTP rejection or a slow inference here.
    let mut reconnected = false;
    let mut send = |body: &Value| {
        let result = send_once(body);
        if !reconnected
            && let Err(error) = &result
            && let ureq::Error::Transport(transport) = error.as_ref()
            && connection_failure(transport).1
        {
            reconnected = true;
            for _ in 0..10 {
                if canceled.load(Ordering::Relaxed) {
                    return result;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            if !canceled.load(Ordering::Relaxed) {
                return send_once(body);
            }
        }
        result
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
        BufReader::new(response.into_reader().take(16 * 1024 * 1024)),
        provider.anthropic(),
        provider.responses(),
        canceled,
        sender,
    )
    .map_err(|mut error| {
        let key = &provider.connection.key;
        if error.is::<OutputTruncated>() {
            let limit = plan.body[output_field(provider)].as_u64().unwrap_or(provider.output_limit().into());
            anyhow::anyhow!("{}", trf!(
                "{error} В запросе до {} токенов, включая рассуждения. Снизь уровень рассуждений или разбей задачу.",
                "{error} Requested up to {} tokens including reasoning. Reduce reasoning or split the task.",
                limit
            ))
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
        let error = exercise_server(&[None, None]).unwrap_err();
        assert!(!error.is::<InterruptedStream>());
        let message = error.to_string();
        assert!(!message.contains("private-test-value") && !message.contains("http://"));
        assert!(
            message.contains("оборвалось") || message.contains("closed"),
            "{message}"
        );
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
}

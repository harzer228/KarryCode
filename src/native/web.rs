use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::Read,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use url::Url;

pub const LOCAL_SEARX: &str = "http://127.0.0.1:8080";
pub const TIMEOUT: Duration = Duration::from_secs(15);
const MWMBL_SEARCH: &str = "https://api.mwmbl.org/api/v2/search/";
const KEENABLE_MCP: &str = "https://api.keenable.ai/mcp";

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Settings {
    pub searx: Option<String>,
    brave_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exa_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tavily_key: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    keenable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keenable_key: Option<String>,
    #[serde(default)]
    mwmbl: bool,
}

impl Settings {
    pub fn searx(url: String) -> Self {
        Self {
            searx: Some(url),
            ..Self::default()
        }
    }

    pub fn brave(key: String) -> Self {
        Self {
            brave_key: Some(key),
            ..Self::default()
        }
    }

    pub fn exa(key: String) -> Self {
        Self {
            exa_key: Some(key),
            ..Self::default()
        }
    }

    pub fn tavily(key: String) -> Self {
        Self {
            tavily_key: Some(key),
            ..Self::default()
        }
    }

    pub fn keenable(key: Option<String>) -> Self {
        let key = key.and_then(|k| {
            let trimmed = k.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        Self {
            keenable: true,
            keenable_key: key,
            ..Self::default()
        }
    }

    pub fn uses_keenable(&self) -> bool {
        self.keenable || self.keenable_key.is_some()
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        [
            self.brave_key.as_deref(),
            self.exa_key.as_deref(),
            self.tavily_key.as_deref(),
            self.keenable_key.as_deref(),
        ]
        .into_iter()
        .flatten()
    }

    pub fn builtin() -> Self {
        Self {
            mwmbl: true,
            ..Self::default()
        }
    }

    pub fn enabled(&self) -> bool {
        self.searx.is_some() || self.keys().next().is_some() || self.mwmbl || self.keenable
    }

    /// Returns the currently active search provider in the exact dispatch precedence of `search()`.
    pub fn active_provider(&self) -> ActiveProvider {
        if self.uses_keenable() {
            ActiveProvider::Keenable {
                has_key: self.keenable_key.is_some(),
            }
        } else if let Some(url) = &self.searx {
            ActiveProvider::Searx {
                local: url == LOCAL_SEARX,
                url: url.clone(),
            }
        } else if self.brave_key.is_some() {
            ActiveProvider::Brave
        } else if self.exa_key.is_some() {
            ActiveProvider::Exa
        } else if self.tavily_key.is_some() {
            ActiveProvider::Tavily
        } else if self.mwmbl {
            ActiveProvider::Mwmbl
        } else {
            ActiveProvider::Disabled
        }
    }

    pub fn status_summary(&self) -> String {
        match self.active_provider() {
            ActiveProvider::Disabled => tr!("○ выключен", "○ disabled").to_owned(),
            ActiveProvider::Mwmbl => tr!(
                "● активен · Mwmbl (без ключа)",
                "● active · Mwmbl (keyless)"
            )
            .to_owned(),
            ActiveProvider::Searx { local: true, .. } => {
                tr!("● активен · Локальный SearXNG", "● active · Local SearXNG").to_owned()
            }
            ActiveProvider::Searx { local: false, url } => {
                let host = Url::parse(&url)
                    .ok()
                    .and_then(|u| u.host_str().map(ToOwned::to_owned))
                    .unwrap_or(url);
                trf!(
                    "● активен · SearXNG ({host})",
                    "● active · SearXNG ({host})"
                )
            }
            ActiveProvider::Brave => {
                tr!("● активен · Brave Search", "● active · Brave Search").to_owned()
            }
            ActiveProvider::Exa => tr!("● активен · Exa", "● active · Exa").to_owned(),
            ActiveProvider::Tavily => tr!("● активен · Tavily", "● active · Tavily").to_owned(),
            ActiveProvider::Keenable { has_key: true } => {
                tr!("● активен · Keenable (ключ)", "● active · Keenable (key)").to_owned()
            }
            ActiveProvider::Keenable { has_key: false } => tr!(
                "● активен · Keenable (без ключа)",
                "● active · Keenable (keyless)"
            )
            .to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActiveProvider {
    Disabled,
    Mwmbl,
    Searx { local: bool, url: String },
    Brave,
    Exa,
    Tavily,
    Keenable { has_key: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchSource {
    Searx,
    Brave,
    Exa,
    Tavily,
    Keenable,
    Mwmbl,
}

fn client() -> ureq::AgentBuilder {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(3))
        .timeout(TIMEOUT)
}

pub fn parse_searx(input: &str) -> Result<String> {
    super::endpoint(input)
}

pub fn search(settings: &Settings, query: &str) -> Result<String> {
    ensure!(
        !query.trim().is_empty()
            && query.chars().count() <= 500
            && !query.contains(['\n', '\r', '\0']),
        "Expected a single search query of up to 500 characters"
    );
    if settings.uses_keenable() {
        return search_keenable_at(KEENABLE_MCP, settings.keenable_key.as_deref(), query);
    }
    let agent = client().build();
    let (response, source) = if let Some(base) = &settings.searx {
        (
            agent
                .get(&format!("{base}/search"))
                .query("q", query)
                .query("format", "json")
                .call(),
            SearchSource::Searx,
        )
    } else if let Some(key) = &settings.brave_key {
        (
            agent
                .get("https://api.search.brave.com/res/v1/llm/context")
                .query("q", query)
                .query("maximum_number_of_urls", "8")
                .set("X-Subscription-Token", key)
                .call(),
            SearchSource::Brave,
        )
    } else if let Some(key) = &settings.exa_key {
        let body = serde_json::json!({
            "query": query, "numResults": 8, "contents": {"text": {"maxCharacters": 1000}}
        });
        (
            agent
                .post("https://api.exa.ai/search")
                .set("x-api-key", key)
                .set("Content-Type", "application/json")
                .send_string(&body.to_string()),
            SearchSource::Exa,
        )
    } else if let Some(key) = &settings.tavily_key {
        let body = serde_json::json!({"query": query, "max_results": 8});
        (
            agent
                .post("https://api.tavily.com/search")
                .set("Authorization", &format!("Bearer {key}"))
                .set("Content-Type", "application/json")
                .send_string(&body.to_string()),
            SearchSource::Tavily,
        )
    } else if settings.mwmbl {
        (
            agent
                .get(MWMBL_SEARCH)
                .query("q", query)
                .set("Accept", "application/json")
                .call(),
            SearchSource::Mwmbl,
        )
    } else {
        bail!(tr!(
            "Веб-поиск выключен. Выбери поисковик в /search.",
            "Web search is off. Choose a search provider in /search."
        ));
    };
    let response = response.map_err(|error| match error {
        ureq::Error::Status(403, _) if source == SearchSource::Searx => anyhow::anyhow!(tr!(
            "SearXNG запретил запрос (HTTP 403). Проверь доступ и формат json в search.formats.",
            "SearXNG denied the request (HTTP 403). Check access and enable json in search.formats."
        )),
        ureq::Error::Transport(_) if settings.searx.as_deref() == Some(LOCAL_SEARX) => anyhow::anyhow!(tr!(
            "SearXNG не отвечает на 127.0.0.1:8080. Запусти локальный сервер или выбери другой сервис в /search.",
            "SearXNG is not responding at 127.0.0.1:8080. Start the local server or choose another service in /search."
        )),
        ureq::Error::Status(429, _) if source == SearchSource::Mwmbl => anyhow::anyhow!(tr!(
            "Mwmbl ограничил запросы с этого IP (HTTP 429). Повтори поиск позже или выбери другой сервис в /search.",
            "Mwmbl rate-limited this IP (HTTP 429). Try again later or choose another provider in /search."
        )),
        other if source == SearchSource::Mwmbl => anyhow::anyhow!("Mwmbl: {}", network_error(other)),
        other => network_error(other),
    })?;
    let body = bounded(response, 512 * 1024)?;
    let value: Value = serde_json::from_str(&body).context(tr!(
        "Поисковик не вернул JSON",
        "Search service did not return JSON"
    ))?;
    let formatted = format_results(&value, source)?;
    if source == SearchSource::Mwmbl {
        Ok(format!("Mwmbl\n\n{formatted}"))
    } else {
        Ok(formatted)
    }
}

fn format_results(value: &Value, source: SearchSource) -> Result<String> {
    let results = match source {
        SearchSource::Searx
        | SearchSource::Mwmbl
        | SearchSource::Exa
        | SearchSource::Tavily
        | SearchSource::Keenable => &value["results"],
        SearchSource::Brave => &value["grounding"]["generic"],
    };
    let items = results.as_array().context(tr!(
        "Неожиданный формат результатов поиска",
        "Unexpected search result format"
    ))?;
    let mut output = Vec::new();
    for item in items.iter().take(8) {
        let Some(address) = item["url"].as_str() else {
            continue;
        };
        if address.chars().any(char::is_control) || public_url(address).is_err() {
            continue;
        }
        let title = item["title"].as_str().unwrap_or(address);
        let snippets = if source == SearchSource::Brave {
            item["snippets"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default()
        } else if source == SearchSource::Exa {
            item["text"].as_str().unwrap_or("").to_owned()
        } else if source == SearchSource::Keenable {
            item["snippet"]
                .as_str()
                .or_else(|| item["content"].as_str())
                .unwrap_or("")
                .to_owned()
        } else {
            item["content"].as_str().unwrap_or("").to_owned()
        };
        output.push(format!(
            "{}\n{}\n{}",
            clean(title, 220),
            address,
            clean(&snippets, 1000)
        ));
    }
    if !output.is_empty() {
        return Ok(output.join("\n\n"));
    }
    if source == SearchSource::Searx
        && let Some(engines) = value["unresponsive_engines"].as_array()
    {
        let failed: Vec<_> = engines
            .iter()
            .filter_map(|engine| engine[0].as_str().map(|name| clean(name, 40)))
            .take(5)
            .collect();
        if !failed.is_empty() {
            bail!(trf!(
                "SearXNG ответил, но результатов нет. Ошибки поисковых движков: {}. Проверь соединение сервера с интернетом или его настройки.",
                "SearXNG responded with no results. Search engines reported errors: {}. Check the server's internet access or settings.",
                failed.join(", ")
            ));
        }
    }
    Ok(tr!("Результатов нет.", "No search results.").into())
}

fn network_error(error: ureq::Error) -> anyhow::Error {
    match error {
        ureq::Error::Status(status, _) => anyhow::anyhow!("HTTP {status}"),
        ureq::Error::Transport(error) => {
            anyhow::anyhow!("Network request failed ({})", error.kind())
        }
    }
}

fn clean(text: &str, count: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(count)
        .collect()
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a > 0
                && a < 224
                && !v4.is_private()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_documentation()
                && !(a == 100 && (64..128).contains(&b))
                && !(a == 198 && matches!(b, 18 | 19))
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return public_ip(mapped.into());
            }
            v6.segments()[0] & 0xe000 == 0x2000
                && v6.segments()[0] != 0x2002
                && !(v6.segments()[0] == 0x2001 && v6.segments()[1] == 0x0db8)
        }
    }
}

fn public_url(input: &str) -> Result<Url> {
    let url = Url::parse(input)?;
    ensure!(
        matches!(url.scheme(), "https" | "http")
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none(),
        "Expected a public HTTP(S) link"
    );
    match url
        .host()
        .context(tr!("В URL отсутствует сервер", "URL needs a host"))?
    {
        url::Host::Domain(name) => ensure!(
            name.contains('.') && !name.ends_with(".local") && !name.ends_with(".localhost"),
            "Expected a public hostname"
        ),
        url::Host::Ipv4(ip) => ensure!(public_ip(ip.into()), "Expected a public address"),
        url::Host::Ipv6(ip) => ensure!(public_ip(ip.into()), "Expected a public address"),
    }
    Ok(url)
}

fn public_resolver(host: &str) -> std::io::Result<Vec<SocketAddr>> {
    let addresses: Vec<_> = host.to_socket_addrs()?.collect();
    if addresses.is_empty() || addresses.iter().any(|address| !public_ip(address.ip())) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Expected a public address",
        ));
    }
    Ok(addresses)
}

fn parse_mcp_http_json(body: &str) -> Result<Value> {
    let trimmed = body.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Ok(value);
    }
    // Streamable HTTP MCP servers may wrap the JSON-RPC envelope in SSE `data:` frames.
    let mut last_json = None;
    for line in trimmed.lines() {
        if let Some(payload) = line.strip_prefix("data:") {
            let payload = payload.trim();
            if !payload.is_empty()
                && let Ok(value) = serde_json::from_str::<Value>(payload)
            {
                last_json = Some(value);
            }
        }
    }
    last_json.context(tr!(
        "Keenable не вернул JSON",
        "Keenable did not return JSON"
    ))
}

fn call_keenable_tool(
    endpoint: &str,
    key: Option<&str>,
    tool_name: &str,
    arguments: Value,
    timeout: Duration,
) -> Result<String> {
    let agent = client().timeout(timeout).build();
    let payload = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": tool_name,
            "arguments": arguments,
        }
    });
    let mut req = agent
        .post(endpoint)
        .set("Content-Type", "application/json")
        .set("Accept", "application/json, text/event-stream");
    if let Some(key) = key.map(str::trim).filter(|k| !k.is_empty()) {
        req = req.set("Authorization", &format!("Bearer {key}"));
    }
    let response = req
        .send_string(&payload.to_string())
        .map_err(|error| match error {
            ureq::Error::Status(401 | 403, _) => anyhow::anyhow!(tr!(
                "Keenable отклонил запрос (HTTP 401/403). Проверь API-ключ в /search.",
                "Keenable denied the request (HTTP 401/403). Check your API key in /search."
            )),
            ureq::Error::Status(429, _) => anyhow::anyhow!(tr!(
                "Keenable ограничил частоту запросов (HTTP 429). Повтори чуть позже или добавь API-ключ в /search.",
                "Keenable rate-limited this request (HTTP 429). Try again shortly or add an API key in /search."
            )),
            other => anyhow::anyhow!("Keenable: {}", network_error(other)),
        })?;
    let body = bounded(response, 1024 * 1024)?;
    let envelope = parse_mcp_http_json(&body)?;
    if let Some(err) = envelope.get("error") {
        let message = err["message"]
            .as_str()
            .map(|m| clean(m, 240))
            .unwrap_or_else(|| "MCP error".into());
        bail!("Keenable: {message}");
    }
    let result = envelope.get("result").context(tr!(
        "Неожиданный ответ Keenable",
        "Unexpected Keenable response"
    ))?;
    let text = result["content"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if result["isError"].as_bool() == Some(true) {
        let message = clean(text.trim(), 240);
        bail!(
            "Keenable: {}",
            if message.is_empty() {
                "tool error"
            } else {
                &message
            }
        );
    }
    Ok(text)
}

fn search_keenable_at(endpoint: &str, key: Option<&str>, query: &str) -> Result<String> {
    let raw = call_keenable_tool(
        endpoint,
        key,
        "search_web_pages",
        serde_json::json!({
            "query": query,
            "max_results": 8,
            "output_format": "json"
        }),
        TIMEOUT,
    )?;
    let parsed: Value = serde_json::from_str(&raw).context(tr!(
        "Keenable вернул некорректный формат результатов поиска",
        "Keenable returned an unexpected search result format"
    ))?;
    format_results(&parsed, SearchSource::Keenable)
}

fn fetch_keenable_at(
    endpoint: &str,
    key: Option<&str>,
    url: &str,
    cancel: &AtomicBool,
) -> Result<String> {
    ensure!(!cancel.load(Ordering::Relaxed), "Page request stopped");
    let content = call_keenable_tool(
        endpoint,
        key,
        "fetch_page_content",
        serde_json::json!({
            "urls": [url],
            "max_chars": 16000,
            "output_format": "text"
        }),
        TIMEOUT,
    )?;
    ensure!(!cancel.load(Ordering::Relaxed), "Page request stopped");
    let cleaned: String = content
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .take(16_400)
        .collect();
    ensure!(
        !cleaned.trim().is_empty(),
        "Keenable returned empty page content"
    );
    Ok(format!("Source: {url}\n{cleaned}"))
}

pub fn fetch_with_settings(
    settings: &Settings,
    address: &str,
    cancel: &AtomicBool,
) -> Result<String> {
    let url = public_url(address)?;
    if settings.uses_keenable() {
        match fetch_keenable_at(
            KEENABLE_MCP,
            settings.keenable_key.as_deref(),
            url.as_str(),
            cancel,
        ) {
            Ok(text) => return Ok(text),
            Err(_) if cancel.load(Ordering::Relaxed) => bail!("Page request stopped"),
            Err(_) => {}
        }
    }
    fetch(address, cancel)
}

const FETCH_ACCEPT: &str = "text/html,application/xhtml+xml,text/markdown,text/plain,application/json;q=0.9,application/xml;q=0.8,*/*;q=0.1";

fn is_supported_text_type(kind: &str) -> bool {
    kind.starts_with("text/")
        || matches!(
            kind,
            "application/json"
                | "application/xhtml+xml"
                | "application/xml"
                | "application/javascript"
                | "application/x-javascript"
                | "application/ecmascript"
                | "application/yaml"
                | "application/x-yaml"
                | "application/toml"
        )
        || kind.ends_with("+json")
        || kind.ends_with("+xml")
}

pub fn fetch(address: &str, cancel: &AtomicBool) -> Result<String> {
    let url = public_url(address)?;
    let agent = client().resolver(public_resolver).build();
    fetch_with_agent(&agent, url, true, cancel)
}

fn fetch_with_agent(
    agent: &ureq::Agent,
    mut url: Url,
    require_public_redirects: bool,
    cancel: &AtomicBool,
) -> Result<String> {
    let started = Instant::now();
    for _ in 0..4 {
        let remaining = TIMEOUT.saturating_sub(started.elapsed());
        ensure!(
            !cancel.load(Ordering::Relaxed) && !remaining.is_zero(),
            "Page request stopped"
        );
        let response = match agent
            .get(url.as_str())
            .timeout(remaining)
            .set("Accept", FETCH_ACCEPT)
            .call()
        {
            Ok(resp) => resp,
            Err(ureq::Error::Status(406 | 415, _)) => {
                let remaining = TIMEOUT.saturating_sub(started.elapsed());
                ensure!(
                    !cancel.load(Ordering::Relaxed) && !remaining.is_zero(),
                    "Page request stopped"
                );
                agent
                    .get(url.as_str())
                    .timeout(remaining)
                    .set("Accept", "*/*")
                    .call()
                    .map_err(network_error)?
            }
            Err(error) => return Err(network_error(error)),
        };
        if (300..400).contains(&response.status()) {
            let next = url.join(response.header("location").context(tr!(
                "У перенаправления нет адреса назначения",
                "Redirect has no destination"
            ))?)?;
            url = if require_public_redirects {
                public_url(next.as_str())?
            } else {
                next
            };
            continue;
        }
        let kind = response
            .header("Content-Type")
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        ensure!(
            is_supported_text_type(&kind),
            "This URL did not return a supported text page"
        );
        let body = bounded(response, 1024 * 1024)?;
        let body = if matches!(kind.as_str(), "text/html" | "application/xhtml+xml") {
            html_text(&body)
        } else {
            body
        };
        let mut text = format!("Source: {url}\n");
        let mut chars = body
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'));
        text.extend(chars.by_ref().take(16000));
        if chars.next().is_some() {
            text.push_str("\n[page text truncated]");
        }
        return Ok(text);
    }
    bail!(tr!("Слишком много перенаправлений", "Too many redirects"))
}

fn bounded(response: ureq::Response, limit: u64) -> Result<String> {
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "Response exceeds the download limit"
    );
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn html_text(html: &str) -> String {
    let mut text = String::new();
    let mut rest = html;
    let mut hidden = None;
    while let Some((before, suffix)) = rest.split_once('<') {
        if hidden.is_none() {
            text.push_str(before);
        }
        let Some((tag, tail)) = suffix.split_once('>') else {
            break;
        };
        rest = tail;
        let tag = tag
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if let Some(name) = hidden {
            if tag.strip_prefix('/') == Some(name) {
                hidden = None;
            }
        } else if matches!(tag.as_str(), "script" | "style" | "noscript") {
            hidden = Some(match tag.as_str() {
                "script" => "script",
                "style" => "style",
                _ => "noscript",
            });
        } else {
            text.push(' ');
        }
    }
    if hidden.is_none() {
        text.push_str(rest);
    }
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires network access to the Mwmbl API"]
    fn live_mwmbl_search_returns_public_results() -> Result<()> {
        let result = search(&Settings::builtin(), "Rust programming language")?;
        assert!(result.starts_with("Mwmbl\n\n"));
        assert!(result.contains("rust-lang.org"));
        Ok(())
    }

    #[test]
    fn exa_and_tavily_keep_only_the_selected_key_and_public_results() -> Result<()> {
        let results = serde_json::json!({"results": [
            {"url":"https://example.com","title":"Sample","text":"Page text","content":"Excerpt"},
            {"url":"http://127.0.0.1/","title":"Local"}
        ]});
        for (settings, source, snippet) in [
            (
                Settings::exa("mock-key".into()),
                SearchSource::Exa,
                "Page text",
            ),
            (
                Settings::tavily("mock-key".into()),
                SearchSource::Tavily,
                "Excerpt",
            ),
        ] {
            let saved: Settings = serde_json::from_value(serde_json::to_value(settings)?)?;
            assert!(saved.enabled());
            assert_eq!(saved.keys().collect::<Vec<_>>(), ["mock-key"]);
            assert_eq!(
                format_results(&results, source)?,
                format!("Sample\nhttps://example.com\n{snippet}")
            );
        }
        Ok(())
    }

    #[test]
    fn reads_searx_and_brave_result_shapes() -> Result<()> {
        let searx = serde_json::json!({"results": [
            {"url":"https://docs.rs","title":"Docs.rs","content":"Rust docs"},
            {"url":"http://127.0.0.1/","title":"Private","content":"not a public result"}
        ]});
        let formatted = format_results(&searx, SearchSource::Searx)?;
        assert!(formatted.contains("Docs.rs\nhttps://docs.rs\nRust docs"));
        assert!(!formatted.contains("Private"));
        let brave = serde_json::json!({"grounding":{"generic":[{"url":"https://doc.rust-lang.org","title":"Rust","snippets":["Reference","Library"]}]}});
        assert!(format_results(&brave, SearchSource::Brave)?.contains("Reference Library"));
        Ok(())
    }

    #[test]
    fn empty_searx_results_report_upstream_errors() {
        let value = serde_json::json!({
            "results": [], "unresponsive_engines": [["duckduckgo", "timeout"]]
        });
        let error = format_results(&value, SearchSource::Searx).unwrap_err();
        assert!(error.to_string().contains("duckduckgo"));
        assert!(format_results(&serde_json::json!({"results": []}), SearchSource::Searx).is_ok());
    }

    #[test]
    fn mwmbl_results_include_public_links_and_snippets() -> Result<()> {
        let value = serde_json::json!({
            "query": "rust",
            "number_of_results": 3,
            "results": [
                {"url": "https://doc.rust-lang.org/book/", "title": "Rust Book", "content": "Get started with Rust."},
                {"url": "http://127.0.0.1/secret", "title": "Local"},
                {"url": "https://example.org/\n", "title": "Invalid"}
            ]
        });
        assert_eq!(
            format_results(&value, SearchSource::Mwmbl)?,
            "Rust Book\nhttps://doc.rust-lang.org/book/\nGet started with Rust."
        );
        Ok(())
    }

    #[test]
    fn legacy_search_settings_keep_their_provider_and_saved_disable() -> Result<()> {
        let disabled: Settings = serde_json::from_str(r#"{"searx":null,"brave_key":null}"#)?;
        assert!(!disabled.enabled());

        let searx: Settings =
            serde_json::from_str(r#"{"searx":"http://127.0.0.1:8080","brave_key":null}"#)?;
        assert_eq!(searx.searx.as_deref(), Some(LOCAL_SEARX));
        assert!(!searx.mwmbl);

        let brave: Settings = serde_json::from_str(r#"{"searx":null,"brave_key":"test"}"#)?;
        assert_eq!(brave.brave_key.as_deref(), Some("test"));
        assert!(!brave.mwmbl);

        let builtin: Settings =
            serde_json::from_str(&serde_json::to_string(&Settings::builtin())?)?;
        assert!(builtin.enabled() && builtin.mwmbl);
        assert!(builtin.searx.is_none() && builtin.brave_key.is_none());
        Ok(())
    }

    #[test]
    fn fetch_rejects_local_destinations_and_drops_inline_scripts() {
        for url in [
            "http://localhost/",
            "http://127.1/",
            "http://[::ffff:127.0.0.1]/",
            "file:///test",
            "http://169.254.169.254/",
            "http://name:secret@example.com/",
        ] {
            assert!(public_url(url).is_err(), "{url}");
        }
        assert_eq!(
            html_text("<p>Hello</p><script>private</script><p>&lt;world&gt;</p>"),
            "Hello <world>"
        );
    }

    #[test]
    fn keenable_settings_mask_key_and_support_keyless_mode() -> Result<()> {
        let with_key = Settings::keenable(Some("keen_test_secret".into()));
        assert!(with_key.enabled() && with_key.uses_keenable());
        assert_eq!(with_key.keys().collect::<Vec<_>>(), ["keen_test_secret"]);
        let rt: Settings = serde_json::from_str(&serde_json::to_string(&with_key)?)?;
        assert!(rt.uses_keenable());
        assert_eq!(rt.keys().collect::<Vec<_>>(), ["keen_test_secret"]);

        let keyless = Settings::keenable(Some("   ".into()));
        assert!(keyless.enabled() && keyless.uses_keenable());
        assert!(keyless.keys().next().is_none());
        let rt_keyless: Settings = serde_json::from_str(&serde_json::to_string(&keyless)?)?;
        assert!(rt_keyless.enabled() && rt_keyless.uses_keenable());
        assert!(rt_keyless.keys().next().is_none());
        Ok(())
    }

    #[test]
    fn keenable_loopback_search_and_fetch_parse_mcp_envelopes() -> Result<()> {
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
            thread,
        };

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut content_len = 0usize;
                let mut auth_ok = false;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                    if lower.starts_with("authorization: bearer synth-keen-key") {
                        auth_ok = true;
                    }
                }
                let mut body = vec![0u8; content_len];
                let _ = reader.read_exact(&mut body);
                let req: Value = serde_json::from_slice(&body).unwrap_or_default();
                let tool = req["params"]["name"].as_str().unwrap_or("");
                let resp = if !auth_ok {
                    serde_json::json!({"jsonrpc":"2.0","id":1,"error":{"message":"unauthorized"}})
                } else if tool == "search_web_pages" {
                    let inner = serde_json::json!({
                        "results": [
                            {"title":"Rust Lang","url":"https://www.rust-lang.org","snippet":"A systems language."},
                            {"title":"Local Leak","url":"http://127.0.0.1/admin","snippet":"private"}
                        ]
                    })
                    .to_string();
                    serde_json::json!({
                        "jsonrpc":"2.0",
                        "id":1,
                        "result":{"content":[{"type":"text","text":inner}]}
                    })
                } else {
                    serde_json::json!({
                        "jsonrpc":"2.0",
                        "id":1,
                        "result":{"content":[{"type":"text","text":"# Clean Markdown\nBody text."}]}
                    })
                };
                let bytes = resp.to_string().into_bytes();
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&bytes);
            }
        });

        let endpoint = format!("http://{addr}/mcp");
        let results = search_keenable_at(&endpoint, Some("synth-keen-key"), "rust")?;
        assert!(results.contains("Rust Lang\nhttps://www.rust-lang.org\nA systems language."));
        assert!(!results.contains("Local Leak"));

        let page = fetch_keenable_at(
            &endpoint,
            Some("synth-keen-key"),
            "https://example.com",
            &AtomicBool::new(false),
        )?;
        assert!(page.contains("Source: https://example.com"));
        assert!(page.contains("# Clean Markdown"));

        let _ = server.join();
        Ok(())
    }

    #[test]
    fn fetch_accepts_json_xhtml_retries_http_415_and_rejects_binary() -> Result<()> {
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
            thread,
        };

        assert!(is_supported_text_type("text/html"));
        assert!(is_supported_text_type("application/json"));
        assert!(is_supported_text_type("application/vnd.github+json"));
        assert!(is_supported_text_type("application/xhtml+xml"));
        assert!(is_supported_text_type("application/javascript"));
        assert!(!is_supported_text_type("application/octet-stream"));
        assert!(!is_supported_text_type("image/png"));
        assert!(!is_supported_text_type("application/pdf"));

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let server = thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut path = String::new();
                let mut accept = String::new();
                let mut first = true;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if first {
                        first = false;
                        path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                    } else if let Some(val) = line.to_ascii_lowercase().strip_prefix("accept:") {
                        accept = val.trim().to_owned();
                    }
                }
                let (status, ct, body) = match path.as_str() {
                    "/strict" if accept != "*/*" => (
                        "415 Unsupported Media Type",
                        "application/json",
                        r#"{"message":"unsupported media type"}"#,
                    ),
                    "/strict" => (
                        "200 OK",
                        "application/vnd.github+json; charset=utf-8",
                        r#"{"name":"KarryCode"}"#,
                    ),
                    "/xhtml" => (
                        "200 OK",
                        "application/xhtml+xml",
                        "<html><body><h1>Title</h1><p>Body</p></body></html>",
                    ),
                    _ => ("200 OK", "application/octet-stream", "binary"),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let agent = client().build();
        let cancel = AtomicBool::new(false);

        let strict = fetch_with_agent(
            &agent,
            Url::parse(&format!("http://{addr}/strict"))?,
            false,
            &cancel,
        )?;
        assert!(strict.contains(r#"{"name":"KarryCode"}"#), "{strict}");

        let xhtml = fetch_with_agent(
            &agent,
            Url::parse(&format!("http://{addr}/xhtml"))?,
            false,
            &cancel,
        )?;
        assert!(xhtml.contains("Title Body"), "{xhtml}");

        let binary_err = fetch_with_agent(
            &agent,
            Url::parse(&format!("http://{addr}/bin"))?,
            false,
            &cancel,
        )
        .unwrap_err();
        assert!(binary_err.to_string().contains("supported text page"));

        let _ = server.join();
        Ok(())
    }

    #[test]
    fn active_provider_and_status_summary_cover_every_backend() {
        let disabled = Settings::default();
        assert_eq!(disabled.active_provider(), ActiveProvider::Disabled);
        assert!(disabled.status_summary().contains('○'));

        let mwmbl = Settings::builtin();
        assert_eq!(mwmbl.active_provider(), ActiveProvider::Mwmbl);
        assert!(mwmbl.status_summary().contains("Mwmbl"));

        let local = Settings::searx(LOCAL_SEARX.to_owned());
        assert_eq!(
            local.active_provider(),
            ActiveProvider::Searx {
                local: true,
                url: LOCAL_SEARX.to_owned()
            }
        );
        assert!(local.status_summary().contains("SearXNG"));

        let custom = Settings::searx("https://search.example.org".to_owned());
        assert_eq!(
            custom.active_provider(),
            ActiveProvider::Searx {
                local: false,
                url: "https://search.example.org".to_owned()
            }
        );
        assert!(custom.status_summary().contains("search.example.org"));

        assert_eq!(
            Settings::brave("synth-key".into()).active_provider(),
            ActiveProvider::Brave
        );
        assert_eq!(
            Settings::exa("synth-key".into()).active_provider(),
            ActiveProvider::Exa
        );
        assert_eq!(
            Settings::tavily("synth-key".into()).active_provider(),
            ActiveProvider::Tavily
        );

        let keen_key = Settings::keenable(Some("synth-keen".into()));
        assert_eq!(
            keen_key.active_provider(),
            ActiveProvider::Keenable { has_key: true }
        );
        assert!(keen_key.status_summary().contains("Keenable"));

        let keen_free = Settings::keenable(None);
        assert_eq!(
            keen_free.active_provider(),
            ActiveProvider::Keenable { has_key: false }
        );
        assert!(keen_free.status_summary().contains("Keenable"));
    }
}

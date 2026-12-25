//! Built-in routes. A selection creates an empty, editable connection, never
//! a saved account. Project files cannot change the destination of a preset.
use super::{
    endpoint,
    models::{Connection, Protocol},
    ui::Screen,
};
use Protocol::{AnthropicMessages as Messages, ChatCompletions as Chat, Responses};
use anyhow::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::native) enum Category {
    Popular,
    Local,
    Cloud,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) struct ProviderEntry {
    pub(in crate::native) name: String,
    pub(in crate::native) badge: String,
    pub(in crate::native) host: String,
    pub(in crate::native) base_url: String,
    pub(in crate::native) protocols: String,
    pub(in crate::native) aliases: String,
    pub(in crate::native) category: Category,
    pub(in crate::native) note: Option<&'static str>,
    pub(in crate::native) keyless: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) enum ProviderPick {
    Custom {
        prefill_name: Option<String>,
        prefill_url: Option<String>,
    },
    Preset(usize),
    Skip,
}

pub(super) struct Preset {
    name: &'static str,
    base: &'static str,
    protocols: &'static [Protocol],
    aliases: &'static str,
    category: Category,
}

const fn route(
    name: &'static str,
    base: &'static str,
    protocols: &'static [Protocol],
    aliases: &'static str,
    category: Category,
) -> Preset {
    Preset {
        name,
        base,
        protocols,
        aliases,
        category,
    }
}

pub(super) const CUSTOM_PRESET: Preset = route(
    "",
    "",
    &[Chat, Responses, Messages],
    "custom manual compatible свой вручную",
    Category::Cloud,
);

const CONSOLE: &str = "https://opencode.ai/inference/openai/v1";
pub(super) const COMMAND_CODE: &str = "https://api.commandcode.ai/provider/v1";
const MODAL: &str = "{deployment}";
const VERTEX: &str = "https://{region}-aiplatform.googleapis.com/v1/projects/{project}/locations/{region}/endpoints/openapi";

// The first protocol is the default. Manual setup lives in `CUSTOM_PRESET`
// and is pinned separately at the top of the provider picker.
#[rustfmt::skip]
const PRESETS: &[Preset] = &[
    route("OpenAI", "https://api.openai.com/v1", &[Responses, Chat], "gpt gpt-4 gpt-5 o1 o3 o4 codex chatgpt", Category::Popular),
    route("Anthropic", "https://api.anthropic.com/v1", &[Messages], "claude sonnet opus haiku", Category::Popular),
    route("Ollama", "http://127.0.0.1:11434/v1", &[Chat, Responses], "local локальный llama qwen", Category::Local),
    route("CommandCode", COMMAND_CODE, &[Chat, Responses, Messages], "command code cmd", Category::Popular),
    route("DeepSeek", "https://api.deepseek.com/v1", &[Chat, Responses, Messages], "deepseek r1 v3 reasoner", Category::Popular),
    route("Google Gemini · AI Studio", "https://generativelanguage.googleapis.com/v1beta/openai", &[Chat], "gemini google aistudio flash pro", Category::Popular),
    route("OpenRouter", "https://openrouter.ai/api/v1", &[Chat, Responses, Messages], "router gateway aggregator claude gpt gemini", Category::Popular),
    route("OpenCode Console", CONSOLE, &[Chat, Responses], "zen opencode", Category::Cloud),
    route("OpenCode Zen", "https://opencode.ai/zen/v1", &[Chat, Responses, Messages], "legacy opencode", Category::Cloud),
    route("OpenCode Go", "https://opencode.ai/zen/go/v1", &[Chat, Messages], "subscription opencode", Category::Cloud),
    route("xAI · Grok", "https://api.x.ai/v1", &[Responses, Chat], "grok xai", Category::Popular),
    route("Mistral", "https://api.mistral.ai/v1", &[Chat], "la plateforme codestral", Category::Popular),
    route("Moonshot AI · Kimi", "https://api.moonshot.ai/v1", &[Chat, Messages], "kimi moonshot", Category::Popular),
    route("Z.AI · GLM", "https://api.z.ai/api/paas/v4", &[Chat], "zhipu zai glm", Category::Popular),
    route("MiniMax", "https://api.minimax.io/anthropic/v1", &[Messages, Chat], "minimax", Category::Popular),
    route("Alibaba Cloud · Qwen", "https://dashscope-intl.aliyuncs.com/compatible-mode/v1", &[Chat], "dashscope model studio qwen", Category::Popular),
    route("BytePlus · Coding Plan", "https://ark.ap-southeast.bytepluses.com/api/coding/v3", &[Chat, Messages], "bytedance volcengine ark doubao", Category::Cloud),
    route("Cohere", "https://api.cohere.ai/compatibility/v1", &[Chat], "command r", Category::Cloud),
    route("Perplexity", "https://api.perplexity.ai", &[Chat], "sonar search", Category::Cloud),
    route("AiHubMix", "https://aihubmix.com/v1", &[Chat, Messages, Responses], "gateway proxy", Category::Cloud),
    route("Baseten", "https://inference.baseten.co/v1", &[Chat, Responses, Messages], "inference", Category::Cloud),
    route("Baseten Dedicated", "https://model-{model}.api.baseten.co/environments/production/sync/v1", &[Chat], "dedicated", Category::Cloud),
    route("Cerebras", "https://api.cerebras.ai/v1", &[Chat], "fast llama", Category::Cloud),
    route("Chutes AI", "https://llm.chutes.ai/v1", &[Chat], "chutes", Category::Cloud),
    route("Chutes AI · Messages", "https://claude.chutes.ai/v1", &[Messages], "anthropic proxy claude", Category::Cloud),
    route("Cloudflare Workers AI", "https://api.cloudflare.com/client/v4/accounts/{account}/ai/v1", &[Chat], "cf workers", Category::Cloud),
    route("DeepInfra", "https://api.deepinfra.com/v1/openai", &[Chat], "inference", Category::Cloud),
    route("Fireworks AI", "https://api.fireworks.ai/inference/v1", &[Chat, Messages], "fireworks inference", Category::Cloud),
    route("Groq", "https://api.groq.com/openai/v1", &[Chat], "fast llama whisper", Category::Popular),
    route("Hugging Face", "https://router.huggingface.co/v1", &[Chat], "hf inference providers", Category::Cloud),
    route("Hyperbolic", "https://api.hyperbolic.xyz/v1", &[Chat], "inference", Category::Cloud),
    route("Inference.net", "https://api.inference.net/v1", &[Chat, Messages], "inference", Category::Cloud),
    route("Inference.net · US", "https://us.api.inference.net/v1", &[Chat, Messages], "inference us", Category::Cloud),
    route("Melious", "https://api.melious.ai/v1", &[Chat], "gateway", Category::Cloud),
    route("Modal", MODAL, &[Chat], "model apis serverless", Category::Cloud),
    route("Novita AI", "https://api.novita.ai/v3/openai", &[Chat], "novita", Category::Cloud),
    route("Ollama Cloud", "https://ollama.com/v1", &[Chat], "ollama cloud", Category::Cloud),
    route("Requesty", "https://router.requesty.ai/v1", &[Chat, Messages], "router gateway", Category::Cloud),
    route("Scaleway", "https://api.scaleway.ai/v1", &[Chat], "generative apis eu", Category::Cloud),
    route("SiliconFlow", "https://api.siliconflow.com/v1", &[Chat], "siliconflow", Category::Cloud),
    route("Together AI", "https://api.together.xyz/v1", &[Chat], "together inference", Category::Cloud),
    route("Vercel AI Gateway", "https://ai-gateway.vercel.sh/v1", &[Chat], "vercel gateway", Category::Cloud),
    route("Venice AI", "https://api.venice.ai/api/v1", &[Chat], "venice private", Category::Cloud),
    route("xAI · Grok US", "https://us.api.x.ai/v1", &[Responses, Chat], "grok xai us", Category::Cloud),
    route("xAI · Grok EU", "https://eu-west-1.api.x.ai/v1", &[Responses, Chat], "grok xai eu", Category::Cloud),
    route("AWS Bedrock", "https://bedrock-runtime.{region}.amazonaws.com/openai/v1", &[Chat], "amazon aws claude", Category::Cloud),
    route("Google Vertex AI", VERTEX, &[Chat], "gcp gemini oauth vertex claude", Category::Cloud),
    route("Azure OpenAI", "https://{resource}.openai.azure.com/openai/v1", &[Responses, Chat], "microsoft ai foundry azure gpt", Category::Cloud),
    route("LM Studio", "http://127.0.0.1:1234/v1", &[Chat, Responses], "local локальный lmstudio", Category::Local),
    route("vLLM", "http://127.0.0.1:8000/v1", &[Chat, Responses], "local локальный serving", Category::Local),
    route("llama.cpp", "http://127.0.0.1:8080/v1", &[Chat], "llama-server llamacpp local локальный gguf", Category::Local),
    route("LiteLLM Proxy", "http://127.0.0.1:4000/v1", &[Chat, Responses, Messages], "local локальный proxy gateway", Category::Local),
];

fn short_protocol(protocol: Protocol) -> &'static str {
    match protocol {
        Chat => "Chat",
        Responses => "Responses",
        Messages => "Messages",
    }
}

fn host_display(base: &str) -> String {
    let trimmed = base
        .strip_prefix("https://")
        .or_else(|| base.strip_prefix("http://"))
        .unwrap_or(base);
    trimmed.split('/').next().unwrap_or(trimmed).to_owned()
}

/// Detects whether a search query looks like a direct endpoint URL
/// (`https://...`, `http://...`, `localhost:...`, `127.0.0.1:...`, `[::1]:...`,
/// or a domain with a path such as `my-proxy.local/v1`) and returns a normalized URL.
pub(in crate::native) fn detect_custom_url(query: &str) -> Option<String> {
    let trimmed = query.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    {
        let host = rest.split('/').next().unwrap_or("");
        return (!host.is_empty()).then(|| trimmed.to_owned());
    }
    if lower.starts_with("localhost:")
        || lower.starts_with("127.0.0.1:")
        || lower.starts_with("[::1]:")
    {
        return Some(format!("http://{trimmed}"));
    }
    if let Some((host_port, _path)) = trimmed.split_once('/') {
        let host = host_port
            .split_once(':')
            .map_or(host_port, |(host, _)| host);
        if host.contains('.')
            && !host.starts_with('.')
            && !host.ends_with('.')
            && !host.starts_with('-')
            && !host.ends_with('-')
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            && host.split('.').all(|part| !part.is_empty())
        {
            let scheme = if host == "127.0.0.1" { "http" } else { "https" };
            return Some(format!("{scheme}://{trimmed}"));
        }
    }
    None
}

#[cfg(test)]
fn looks_like_url(query: &str) -> bool {
    detect_custom_url(query).is_some()
}

pub(in crate::native) fn is_loopback_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|parsed| {
        matches!(
            parsed.host_str(),
            Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
        )
    })
}

impl Preset {
    pub(super) fn is_custom(&self) -> bool {
        self.base.is_empty()
    }

    pub(super) fn is_vertex(&self) -> bool {
        self.base == VERTEX
    }

    fn name(&self) -> &str {
        if self.base.is_empty() {
            tr!("Свой провайдер", "Custom provider")
        } else {
            self.name
        }
    }

    pub(super) fn keyless(&self) -> bool {
        self.base.starts_with("http://127.0.0.1:") && self.name != "LiteLLM Proxy"
    }

    fn entry(&self) -> ProviderEntry {
        let badge = if self.base == VERTEX {
            "OAuth"
        } else if self.keyless() {
            tr!("Локально", "Local")
        } else {
            short_protocol(self.protocols[0])
        };
        let protocols = self
            .protocols
            .iter()
            .map(|&p| short_protocol(p))
            .collect::<Vec<_>>()
            .join(", ");
        let protocol_terms = self
            .protocols
            .iter()
            .map(|p| p.label())
            .collect::<Vec<_>>()
            .join(" ");
        let aliases = if self.aliases.is_empty() {
            protocol_terms
        } else {
            format!("{} {protocol_terms}", self.aliases)
        };
        ProviderEntry {
            name: self.name().into(),
            badge: badge.into(),
            host: host_display(self.base),
            base_url: self.base.to_owned(),
            protocols,
            aliases,
            category: self.category,
            note: self.note(),
            keyless: self.keyless(),
        }
    }

    pub(super) fn note(&self) -> Option<&'static str> {
        match self.base {
            COMMAND_CODE => Some(tr!(
                "Для Claude выбери Anthropic Messages.",
                "Choose Anthropic Messages for Claude."
            )),
            VERTEX => Some(tr!(
                "Вставь OAuth-токен Google Cloud. Обновление токена вручную.",
                "Enter a Google Cloud OAuth token. Renew it manually."
            )),
            "https://bedrock-runtime.{region}.amazonaws.com/openai/v1" => Some(tr!(
                "Нужен API-ключ Bedrock. Введи ID модели вручную.",
                "Use a Bedrock API key and enter the model ID manually."
            )),
            "https://{resource}.openai.azure.com/openai/v1" => Some(tr!(
                "В качестве ID модели укажи имя развёртывания.",
                "Use the deployment name as the model ID."
            )),
            _ => None,
        }
    }

    fn url_for<'a>(&self, base: &'a str, protocol: Protocol) -> &'a str {
        match (self.base, protocol) {
            ("https://api.deepseek.com/v1", Messages) => "https://api.deepseek.com/anthropic/v1",
            ("https://api.moonshot.ai/v1", Messages) => "https://api.moonshot.ai/anthropic/v1",
            ("https://api.minimax.io/anthropic/v1", Chat) => "https://api.minimax.io/v1",
            ("https://ark.ap-southeast.bytepluses.com/api/coding/v3", Messages) => {
                "https://ark.ap-southeast.bytepluses.com/api/coding/v1"
            }
            _ => base,
        }
    }

    // Only switch between documented routes when the address is still
    // the one we supplied. A manually edited address always stays manual.
    pub(super) fn cycle(
        &self,
        base: &str,
        current: &str,
        protocol: Protocol,
        back: bool,
    ) -> (Protocol, String) {
        if current == self.url_for(base, protocol)
            && let Some(i) = self.protocols.iter().position(|&p| p == protocol)
        {
            let count = self.protocols.len();
            let next = self.protocols[(i + if back { count - 1 } else { 1 }) % count];
            return (next, self.url_for(base, next).into());
        }
        (protocol.next(back), current.to_owned())
    }
}

fn deployment_url(input: &str) -> Result<String> {
    let url = endpoint(input.trim())?;
    Ok(if url.ends_with("/v1") {
        url
    } else {
        format!("{url}/v1")
    })
}

fn valid_part(part: &str) -> bool {
    (1..=63).contains(&part.len())
        && !part.starts_with('-')
        && !part.ends_with('-')
        && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

fn resolve(base: &str, screen: &mut Screen) -> Result<Option<String>> {
    if base == MODAL {
        loop {
            let Some(url) = screen.ask_text(
                tr!("Modal · URL развёртывания", "Modal · Deployment URL"),
                false,
            )?
            else {
                return Ok(None);
            };
            match deployment_url(&url) {
                Ok(url) => return Ok(Some(url)),
                Err(error) => screen.report("Modal", &error.to_string())?,
            }
        }
    }
    let mut url = base.to_owned();
    for (token, label) in [
        ("{region}", tr!("Регион", "Region")),
        (
            "{project}",
            tr!("ID проекта Google Cloud", "Google Cloud project ID"),
        ),
        ("{account}", "Cloudflare Account ID"),
        ("{model}", "Baseten Model ID"),
        (
            "{resource}",
            tr!("Имя ресурса Azure", "Azure resource name"),
        ),
    ] {
        if !url.contains(token) {
            continue;
        }
        loop {
            let Some(value) = screen.ask_text(label, false)? else {
                return Ok(None);
            };
            let value = value.trim();
            if valid_part(value) {
                if base == VERTEX && token == "{region}" && value == "global" {
                    url = url.replace("{region}-aiplatform.", "aiplatform.");
                }
                url = url.replace(token, value);
                break;
            }
            screen.report(
                label,
                tr!(
                    "Введи идентификатор из латинских букв, цифр и дефисов.",
                    "Use an identifier with letters, digits and hyphens."
                ),
            )?;
        }
    }
    Ok(Some(url))
}

fn custom_draft(
    id: u32,
    prefill_name: Option<String>,
    prefill_url: Option<String>,
) -> (Connection, bool) {
    let url = prefill_url.unwrap_or_default();
    let keyless = is_loopback_url(&url);
    let name = prefill_name
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| CUSTOM_PRESET.name().into());
    (
        Connection {
            id,
            name,
            url,
            protocol: CUSTOM_PRESET.protocols[0],
            key: String::new(),
        },
        keyless,
    )
}

pub(super) fn connect_custom(
    screen: &mut Screen,
    id: u32,
    onboarding: bool,
) -> Result<Option<Connection>> {
    let (draft, keyless) = custom_draft(id, None, None);
    screen.setup_connection(&draft, &CUSTOM_PRESET, keyless, onboarding)
}

pub(super) fn connect(
    screen: &mut Screen,
    id: u32,
    onboarding: bool,
) -> Result<Option<Connection>> {
    let entries: Vec<_> = PRESETS.iter().map(Preset::entry).collect();
    let title = if onboarding {
        tr!(
            "1/3 · Первый запуск · Провайдер",
            "1/3 · First launch · Provider"
        )
    } else {
        tr!("Встроенные провайдеры", "Built-in providers")
    };
    let Some(pick) = screen.provider_picker(title, &entries, onboarding)? else {
        return Ok(None);
    };
    match pick {
        ProviderPick::Skip => Ok(None),
        ProviderPick::Custom {
            prefill_name,
            prefill_url,
        } => {
            let (draft, keyless) = custom_draft(id, prefill_name, prefill_url);
            screen.setup_connection(&draft, &CUSTOM_PRESET, keyless, onboarding)
        }
        ProviderPick::Preset(index) => {
            let Some(preset) = PRESETS.get(index) else {
                return Ok(None);
            };
            let Some(url) = resolve(preset.base, screen)? else {
                return Ok(None);
            };
            let draft = Connection {
                id,
                name: preset.name().into(),
                url,
                protocol: preset.protocols[0],
                key: String::new(),
            };
            screen.setup_connection(&draft, preset, preset.keyless(), onboarding)
        }
    }
}

pub(super) fn catalog_base(base: &str) -> &str {
    match base {
        CONSOLE => "https://opencode.ai/inference/v1",
        "https://api.deepseek.com/anthropic/v1" => "https://api.deepseek.com/v1",
        "https://api.moonshot.ai/anthropic/v1" => "https://api.moonshot.ai/v1",
        _ => base,
    }
}

pub(super) fn messages_bearer(base: &str) -> bool {
    PRESETS.iter().any(|entry| {
        entry.base.starts_with("https://")
            && entry.name != "Anthropic"
            && entry.protocols.contains(&Messages)
            && entry.url_for(entry.base, Messages) == base
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn preset(name: &str) -> &'static Preset {
        PRESETS.iter().find(|p| p.name == name).unwrap()
    }

    #[test]
    fn catalog_has_unique_names_and_safe_routes() -> Result<()> {
        let mut names = HashSet::new();
        assert!(CUSTOM_PRESET.base.is_empty());
        assert!(!CUSTOM_PRESET.protocols.is_empty());
        for p in PRESETS {
            assert!(!p.name.is_empty());
            assert!(!p.base.is_empty());
            assert!(names.insert(p.name()));
            assert!(!p.protocols.is_empty());
            if p.base == MODAL {
                continue;
            }
            let mut url = p.base.to_owned();
            for parameter in [
                "{resource}",
                "{region}",
                "{account}",
                "{project}",
                "{model}",
            ] {
                url = url.replace(parameter, "example");
            }
            assert!(!url.contains(['{', '}']));
            for &protocol in p.protocols {
                let route = p.url_for(&url, protocol);
                assert_eq!(endpoint(route)?, route);
                let catalog = url::Url::parse(catalog_base(route))?;
                assert_eq!(url::Url::parse(route)?.origin(), catalog.origin());
                if p.keyless() {
                    assert_eq!(catalog.host_str(), Some("127.0.0.1"));
                }
            }
        }
        assert!(preset("Ollama").keyless());
        assert!(!preset("Ollama Cloud").keyless());
        assert!(!preset("LiteLLM Proxy").keyless());
        Ok(())
    }

    #[test]
    fn categories_cover_popular_local_and_cloud_presets() {
        assert_eq!(preset("OpenAI").category, Category::Popular);
        assert_eq!(preset("Anthropic").category, Category::Popular);
        assert_eq!(preset("DeepSeek").category, Category::Popular);
        assert_eq!(preset("OpenRouter").category, Category::Popular);
        assert_eq!(preset("Ollama").category, Category::Local);
        assert_eq!(preset("LM Studio").category, Category::Local);
        assert_eq!(preset("vLLM").category, Category::Local);
        assert_eq!(preset("llama.cpp").category, Category::Local);
        assert_eq!(preset("LiteLLM Proxy").category, Category::Local);
        assert_eq!(preset("AWS Bedrock").category, Category::Cloud);
        assert_eq!(preset("Azure OpenAI").category, Category::Cloud);
        assert_eq!(preset("Google Vertex AI").category, Category::Cloud);

        for cat in [Category::Popular, Category::Local, Category::Cloud] {
            assert!(PRESETS.iter().any(|p| p.category == cat));
        }
    }

    #[test]
    fn custom_url_detection_and_prefill_work_for_urls_and_loopback() {
        assert_eq!(
            detect_custom_url("https://my-proxy.local/v1").as_deref(),
            Some("https://my-proxy.local/v1")
        );
        assert_eq!(
            detect_custom_url("http://127.0.0.1:11434/v1").as_deref(),
            Some("http://127.0.0.1:11434/v1")
        );
        assert_eq!(
            detect_custom_url("localhost:8080/v1").as_deref(),
            Some("http://localhost:8080/v1")
        );
        assert_eq!(
            detect_custom_url("127.0.0.1:1234/v1").as_deref(),
            Some("http://127.0.0.1:1234/v1")
        );
        assert_eq!(
            detect_custom_url("api.example.org/openai/v1").as_deref(),
            Some("https://api.example.org/openai/v1")
        );
        for non_url in [
            "",
            "deepseek",
            "api.deepseek.com",
            "gpt/claude",
            "a b/v1",
            "https://",
        ] {
            assert!(!looks_like_url(non_url), "should not detect {non_url:?}");
        }

        let (local_draft, local_keyless) =
            custom_draft(7, None, detect_custom_url("127.0.0.1:8080/v1"));
        assert!(local_keyless);
        assert_eq!(local_draft.url, "http://127.0.0.1:8080/v1");

        let (localhost_draft, localhost_keyless) =
            custom_draft(8, None, detect_custom_url("localhost:11434/v1"));
        assert!(localhost_keyless);
        assert_eq!(localhost_draft.url, "http://localhost:11434/v1");

        let (remote_draft, remote_keyless) = custom_draft(
            9,
            Some("MyInternalLLM".into()),
            detect_custom_url("https://llm.corp.example/v1"),
        );
        assert!(!remote_keyless);
        assert_eq!(remote_draft.name, "MyInternalLLM");
        assert_eq!(remote_draft.url, "https://llm.corp.example/v1");
    }

    #[test]
    fn cloud_parameters_and_deployment_urls_cannot_inject_credentials() -> Result<()> {
        for input in [
            "", "a.b", "a/b", "-x", "x-", "a?b", "x@host", "%2F", "../path",
        ] {
            assert!(!valid_part(input));
        }
        assert!(valid_part("eu-west-1"));
        for url in ["https://example.com", "https://example.com/v1/"] {
            assert_eq!(deployment_url(url)?, "https://example.com/v1");
        }
        assert!(deployment_url("https://user@example.com").is_err());
        assert!(deployment_url("http://example.com").is_err());
        Ok(())
    }

    #[test]
    fn protocol_changes_only_adjust_unmodified_addresses() {
        let p = preset("DeepSeek");
        let (protocol, url) = p.cycle(p.base, p.base, Chat, true);
        assert_eq!(protocol, Messages);
        assert_eq!(url, "https://api.deepseek.com/anthropic/v1");
        assert_eq!(catalog_base(&url), p.base);
        assert_eq!(
            p.cycle(p.base, &url, protocol, false),
            (Chat, p.base.into())
        );
        let custom = "https://example.com/v1";
        assert_eq!(p.cycle(p.base, custom, Chat, true).1, custom);
        assert_eq!(catalog_base(CONSOLE), "https://opencode.ai/inference/v1");
    }

    #[test]
    fn gateway_auth_and_session_header_are_scoped_to_the_exact_route() -> Result<()> {
        for base in [
            COMMAND_CODE,
            "https://api.anthropic.com/v1",
            "https://api.commandcode.ai.example.com/provider/v1",
        ] {
            let conn = Connection {
                id: 1,
                name: "Fixture".into(),
                url: base.into(),
                protocol: Messages,
                key: "test-key".into(),
            };
            let req = conn.authorize_chat(ureq::post(base), Some(42))?;
            assert_eq!(req.header("anthropic-version"), Some("2023-06-01"));
            if base == COMMAND_CODE {
                assert_eq!(
                    req.header("CommandCode-Session-Id"),
                    Some("0000000000000000000000000000002a")
                );
                assert_eq!(req.header("Authorization"), Some("Bearer test-key"));
                assert!(req.header("x-api-key").is_none());
                assert!(
                    conn.authorize(ureq::get(base))
                        .header("CommandCode-Session-Id")
                        .is_none()
                );
            } else {
                assert_eq!(req.header("x-api-key"), Some("test-key"));
                assert!(req.header("Authorization").is_none());
                assert!(req.header("CommandCode-Session-Id").is_none());
            }
        }
        Ok(())
    }
}

//! Built-in routes. A selection creates an empty, editable connection, never
//! a saved account. Project files cannot change the destination of a preset.
use super::{
    endpoint,
    models::{Connection, Protocol},
    ui::Screen,
};
use Protocol::{AnthropicMessages as Messages, ChatCompletions as Chat, Responses};
use anyhow::Result;

pub(super) struct Preset {
    name: &'static str,
    base: &'static str,
    protocols: &'static [Protocol],
    aliases: &'static str,
}

const fn route(
    name: &'static str,
    base: &'static str,
    protocols: &'static [Protocol],
    aliases: &'static str,
) -> Preset {
    Preset {
        name,
        base,
        protocols,
        aliases,
    }
}

const CONSOLE: &str = "https://opencode.ai/inference/openai/v1";
pub(super) const COMMAND_CODE: &str = "https://api.commandcode.ai/provider/v1";
const MODAL: &str = "{deployment}";
const VERTEX: &str = "https://{region}-aiplatform.googleapis.com/v1/projects/{project}/locations/{region}/endpoints/openapi";

// The first protocol is the default. Keep the third entry (manual setup)
// accessible by keyboard even on terminals with a short list.
#[rustfmt::skip]
const PRESETS: &[Preset] = &[
    route("OpenAI", "https://api.openai.com/v1", &[Responses, Chat], "gpt codex"),
    route("Anthropic", "https://api.anthropic.com/v1", &[Messages], "claude"),
    route("", "", &[Chat, Responses, Messages], "custom manual compatible свой вручную"),
    route("Ollama", "http://127.0.0.1:11434/v1", &[Chat, Responses], "local локальный"),
    route("CommandCode", COMMAND_CODE, &[Chat, Responses, Messages], "command code cmd"),
    route("DeepSeek", "https://api.deepseek.com/v1", &[Chat, Responses, Messages], ""),
    route("Google Gemini · AI Studio", "https://generativelanguage.googleapis.com/v1beta/openai", &[Chat], ""),
    route("OpenRouter", "https://openrouter.ai/api/v1", &[Chat, Responses, Messages], ""),
    route("OpenCode Console", CONSOLE, &[Chat, Responses], "zen"),
    route("OpenCode Zen", "https://opencode.ai/zen/v1", &[Chat, Responses, Messages], "legacy"),
    route("OpenCode Go", "https://opencode.ai/zen/go/v1", &[Chat, Messages], "subscription"),
    route("xAI · Grok", "https://api.x.ai/v1", &[Responses, Chat], ""),
    route("Mistral", "https://api.mistral.ai/v1", &[Chat], "la plateforme"),
    route("Moonshot AI · Kimi", "https://api.moonshot.ai/v1", &[Chat, Messages], ""),
    route("Z.AI · GLM", "https://api.z.ai/api/paas/v4", &[Chat], "zhipu zai"),
    route("MiniMax", "https://api.minimax.io/anthropic/v1", &[Messages, Chat], ""),
    route("Alibaba Cloud · Qwen", "https://dashscope-intl.aliyuncs.com/compatible-mode/v1", &[Chat], "dashscope model studio"),
    route("BytePlus · Coding Plan", "https://ark.ap-southeast.bytepluses.com/api/coding/v3", &[Chat, Messages], "bytedance volcengine ark doubao"),
    route("Cohere", "https://api.cohere.ai/compatibility/v1", &[Chat], ""),
    route("Perplexity", "https://api.perplexity.ai", &[Chat], "sonar"),
    route("AiHubMix", "https://aihubmix.com/v1", &[Chat, Messages, Responses], ""),
    route("Baseten", "https://inference.baseten.co/v1", &[Chat, Responses, Messages], ""),
    route("Baseten Dedicated", "https://model-{model}.api.baseten.co/environments/production/sync/v1", &[Chat], ""),
    route("Cerebras", "https://api.cerebras.ai/v1", &[Chat], ""),
    route("Chutes AI", "https://llm.chutes.ai/v1", &[Chat], ""),
    route("Chutes AI · Messages", "https://claude.chutes.ai/v1", &[Messages], "anthropic proxy"),
    route("Cloudflare Workers AI", "https://api.cloudflare.com/client/v4/accounts/{account}/ai/v1", &[Chat], ""),
    route("DeepInfra", "https://api.deepinfra.com/v1/openai", &[Chat], ""),
    route("Fireworks AI", "https://api.fireworks.ai/inference/v1", &[Chat, Messages], ""),
    route("Groq", "https://api.groq.com/openai/v1", &[Chat], ""),
    route("Hugging Face", "https://router.huggingface.co/v1", &[Chat], "hf inference providers"),
    route("Hyperbolic", "https://api.hyperbolic.xyz/v1", &[Chat], ""),
    route("Inference.net", "https://api.inference.net/v1", &[Chat, Messages], ""),
    route("Inference.net · US", "https://us.api.inference.net/v1", &[Chat, Messages], ""),
    route("Melious", "https://api.melious.ai/v1", &[Chat], ""),
    route("Modal", MODAL, &[Chat], "model apis"),
    route("Novita AI", "https://api.novita.ai/v3/openai", &[Chat], ""),
    route("Ollama Cloud", "https://ollama.com/v1", &[Chat], ""),
    route("Requesty", "https://router.requesty.ai/v1", &[Chat, Messages], ""),
    route("Scaleway", "https://api.scaleway.ai/v1", &[Chat], "generative apis"),
    route("SiliconFlow", "https://api.siliconflow.com/v1", &[Chat], ""),
    route("Together AI", "https://api.together.xyz/v1", &[Chat], ""),
    route("Vercel AI Gateway", "https://ai-gateway.vercel.sh/v1", &[Chat], ""),
    route("Venice AI", "https://api.venice.ai/api/v1", &[Chat], ""),
    route("xAI · Grok US", "https://us.api.x.ai/v1", &[Responses, Chat], ""),
    route("xAI · Grok EU", "https://eu-west-1.api.x.ai/v1", &[Responses, Chat], ""),
    route("AWS Bedrock", "https://bedrock-runtime.{region}.amazonaws.com/openai/v1", &[Chat], "amazon"),
    route("Google Vertex AI", VERTEX, &[Chat], "gcp gemini oauth"),
    route("Azure OpenAI", "https://{resource}.openai.azure.com/openai/v1", &[Responses, Chat], "microsoft ai foundry"),
    route("LM Studio", "http://127.0.0.1:1234/v1", &[Chat, Responses], "local локальный"),
    route("vLLM", "http://127.0.0.1:8000/v1", &[Chat, Responses], "local локальный"),
    route("llama.cpp", "http://127.0.0.1:8080/v1", &[Chat], "llama-server local локальный"),
    route("LiteLLM Proxy", "http://127.0.0.1:4000/v1", &[Chat, Responses, Messages], "local локальный"),
];

impl Preset {
    fn name(&self) -> &str {
        if self.base.is_empty() {
            tr!("Свой провайдер", "Custom provider")
        } else {
            self.name
        }
    }

    fn keyless(&self) -> bool {
        self.base.starts_with("http://127.0.0.1:") && self.name != "LiteLLM Proxy"
    }

    fn row(&self) -> (String, String) {
        let detail = if self.base.is_empty() {
            tr!("ввести адрес вручную", "enter a URL")
        } else if self.keyless() {
            tr!("локально · без ключа", "local · no key")
        } else if self.base == VERTEX {
            "OAuth token"
        } else {
            match self.protocols[0] {
                Chat => "Chat",
                Responses => "Responses",
                Messages => "Messages",
            }
        };
        let label = format!("{} · {detail}", self.name());
        let search = format!(
            "{} {} {}",
            self.aliases,
            self.base,
            self.protocols
                .iter()
                .map(|p| p.label())
                .collect::<Vec<_>>()
                .join(" ")
        );
        (label, search)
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

pub(super) fn connect(
    screen: &mut Screen,
    id: u32,
    onboarding: bool,
) -> Result<Option<Connection>> {
    let mut rows: Vec<_> = PRESETS.iter().map(Preset::row).collect();
    if onboarding {
        rows.push((
            tr!("Пропустить настройку", "Skip setup").into(),
            String::new(),
        ));
    }
    let title = if onboarding {
        tr!(
            "1/3 · Первый запуск · Провайдер",
            "1/3 · First launch · Provider"
        )
    } else {
        tr!("Встроенные провайдеры", "Built-in providers")
    };
    let Some(index) = screen.provider_picker(title, &rows)? else {
        return Ok(None);
    };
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
        for p in PRESETS {
            assert!(names.insert(p.name()));
            assert!(!p.protocols.is_empty());
            if p.base.is_empty() || p.base == MODAL {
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

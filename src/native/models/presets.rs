//! Local fallbacks for exact model IDs. Never infer a limit from a family substring.
use super::{ModelSettings, Reasoning, ReasoningApi, ReasoningLevel};

struct Preset {
    context: u32,
    output: u32,
    effort: Option<&'static [Reasoning]>,
}

fn lookup(id: &str) -> Option<Preset> {
    use Reasoning::{High, Low, Max, Medium, Off, Xhigh};
    let id = id.trim().rsplit('/').next()?.to_ascii_lowercase();
    let (context, output, effort): (_, _, Option<&'static [Reasoning]>) = match id.as_str() {
        // DeepSeek family
        "deepseek-v4.1-flash-1214" | "deepseek-v4-1-flash-1214" => {
            (1_048_576, 1_048_576, Some(&[Off, Low, High, Xhigh, Max]))
        }
        "deepseek-v4.1-flash"
        | "deepseek-v4-1-flash"
        | "deepseek-v4.1-flash-fast"
        | "deepseek-v4-1-flash-fast" => (1_000_000, 65_536, Some(&[Off, Low, High, Xhigh, Max])),
        "deepseek-chat" | "deepseek-v3" | "deepseek-v3.1" | "deepseek-v3.2" => {
            (128_000, 8_192, None)
        }
        "deepseek-reasoner" | "deepseek-r1" => (128_000, 65_536, None),
        // OpenAI family
        "gpt-4o" | "gpt-4o-mini" => (128_000, 16_384, Some(&[])),
        "gpt-4.1" | "gpt-4.1-mini" | "gpt-4.1-nano" => (1_047_576, 32_768, Some(&[])),
        "gpt-5" | "gpt-5-mini" | "gpt-5-nano" | "gpt-5.1" | "gpt-5.2" | "gpt-5.3-codex"
        | "gpt-5.4" => (400_000, 128_000, Some(&[Low, Medium, High])),
        "o3" | "o3-mini" | "o4-mini" => (200_000, 100_000, Some(&[Low, Medium, High])),
        // Anthropic Claude family
        "claude-sonnet-4" | "claude-opus-4" | "claude-sonnet-4-5" | "claude-haiku-4-5"
        | "claude-opus-4-5" => (200_000, 64_000, None),
        "claude-opus-4-6" | "claude-sonnet-4-6" | "claude-opus-4-7" | "claude-opus-4-8"
        | "claude-opus-5-5" | "claude-sonnet-5-5" | "claude-haiku-5-5" => {
            (1_000_000, 128_000, None)
        }
        // Google Gemini family
        "gemini-2.5-flash"
        | "gemini-2.5-flash-lite"
        | "gemini-2.5-pro"
        | "gemini-3-flash-preview"
        | "gemini-3-pro-preview" => (1_048_576, 65_536, None),
        // Kimi / GLM / Qwen / Grok
        "kimi-k2" | "kimi-k2.5" | "kimi-k2-thinking" => (256_000, 32_768, None),
        "glm-4.7" | "glm-5" => (200_000, 16_384, None),
        "qwen3-coder-plus" | "qwen3-coder" => (1_000_000, 65_536, None),
        "grok-3" | "grok-3-mini" => (131_072, 16_384, None),
        "grok-4" => (256_000, 32_768, None),
        _ => return None,
    };
    Some(Preset {
        context,
        output,
        effort,
    })
}

impl ModelSettings {
    /// Apply only after catalog and per-model metadata have been considered.
    pub(in crate::native) fn fill_from_preset(&mut self) {
        let Some(preset) = lookup(&self.model) else {
            return;
        };
        if self.context == 0 {
            self.context = preset.context;
        }
        if self.input == 0 {
            self.input = self.context;
        }
        if self.output == 0 {
            self.output = preset.output.min(self.context);
        }
        self.vision.get_or_insert(true);
        if self.reasoning_levels.is_none()
            && matches!(
                self.reasoning_api,
                ReasoningApi::Auto | ReasoningApi::Effort
            )
            && let Some(levels) = preset.effort
            && (self.reasoning == Reasoning::ProviderDefault || levels.contains(&self.reasoning))
        {
            self.reasoning_levels = Some(
                levels
                    .iter()
                    .map(|&level| ReasoningLevel {
                        level,
                        wire: Some(
                            if level == Reasoning::Off {
                                "none"
                            } else {
                                level.identifier()
                            }
                            .to_owned(),
                        ),
                    })
                    .collect(),
            );
        }
    }
}

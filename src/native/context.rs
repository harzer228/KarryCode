//! Display-only accounting. Never mutate the provider payload or limit decisions.
use super::{
    Message, Provider, RequestPlan,
    events::OpKey,
    provider::{
        request::{IMAGE_ESTIMATED_BYTES, estimated_json_bytes},
        stream::Usage,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Breakdown {
    pub system: u32,
    pub tools: u32,
    pub history: u32,
    pub attachments: u32,
    pub overhead: u32,
    pub partial: bool,
    // Only compare a previous round with an equivalent request configuration.
    // The fingerprint stays in this process and contains no prompt text.
    pub scope: u64,
}

impl Breakdown {
    pub fn from_plan(plan: &RequestPlan, provider: &Provider, history: &[Message]) -> Self {
        let body = &plan.body;
        let messages = body
            .get("input")
            .or_else(|| body.get("messages"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut items = messages;
        let system = body
            .get("instructions")
            .or_else(|| body.get("system"))
            .or_else(|| {
                let (first, rest) = messages.split_first()?;
                if first["role"] != "system" {
                    return None;
                }
                items = rest;
                first.get("content")
            });
        let tools = body.get("tools");
        let mut key = DefaultHasher::new();
        provider.connection.id.hash(&mut key);
        provider.model.hash(&mut key);
        plan.suffix.hash(&mut key);
        provider.chat_only.hash(&mut key);
        // Hash the stable part of the system prompt before the per-minute local timestamp
        // (and ephemeral plugin context appended only during live turns), plus project directory.
        if let Some(sys_str) = system.and_then(Value::as_str) {
            let stable = sys_str
                .split_once("\nCurrent local time:")
                .or_else(|| sys_str.split_once("\nCurrent session event:"))
                .map_or(sys_str, |(head, _)| head);
            stable.hash(&mut key);
            if let Some(dir_line) = sys_str
                .lines()
                .find(|line| line.starts_with("Project directory:"))
            {
                dir_line.hash(&mut key);
            }
        } else {
            system.hash(&mut key);
        }
        let mut files = 0usize;
        let mut partial = false;
        for m in history.iter().filter(|m| m.role == "user") {
            if let Some(size) = m.attachment_bytes {
                files = files.saturating_add(size);
            } else if m.display.is_some() {
                partial = true;
            }
        }
        let mut messages_size = 0usize;
        for item in items {
            messages_size = messages_size.saturating_add(estimated_json_bytes(item));
            if let Some(blocks) = item["content"].as_array() {
                for block in blocks {
                    if matches!(
                        block["type"].as_str(),
                        Some("image" | "input_image" | "image_url")
                    ) {
                        files = files.saturating_add(IMAGE_ESTIMATED_BYTES);
                        partial = true;
                    }
                }
            }
        }
        let mut available = plan.input_tokens;
        let mut allocate = |bytes: usize| {
            let n = u32::try_from(bytes / 4).unwrap_or(u32::MAX).min(available);
            available -= n;
            n
        };
        let files = files.min(messages_size);
        Self {
            system: allocate(system.map_or(0, estimated_json_bytes)),
            tools: allocate(tools.map_or(0, estimated_json_bytes)),
            attachments: allocate(files),
            history: allocate(messages_size - files),
            overhead: available,
            scope: key.finish(),
            partial,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Measurement {
    pub input: u32,
    pub output: u32,
    pub input_estimated: bool,
    pub output_estimated: bool,
    pub read: Option<u32>,
    pub write: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u32>,
    pub seconds: f32,
    #[serde(skip)]
    pub scope: Option<u64>,
    #[serde(skip)]
    pub replayed_reasoning: bool,
    #[serde(skip)]
    pub has_ephemeral_images: bool,
}

impl Measurement {
    pub fn new(usage: &Usage, input: u32, output: u32, seconds: f32) -> Self {
        Self {
            input: usage.input.unwrap_or(input),
            output: usage.output.unwrap_or(output),
            input_estimated: usage.input.is_none(),
            output_estimated: usage.output.is_none(),
            read: usage.cached,
            write: usage.cache_write,
            reasoning: usage.reasoning,
            seconds,
            scope: None,
            replayed_reasoning: false,
            has_ephemeral_images: false,
        }
    }

    pub fn with_replayed_reasoning(mut self, replayed: bool) -> Self {
        self.replayed_reasoning = replayed;
        self
    }

    /// Whether this measurement is authoritative for the live context bar
    /// (real provider-reported input tokens and no ephemeral per-turn screenshots).
    pub fn is_usable_context(self) -> bool {
        !self.input_estimated && !self.has_ephemeral_images
    }

    pub fn context(self) -> u32 {
        let non_replayed = if self.replayed_reasoning {
            0
        } else {
            self.reasoning.unwrap_or(0)
        };
        self.input
            .saturating_add(self.output.saturating_sub(non_replayed))
    }

    pub fn hit_rate(self) -> Option<f64> {
        let read = self.read?;
        if self.input_estimated
            || self.input == 0
            || u64::from(read) + u64::from(self.write.unwrap_or_default()) > u64::from(self.input)
        {
            return None;
        }
        Some(f64::from(read) * 100.0 / f64::from(self.input))
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) enum LastRequest {
    #[default]
    Empty,
    Pending(OpKey),
    Finished(Measurement),
    Unavailable,
}

impl LastRequest {
    pub fn complete(&mut self, key: OpKey, mut m: Measurement, scope: Option<u64>) -> bool {
        if !matches!(self, Self::Pending(k) if *k == key) {
            return false;
        }
        m.scope = scope;
        *self = Self::Finished(m);
        true
    }

    pub fn measured(&self) -> Option<Measurement> {
        match self {
            Self::Finished(m) => Some(*m),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn context_status_late_or_duplicate_attempt_is_ignored() {
        let first = OpKey::default();
        let next = OpKey { op: 2, ..first };
        let mut state = LastRequest::Pending(next);
        let m = Measurement {
            input: 1200,
            read: Some(800),
            write: Some(100),
            ..Default::default()
        };
        assert!(!state.complete(first, m, None));
        assert!(state.complete(next, m, Some(12)));
        assert!(!state.complete(next, Measurement::default(), None));
        assert_eq!(
            format!("{:.1}", state.measured().unwrap().hit_rate().unwrap()),
            "66.7"
        );
        assert!(Measurement { input: 0, ..m }.hit_rate().is_none());
        assert!(Measurement { input: 850, ..m }.hit_rate().is_none());
        assert!(
            Measurement {
                input_estimated: true,
                ..m
            }
            .hit_rate()
            .is_none()
        );
        assert!(Measurement { read: None, ..m }.hit_rate().is_none());
        assert_eq!(Measurement { read: Some(0), ..m }.hit_rate(), Some(0.0));
    }

    #[test]
    fn scope_ignores_minute_ticks_and_plugin_tools_and_vision_avoids_base64_inflation() {
        let mut provider = crate::native::provider_tests::provider("vision-model", "", 16_000);
        provider.vision = true;
        let history = vec![Message {
            role: "user".into(),
            content: "Look at this screenshot".into(),
            user_parts: vec![
                crate::native::draft::PreparedPart::Text("Look at this screenshot".into()),
                crate::native::draft::PreparedPart::Image {
                    visual: crate::native::provider::Visual {
                        mime: "image/png".into(),
                        // ~400 KiB raw base64 payload would be ~100k tokens if counted naively!
                        data: "A".repeat(400 * 1024),
                    },
                    label: "[Image]".into(),
                    input_bytes: 300 * 1024,
                },
            ],
            ..Default::default()
        }];
        let extra_t1 = "Current local time: 2026-12-27 12:00 (Sunday, UTC+03:00).\nCurrent session event: mode=code, turn=1, branch=main, active_task=none.\nProject directory: /repo";
        let extra_t2 = "Current local time: 2026-12-27 12:05 (Sunday, UTC+03:00).\nCurrent session event: mode=code, turn=1, branch=main, active_task=none.\nProject directory: /repo\n\n[OpenCode plugin extra context]";
        let plan_t1 = crate::native::prepare_work_request_with_extensions(
            &provider,
            &history,
            crate::native::RequestMode::default(),
            extra_t1,
            &crate::native::WireCalls::new(),
            &[],
        )
        .expect("400 KiB base64 image must not trigger false InputLimitExceeded on 16k model");
        let plan_t2 = crate::native::prepare_work_request_with_extensions(
            &provider,
            &history,
            crate::native::RequestMode::default(),
            extra_t2,
            &crate::native::WireCalls::new(),
            &[],
        )
        .expect("second plan succeeds");
        let no_img_history = vec![Message {
            role: "user".into(),
            content: "Look at this screenshot".into(),
            ..Default::default()
        }];
        let plan_no_img = crate::native::prepare_work_request_with_extensions(
            &provider,
            &no_img_history,
            crate::native::RequestMode::default(),
            extra_t1,
            &crate::native::WireCalls::new(),
            &[],
        )
        .expect("baseline text-only plan succeeds");
        // Vision image should add ~1024 tokens, NOT ~100k tokens from raw base64.
        let image_delta = plan_t1
            .input_tokens
            .saturating_sub(plan_no_img.input_tokens);
        assert!(
            (950..=1_150).contains(&image_delta),
            "unexpected vision token delta: {image_delta} (with_img={}, no_img={})",
            plan_t1.input_tokens,
            plan_no_img.input_tokens
        );
        let b1 = Breakdown::from_plan(&plan_t1, &provider, &history);
        let b2 = Breakdown::from_plan(&plan_t2, &provider, &history);
        assert_eq!(
            b1.scope, b2.scope,
            "minute tick & plugin context must not break scope"
        );
        assert!(
            b1.attachments >= 1000 && b1.attachments <= 1200,
            "attachments={}",
            b1.attachments
        );

        // Non-replayed reasoning tokens are subtracted from next-turn context size.
        let mut usage = Usage::default();
        usage.input = Some(10_000);
        usage.output = Some(4_500);
        usage.reasoning = Some(3_800);
        let non_replayed = Measurement::new(&usage, 9_000, 4_500, 2.0);
        assert_eq!(non_replayed.context(), 10_700);
        assert!(non_replayed.is_usable_context());

        let replayed = non_replayed.with_replayed_reasoning(true);
        assert_eq!(replayed.context(), 14_500);

        let est = Measurement::new(&Usage::default(), 9_000, 500, 1.0);
        assert!(!est.is_usable_context());

        let mut ephemeral = non_replayed;
        ephemeral.has_ephemeral_images = true;
        assert!(!ephemeral.is_usable_context());
    }
}

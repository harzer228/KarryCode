//! Display-only accounting. Never mutate the provider payload or limit decisions.
use super::{Message, Provider, RequestPlan, events::OpKey, provider::stream::Usage};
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
        system.hash(&mut key);
        tools.hash(&mut key);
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
            messages_size = messages_size.saturating_add(json_size(item));
            if let Some(blocks) = item["content"].as_array() {
                for block in blocks {
                    if matches!(
                        block["type"].as_str(),
                        Some("image" | "input_image" | "image_url")
                    ) {
                        files = files.saturating_add(json_size(block));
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
            system: allocate(system.map_or(0, json_size)),
            tools: allocate(tools.map_or(0, json_size)),
            attachments: allocate(files),
            history: allocate(messages_size - files),
            overhead: available,
            scope: key.finish(),
            partial,
        }
    }
}

// Count escaped JSON bytes without allocating a second copy of large images.
fn json_size(value: &Value) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value).expect("a JSON value can be serialized");
    counter.0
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
    pub seconds: f32,
    #[serde(skip)]
    pub scope: Option<u64>,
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
            seconds,
            scope: None,
        }
    }

    pub fn context(self) -> u32 {
        self.input.saturating_add(self.output)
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
}

//! Cached exact-ID metadata fallback from https://models.dev/api.json.
//! Never guesses by family substring; disabled automatically in unit tests
//! and when `KARRYCODE_NO_MODELS_DEV=1` is set.

use super::{MAX_MODEL_TOKENS, ModelSettings};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MODELS_DEV_URL: &str = "https://models.dev/api.json";
const CACHE_TTL_SECS: u64 = 24 * 60 * 60;
const FAILURE_BACKOFF_SECS: u64 = 5 * 60;
const MAX_REGISTRY_BYTES: u64 = 12 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RegistryEntry {
    pub(super) context: u32,
    pub(super) input: u32,
    pub(super) output: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reasoning: Option<bool>,
}

#[derive(Serialize, Deserialize)]
struct DiskCache {
    version: u8,
    fetched_at: u64,
    models: BTreeMap<String, RegistryEntry>,
}

enum MemCache {
    Loaded {
        fetched_at: u64,
        models: Arc<BTreeMap<String, RegistryEntry>>,
    },
    Failed {
        at: Instant,
    },
}

static MEMORY: OnceLock<Mutex<Option<MemCache>>> = OnceLock::new();

fn disabled() -> bool {
    cfg!(test)
        || std::env::var_os("KARRYCODE_NO_MODELS_DEV").is_some_and(|v| !v.is_empty() && v != "0")
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn cache_path() -> Option<PathBuf> {
    crate::platform::app_dir()
        .ok()
        .map(|dir| dir.join("cache").join("models-dev-v1.json"))
}

fn parse_u32(val: &Value) -> u32 {
    val.as_u64()
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| (1..=MAX_MODEL_TOKENS).contains(n))
        .unwrap_or(0)
}

fn is_canonical_provider(provider: &str) -> bool {
    matches!(
        provider,
        "openai"
            | "anthropic"
            | "google"
            | "deepseek"
            | "xai"
            | "mistral"
            | "qwen"
            | "alibaba"
            | "moonshotai"
            | "zhipuai"
            | "zai"
            | "minimax"
            | "cohere"
            | "meta"
    )
}

pub(super) fn parse_models_dev_payload(payload: &Value) -> BTreeMap<String, RegistryEntry> {
    let mut map: BTreeMap<String, (bool, RegistryEntry)> = BTreeMap::new();
    let Some(providers) = payload.as_object() else {
        return BTreeMap::new();
    };
    let mut insert = |key: String, canonical: bool, entry: RegistryEntry| match map.get(&key) {
        None => {
            map.insert(key, (canonical, entry));
        }
        Some((prev_canonical, prev)) => {
            let better_output = prev.output == 0 && entry.output > 0;
            let better_context = prev.context == 0 && entry.context > 0;
            let prefer_canonical = canonical && !prev_canonical && entry.output >= prev.output;
            if better_output || better_context || prefer_canonical {
                map.insert(key, (canonical || *prev_canonical, entry));
            }
        }
    };

    for (provider_key, provider_val) in providers {
        let Some(models) = provider_val["models"].as_object() else {
            continue;
        };
        let provider_lc = provider_key.trim().to_ascii_lowercase();
        let canonical = is_canonical_provider(&provider_lc);
        for (model_key, raw) in models {
            let Some(obj) = raw.as_object() else {
                continue;
            };
            let limit = obj.get("limit").unwrap_or(&Value::Null);
            let context = parse_u32(&limit["context"]);
            let input = parse_u32(&limit["input"]);
            let output = parse_u32(&limit["output"]);
            if context == 0 && output == 0 {
                continue;
            }
            let vision = obj
                .get("modalities")
                .and_then(|m| m.get("input"))
                .and_then(Value::as_array)
                .map(|arr| arr.iter().any(|v| v.as_str() == Some("image")));
            let reasoning = obj.get("reasoning").and_then(Value::as_bool);
            let entry = RegistryEntry {
                context,
                input: if input > 0 { input } else { context },
                output,
                vision,
                reasoning,
            };

            let raw_id = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(model_key.as_str())
                .to_ascii_lowercase();
            let key_lc = model_key.trim().to_ascii_lowercase();

            if !provider_lc.is_empty() && !raw_id.contains('/') {
                insert(format!("{provider_lc}/{raw_id}"), canonical, entry.clone());
            }
            insert(raw_id.clone(), canonical, entry.clone());
            if key_lc != raw_id {
                insert(key_lc.clone(), canonical, entry.clone());
            }
            if let Some(bare) = raw_id.rsplit('/').next()
                && bare != raw_id
                && !bare.is_empty()
            {
                insert(bare.to_owned(), canonical, entry);
            }
        }
    }

    map.into_iter().map(|(k, (_, entry))| (k, entry)).collect()
}

fn strip_routing_tag(id: &str) -> &str {
    for tag in [
        ":free",
        ":nitro",
        ":floor",
        ":exacto",
        ":extended",
        ":online",
    ] {
        if let Some(base) = id.strip_suffix(tag) {
            return base;
        }
    }
    id
}

pub(super) fn lookup_in<'a>(
    map: &'a BTreeMap<String, RegistryEntry>,
    model_id: &str,
) -> Option<&'a RegistryEntry> {
    let trimmed = model_id.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(entry) = map.get(&trimmed) {
        return Some(entry);
    }
    let untagged = strip_routing_tag(&trimmed);
    if untagged != trimmed
        && let Some(entry) = map.get(untagged)
    {
        return Some(entry);
    }
    if let Some(bare) = untagged.rsplit('/').next()
        && bare != untagged
        && let Some(entry) = map.get(bare)
    {
        return Some(entry);
    }
    None
}

fn read_disk_cache(path: &Path) -> Option<DiskCache> {
    let data = fs::read(path).ok()?;
    let cache: DiskCache = serde_json::from_slice(&data).ok()?;
    (cache.version == 1 && !cache.models.is_empty()).then_some(cache)
}

fn write_disk_cache(path: &Path, fetched_at: u64, models: &BTreeMap<String, RegistryEntry>) {
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let cache = DiskCache {
        version: 1,
        fetched_at,
        models: models.clone(),
    };
    let Ok(bytes) = serde_json::to_vec(&cache) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if fs::write(&tmp, bytes).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

fn fetch_remote() -> Option<BTreeMap<String, RegistryEntry>> {
    let agent = ureq::AgentBuilder::new()
        .redirects(3)
        .timeout(Duration::from_secs(6))
        .build();
    let response = agent
        .get(MODELS_DEV_URL)
        .set("Accept", "application/json")
        .set("User-Agent", "KarryCode")
        .call()
        .ok()?;
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(MAX_REGISTRY_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_REGISTRY_BYTES {
        return None;
    }
    let payload: Value = serde_json::from_slice(&bytes).ok()?;
    let parsed = parse_models_dev_payload(&payload);
    (!parsed.is_empty()).then_some(parsed)
}

pub(super) fn load_registry() -> Option<Arc<BTreeMap<String, RegistryEntry>>> {
    if disabled() {
        return None;
    }
    let now = now_unix();
    let lock = MEMORY.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = lock.lock() {
        match guard.as_ref() {
            Some(MemCache::Loaded { fetched_at, models })
                if now.saturating_sub(*fetched_at) < CACHE_TTL_SECS =>
            {
                return Some(Arc::clone(models));
            }
            Some(MemCache::Failed { at })
                if at.elapsed() < Duration::from_secs(FAILURE_BACKOFF_SECS) =>
            {
                return None;
            }
            _ => {}
        }
    }

    let disk_path = cache_path();
    let stale_disk = disk_path.as_deref().and_then(read_disk_cache);
    if let Some(cache) = &stale_disk
        && now.saturating_sub(cache.fetched_at) < CACHE_TTL_SECS
    {
        let models = Arc::new(cache.models.clone());
        if let Ok(mut guard) = lock.lock() {
            *guard = Some(MemCache::Loaded {
                fetched_at: cache.fetched_at,
                models: Arc::clone(&models),
            });
        }
        return Some(models);
    }

    if let Some(fresh) = fetch_remote() {
        if let Some(path) = &disk_path {
            write_disk_cache(path, now, &fresh);
        }
        let models = Arc::new(fresh);
        if let Ok(mut guard) = lock.lock() {
            *guard = Some(MemCache::Loaded {
                fetched_at: now,
                models: Arc::clone(&models),
            });
        }
        return Some(models);
    }

    if let Some(cache) = stale_disk {
        let models = Arc::new(cache.models);
        if let Ok(mut guard) = lock.lock() {
            *guard = Some(MemCache::Loaded {
                fetched_at: cache.fetched_at,
                models: Arc::clone(&models),
            });
        }
        return Some(models);
    }

    if let Ok(mut guard) = lock.lock() {
        *guard = Some(MemCache::Failed { at: Instant::now() });
    }
    None
}

pub(super) fn fill_from_registry_map(
    settings: &mut ModelSettings,
    map: &BTreeMap<String, RegistryEntry>,
) {
    let Some(entry) = lookup_in(map, &settings.model) else {
        return;
    };
    if settings.context == 0 && entry.context > 0 {
        settings.context = entry.context;
    }
    let ceiling = if settings.context == 0 {
        MAX_MODEL_TOKENS
    } else {
        settings.context
    };
    if settings.input == 0 {
        let input = if entry.input > 0 {
            entry.input
        } else {
            settings.context
        };
        settings.input = input.min(ceiling);
    }
    if settings.output == 0 && entry.output > 0 {
        settings.output = entry.output.min(ceiling);
    }
    if settings.vision.is_none() {
        settings.vision = entry.vision;
    }
}

pub(super) fn fill_from_registry(settings: &mut ModelSettings) {
    if !settings.needs_autofill() && settings.vision.is_some() {
        return;
    }
    if let Some(map) = load_registry() {
        fill_from_registry_map(settings, &map);
    }
}

use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub upstream_base_url: String,
    pub host: String,
    pub port: u16,
    pub reasoning_store_dir: PathBuf,
    pub reasoning_store_ttl_days: u64,
}

static MODEL_MAP: &[(&str, &str)] = &[
    ("gpt-5.4", "deepseek-v4-pro"),
    ("gpt-5.4-mini", "deepseek-v4-flash"),
    ("gpt-4o", "deepseek-v4-pro"),
    ("gpt-4o-mini", "deepseek-v4-flash"),
];

pub fn resolve_model(model: &str) -> String {
    for &(from, to) in MODEL_MAP {
        if model == from {
            return to.to_string();
        }
    }
    if model.starts_with("gpt-") {
        return "deepseek-v4-pro".to_string();
    }
    model.to_string()
}

fn env(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_u16(key: &str, default: u16) -> u16 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

pub fn load() -> AppConfig {
    let _ = dotenvy::dotenv();

    let config = AppConfig {
        upstream_base_url: env("UPSTREAM_BASE_URL", "https://api.deepseek.com"),
        host: env("HOST", "127.0.0.1"),
        port: env_u16("PORT", 9090),
        reasoning_store_dir: PathBuf::from(env(
            "REASONING_STORE_DIR",
            "./data/reasoning_store",
        )),
        reasoning_store_ttl_days: env_u64("REASONING_STORE_TTL_DAYS", 7),
    };

    std::fs::create_dir_all(&config.reasoning_store_dir).unwrap_or_else(|e| {
        tracing::warn!(
            "could not create reasoning store dir {:?}: {}",
            config.reasoning_store_dir,
            e
        );
    });

    config
}

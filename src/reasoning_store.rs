use std::collections::HashMap;
use std::path::PathBuf;

use chrono::Utc;
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReasoningEntry {
    pub turn: u64,
    pub hash: String,
    pub reasoning: String,
    pub tool_call_ids: Option<Vec<String>>,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionMeta {
    pub created_at: String,
    pub model: Option<String>,
    pub turn_count: u64,
    pub last_active: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct StoreMeta {
    #[serde(default)]
    sessions: HashMap<String, SessionMeta>,
    #[serde(default)]
    response_map: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct ReasoningStore {
    store_dir: PathBuf,
}

impl ReasoningStore {
    pub async fn new(store_dir: PathBuf) -> std::io::Result<Self> {
        let sessions_dir = store_dir.join("sessions");
        tokio::fs::create_dir_all(&sessions_dir).await?;
        Ok(Self { store_dir })
    }

    pub async fn store(&self, session_id: &str, entry: ReasoningEntry) -> std::io::Result<()> {
        let session_path = self.store_dir.join("sessions").join(format!("{session_id}.jsonl"));
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&session_path)
            .await?;

        let mut line = serde_json::to_string(&entry).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, e)
        })?;
        line.push('\n');
        file.write_all(line.as_bytes()).await?;
        file.flush().await?;

        self.update_meta(session_id, None).await?;

        Ok(())
    }

    pub async fn lookup_by_hash(
        &self,
        session_id: &str,
        hash: &str,
    ) -> std::io::Result<Option<String>> {
        let session_path = self.store_dir.join("sessions").join(format!("{session_id}.jsonl"));
        let file = match File::open(&session_path).await {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };

        let reader = BufReader::new(file);
        let mut lines = reader.lines();
        while let Some(line) = lines.next_line().await? {
            if let Ok(entry) = serde_json::from_str::<ReasoningEntry>(&line) {
                if entry.hash == hash {
                    return Ok(Some(entry.reasoning));
                }
            }
        }
        Ok(None)
    }

    pub async fn lookup_by_tool_call_id(
        &self,
        session_id: &str,
        tc_id: &str,
    ) -> std::io::Result<Option<String>> {
        let session_path = self.store_dir.join("sessions").join(format!("{session_id}.jsonl"));
        let file = match File::open(&session_path).await {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };

        let reader = BufReader::new(file);
        let mut lines = reader.lines();
        while let Some(line) = lines.next_line().await? {
            if let Ok(entry) = serde_json::from_str::<ReasoningEntry>(&line) {
                if let Some(ref ids) = entry.tool_call_ids {
                    if ids.contains(&tc_id.to_string()) {
                        return Ok(Some(entry.reasoning));
                    }
                }
            }
        }
        Ok(None)
    }

    pub async fn update_meta(
        &self,
        session_id: &str,
        model: Option<&str>,
    ) -> std::io::Result<()> {
        let meta_path = self.store_dir.join("meta.json");
        let mut meta = self.read_meta(&meta_path).await?;

        let now = Utc::now().to_rfc3339();
        let entry = meta.sessions.entry(session_id.to_string()).or_insert_with(|| {
            SessionMeta {
                created_at: now.clone(),
                ..Default::default()
            }
        });

        entry.last_active = now;
        if let Some(m) = model {
            entry.model = Some(m.to_string());
        }
        entry.turn_count += 1;

        self.write_meta(&meta_path, &meta).await
    }

    pub async fn resolve_session(&self, previous_response_id: Option<&str>) -> String {
        if let Some(prev_id) = previous_response_id {
            let meta_path = self.store_dir.join("meta.json");
            if let Ok(meta) = self.read_meta(&meta_path).await {
                if let Some(session_id) = meta.response_map.get(prev_id) {
                    return session_id.clone();
                }
            }
        }
        uuid::Uuid::new_v4().simple().to_string()
    }

    pub async fn register_response(&self, response_id: &str, session_id: &str) -> std::io::Result<()> {
        let meta_path = self.store_dir.join("meta.json");
        let mut meta = self.read_meta(&meta_path).await?;
        meta.response_map.insert(response_id.to_string(), session_id.to_string());
        self.write_meta(&meta_path, &meta).await
    }

    pub fn content_hash(text: &str) -> String {
        let mut hasher = Md5::new();
        hasher.update(text.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    async fn read_meta(&self, path: &std::path::Path) -> std::io::Result<StoreMeta> {
        match tokio::fs::read_to_string(path).await {
            Ok(json_str) => Ok(serde_json::from_str(&json_str).unwrap_or_default()),
            Err(_) => Ok(StoreMeta::default()),
        }
    }

    async fn write_meta(&self, path: &std::path::Path, meta: &StoreMeta) -> std::io::Result<()> {
        let json = serde_json::to_string_pretty(meta).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, e)
        })?;
        tokio::fs::write(path, json.as_bytes()).await
    }
}

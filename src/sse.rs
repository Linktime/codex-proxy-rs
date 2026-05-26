pub fn sse_event(event: &str, data: &serde_json::Value) -> String {
    format!(
        "event: {event}\ndata: {}\n\n",
        serde_json::to_string(data).unwrap_or_default()
    )
}

pub fn generate_id(prefix: &str) -> String {
    let uuid = uuid::Uuid::new_v4();
    format!("{prefix}_{}", &uuid.simple().to_string()[..24])
}

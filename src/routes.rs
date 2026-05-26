use std::convert::Infallible;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Json};
use futures::StreamExt;
use serde_json::{json, Value};
use tokio_stream::wrappers::ReceiverStream;
use tracing::{error, info};

use crate::config::AppConfig;
use crate::converter;
use crate::models::*;
use crate::reasoning_store::{ReasoningEntry, ReasoningStore};
use crate::sse;

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub http_client: reqwest::Client,
    pub reasoning_store: ReasoningStore,
}

fn extract_api_key(headers: &HeaderMap) -> Result<String, (StatusCode, Json<Value>)> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|s| s.to_string())
        .ok_or((
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": {"message": "No API key"}})),
        ))
}

fn error_response(status: StatusCode, msg: impl std::fmt::Display) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": {"message": msg.to_string()}})))
}

pub async fn handle_responses(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let api_key = match extract_api_key(&headers) {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };

    let req: ResponsesRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return error_response(StatusCode::BAD_REQUEST, format!("Bad JSON: {e}"))
                .into_response();
        }
    };

    info!(
        "REQ: model={}, stream={}",
        req.model, req.stream
    );

    let model = crate::config::resolve_model(&req.model);

    let session_id = state
        .reasoning_store
        .resolve_session(req.previous_response_id.as_deref())
        .await;

    let messages = converter::convert_input(&req, &state.reasoning_store, &session_id).await;

    let mut cc = ChatCompletionRequest {
        model: model.clone(),
        messages,
        stream: None,
        tools: converter::convert_tools(req.tools.clone()),
        tool_choice: req.tool_choice.clone(),
        temperature: req.temperature,
        top_p: req.top_p,
        max_tokens: req.max_tokens,
        max_completion_tokens: req.max_completion_tokens,
    };

    if req.stream {
        cc.stream = Some(true);
        return stream_response(state, cc, api_key, model, session_id).await;
    }

    let upstream_url = format!("{}/chat/completions", state.config.upstream_base_url);
    let resp = match state
        .http_client
        .post(&upstream_url)
        .header("Authorization", format!("Bearer {api_key}"))
        .json(&cc)
        .timeout(std::time::Duration::from_secs(120))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return error_response(StatusCode::BAD_GATEWAY, format!("Upstream error: {e}"))
                .into_response();
        }
    };

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        error!("UPSTREAM {}: {}", status, &body[..body.len().min(500)]);
        return error_response(
            StatusCode::BAD_GATEWAY,
            format!("Upstream {status}: {}", &body[..body.len().min(200)]),
        )
        .into_response();
    }

    let cc_resp: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            return error_response(StatusCode::BAD_GATEWAY, format!("Bad upstream JSON: {e}"))
                .into_response();
        }
    };

    let (resp_json, resp_id) = cc_to_responses(&cc_resp, &model);

    if let Err(e) = state
        .reasoning_store
        .register_response(&resp_id, &session_id)
        .await
    {
        error!("register response: {e}");
    }

    if let Some(choices) = cc_resp.get("choices").and_then(|c| c.as_array()) {
        if let Some(choice) = choices.first() {
            if let Some(msg) = choice.get("message") {
                let text = msg
                    .get("content")
                    .and_then(|c| c.as_str())
                    .unwrap_or("");
                let reasoning = msg
                    .get("reasoning_content")
                    .and_then(|c| c.as_str())
                    .unwrap_or("");
                let tc_ids = msg.get("tool_calls").and_then(|tcs| {
                    tcs.as_array().map(|arr| {
                        arr.iter()
                            .filter_map(|tc| tc.get("id").and_then(|id| id.as_str()).map(String::from))
                            .collect::<Vec<_>>()
                    })
                });
                if !reasoning.is_empty() {
                    let hash = ReasoningStore::content_hash(text);
                    if let Err(e) = state
                        .reasoning_store
                        .store(
                            &session_id,
                            ReasoningEntry {
                                turn: 0,
                                hash,
                                reasoning: reasoning.to_string(),
                                tool_call_ids: tc_ids,
                                timestamp: chrono::Utc::now().to_rfc3339(),
                            },
                        )
                        .await
                    {
                        error!("store reasoning: {e}");
                    }
                }
            }
        }
    }

    Json(resp_json).into_response()
}

fn cc_to_responses(cc_resp: &serde_json::Value, model: &str) -> (Value, String) {
    let resp_id = sse::generate_id("resp");
    let msg_id = sse::generate_id("msg");

    let text = cc_resp
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("");

    let tool_calls_out: Vec<Value> = cc_resp
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("tool_calls"))
        .and_then(|tcs| tcs.as_array())
        .map(|arr| {
            arr.iter()
                .map(|tc| {
                    json!({
                        "type": "function_call",
                        "id": sse::generate_id("fc"),
                        "call_id": tc.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                        "name": tc.get("function").and_then(|f| f.get("name")).and_then(|n| n.as_str()).unwrap_or(""),
                        "arguments": tc.get("function").and_then(|f| f.get("arguments")).and_then(|a| a.as_str()).unwrap_or(""),
                        "status": "completed",
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let mut output = vec![json!({
        "type": "message",
        "id": msg_id,
        "status": "completed",
        "role": "assistant",
        "content": [{"type": "output_text", "text": text, "annotations": []}],
    })];
    output.extend(tool_calls_out);

    let usage = cc_resp.get("usage").map(|u| {
        json!({
            "input_tokens": u.get("prompt_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
            "output_tokens": u.get("completion_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
            "total_tokens": u.get("total_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
        })
    });

    let resp_id_clone = resp_id.clone();
    let value = json!({
        "id": resp_id,
        "object": "response",
        "created_at": chrono::Utc::now().timestamp(),
        "model": model,
        "status": "completed",
        "output": output,
        "parallel_tool_calls": true,
        "usage": usage.unwrap_or(json!({"input_tokens": 0, "output_tokens": 0, "total_tokens": 0})),
        "metadata": {},
    });
    (value, resp_id_clone)
}

async fn stream_response(
    state: AppState,
    cc: ChatCompletionRequest,
    api_key: String,
    model: String,
    session_id: String,
) -> axum::response::Response {
    let upstream_url = format!("{}/chat/completions", state.config.upstream_base_url);

    let resp = match state
        .http_client
        .post(&upstream_url)
        .header("Authorization", format!("Bearer {api_key}"))
        .json(&cc)
        .timeout(std::time::Duration::from_secs(120))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return error_response(StatusCode::BAD_GATEWAY, format!("Upstream error: {e}"))
                .into_response();
        }
    };

    if !resp.status().is_success() {
        let status = resp.status();
        let body_text = resp.text().await.unwrap_or_default();
        error!("UPSTREAM {}: {}", status, &body_text[..body_text.len().min(500)]);
        return error_response(
            StatusCode::BAD_GATEWAY,
            format!("Upstream {status}"),
        )
        .into_response();
    }

    let resp_id = sse::generate_id("resp");
    let msg_id = sse::generate_id("msg");
    let created = chrono::Utc::now().timestamp() as u64;

    if let Err(e) = state
        .reasoning_store
        .register_response(&resp_id, &session_id)
        .await
    {
        error!("register response: {e}");
    }

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(256);
    let store = state.reasoning_store.clone();
    let session_id = session_id;

    tokio::spawn(async move {
        let mut full_text = String::new();
        let mut full_reasoning = String::new();
        let mut tool_calls_acc: std::collections::BTreeMap<u64, AccumToolCall> =
            std::collections::BTreeMap::new();
        let mut has_content = false;
        let mut final_usage: Option<Usage> = None;

        let mut stream = resp.bytes_stream();
        let mut buffer = String::new();

        while let Some(chunk_result) = stream.next().await {
            let chunk = match chunk_result {
                Ok(c) => c,
                Err(e) => {
                    error!("stream read: {e}");
                    break;
                }
            };

            buffer.push_str(&String::from_utf8_lossy(&chunk));

            while let Some(pos) = buffer.find('\n') {
                let line = buffer[..pos].trim().to_string();
                buffer = buffer[pos + 1..].to_string();

                if line.is_empty() {
                    continue;
                }

                if let Some(data) = line.strip_prefix("data: ") {
                    if data == "[DONE]" {
                        info!("UPSTREAM DONE");
                        break;
                    }
                    let chunk: ChatCompletionChunk = match serde_json::from_str(data) {
                        Ok(c) => c,
                        Err(_) => continue,
                    };

                    if let Some(usage) = chunk.usage {
                        final_usage = Some(usage);
                    }

                    let choices = match chunk.choices {
                        Some(c) => c,
                        None => continue,
                    };
                    let choice = match choices.first() {
                        Some(c) => c,
                        None => continue,
                    };
                    let delta = match &choice.delta {
                        Some(d) => d,
                        None => continue,
                    };

                    if let Some(ref reasoning) = delta.reasoning_content {
                        full_reasoning.push_str(reasoning);
                    }

                    if let Some(ref content) = delta.content {
                        if !has_content {
                            has_content = true;
                            let _ = tx
                                .send(Ok(sse_created_event(&resp_id, &model, created)))
                                .await;
                            let _ = tx
                                .send(Ok(sse_output_item_added_event(&msg_id, 0)))
                                .await;
                            let _ = tx
                                .send(Ok(sse_content_part_added_event(0, 0)))
                                .await;
                        }
                        full_text.push_str(content);
                        let _ = tx.send(Ok(sse_text_delta_event(0, 0, content))).await;
                    }

                    if let Some(ref tc_deltas) = delta.tool_calls {
                        if !has_content {
                            has_content = true;
                            let _ = tx
                                .send(Ok(sse_created_event(&resp_id, &model, created)))
                                .await;
                        }
                        for tc in tc_deltas {
                            let idx = tc.index.unwrap_or(0);
                            let acc = tool_calls_acc.entry(idx).or_insert_with(|| AccumToolCall {
                                id: crate::sse::generate_id("call"),
                                name: String::new(),
                                arguments: String::new(),
                            });
                            if let Some(ref id) = tc.id {
                                acc.id = id.clone();
                            }
                            if let Some(ref func) = tc.function {
                                if let Some(ref name) = func.name {
                                    acc.name = name.clone();
                                }
                                if let Some(ref args) = func.arguments {
                                    acc.arguments.push_str(args);
                                }
                            }
                        }
                    }

                    if let Some(ref finish) = choice.finish_reason {
                        if finish == "stop" || finish == "tool_calls" {
                            break;
                        }
                    }
                }
            }
        }

        // Store reasoning
        let tc_ids: Vec<String> = tool_calls_acc
            .values()
            .map(|tc| tc.id.clone())
            .collect();
        let tc_ids_opt = if tc_ids.is_empty() {
            None
        } else {
            Some(tc_ids)
        };
        if !full_reasoning.is_empty() || !full_text.is_empty() {
            let hash = ReasoningStore::content_hash(&full_text);
            if let Err(e) = store
                .store(
                    &session_id,
                    ReasoningEntry {
                        turn: 0,
                        hash,
                        reasoning: full_reasoning.clone(),
                        tool_call_ids: tc_ids_opt,
                        timestamp: chrono::Utc::now().to_rfc3339(),
                    },
                )
                .await
            {
                error!("store reasoning: {e}");
            }
        }

        // If no content and no tool calls, send minimal response
        if !has_content && tool_calls_acc.is_empty() {
            let _ = tx.send(Ok(sse_created_event(&resp_id, &model, created))).await;
            let _ = tx.send(Ok(sse_output_item_added_event(&msg_id, 0))).await;
            let _ = tx.send(Ok(sse_content_part_added_event(0, 0))).await;
        }

        // Close text
        if has_content {
            let _ = tx
                .send(Ok(sse_text_done_event(0, 0, &full_text)))
                .await;
            let _ = tx
                .send(Ok(sse_output_item_done_event(
                    &msg_id,
                    0,
                    &full_text,
                )))
                .await;
        }

        // Tool call items
        for (idx, tc) in &tool_calls_acc {
            let fc_id = sse::generate_id("fc");
            let oi = 1 + *idx;
            let _ = tx
                .send(Ok(sse_function_call_added_event(
                    &fc_id, &tc.id, &tc.name, &tc.arguments, oi,
                )))
                .await;
            let _ = tx
                .send(Ok(sse_function_call_done_event(
                    &fc_id, &tc.id, &tc.name, &tc.arguments, oi,
                )))
                .await;
        }

        // Final output list
        let mut final_output = vec![json!({
            "type": "message",
            "id": msg_id,
            "status": "completed",
            "role": "assistant",
            "content": [{"type": "output_text", "text": full_text, "annotations": []}],
        })];
        for (_, tc) in &tool_calls_acc {
            final_output.push(json!({
                "type": "function_call",
                "id": sse::generate_id("fc"),
                "call_id": tc.id,
                "name": tc.name,
                "arguments": tc.arguments,
                "status": "completed",
            }));
        }

        let usage_json = if let Some(ref u) = final_usage {
            json!({
                "input_tokens": u.prompt_tokens.unwrap_or(0),
                "output_tokens": u.completion_tokens.unwrap_or(0),
                "total_tokens": u.total_tokens.unwrap_or(0),
            })
        } else {
            json!({"input_tokens": 0, "output_tokens": 0, "total_tokens": 0})
        };

        info!(
            "SENDING response.completed, text_len={}, tools={}, reasoning_len={}",
            full_text.len(),
            tool_calls_acc.len(),
            full_reasoning.len()
        );

        let completed = json!({
            "type": "response.completed",
            "response": {
                "id": resp_id,
                "object": "response",
                "created_at": created,
                "model": model,
                "status": "completed",
                "output": final_output,
                "parallel_tool_calls": true,
                "usage": usage_json,
                "metadata": {},
            },
        });
        let _ = tx
            .send(Ok(Event::default()
                .event("response.completed")
                .data(
                    serde_json::to_string(&completed)
                        .unwrap_or_default(),
                )))
            .await;
    });

    let stream = ReceiverStream::new(rx);
    let sse_response = Sse::new(stream).keep_alive(KeepAlive::default());
    (
        StatusCode::OK,
        [
            ("content-type", "text/event-stream".to_string()),
            ("cache-control", "no-cache".to_string()),
            ("x-accel-buffering", "no".to_string()),
        ],
        sse_response,
    )
        .into_response()
}

struct AccumToolCall {
    id: String,
    name: String,
    arguments: String,
}

fn sse_created_event(resp_id: &str, model: &str, created: u64) -> Event {
    Event::default()
        .event("response.created")
        .data(
            serde_json::to_string(&json!({
                "type": "response.created",
                "response": {
                    "id": resp_id,
                    "object": "response",
                    "created_at": created,
                    "model": model,
                    "status": "in_progress",
                    "output": [],
                    "metadata": {},
                },
            }))
            .unwrap_or_default(),
        )
}

fn sse_output_item_added_event(msg_id: &str, output_index: u64) -> Event {
    Event::default()
        .event("response.output_item.added")
        .data(
            serde_json::to_string(&json!({
                "type": "response.output_item.added",
                "output_index": output_index,
                "item": {
                    "type": "message",
                    "id": msg_id,
                    "status": "in_progress",
                    "role": "assistant",
                    "content": [],
                },
            }))
            .unwrap_or_default(),
        )
}

fn sse_content_part_added_event(output_index: u64, content_index: u64) -> Event {
    Event::default()
        .event("response.content_part.added")
        .data(
            serde_json::to_string(&json!({
                "type": "response.content_part.added",
                "output_index": output_index,
                "content_index": content_index,
                "part": {"type": "output_text", "text": "", "annotations": []},
            }))
            .unwrap_or_default(),
        )
}

fn sse_text_delta_event(output_index: u64, content_index: u64, delta: &str) -> Event {
    Event::default()
        .event("response.output_text.delta")
        .data(
            serde_json::to_string(&json!({
                "type": "response.output_text.delta",
                "output_index": output_index,
                "content_index": content_index,
                "delta": delta,
            }))
            .unwrap_or_default(),
        )
}

fn sse_text_done_event(output_index: u64, content_index: u64, text: &str) -> Event {
    Event::default()
        .event("response.output_text.done")
        .data(
            serde_json::to_string(&json!({
                "type": "response.output_text.done",
                "output_index": output_index,
                "content_index": content_index,
                "text": text,
            }))
            .unwrap_or_default(),
        )
}

fn sse_output_item_done_event(msg_id: &str, output_index: u64, text: &str) -> Event {
    Event::default()
        .event("response.output_item.done")
        .data(
            serde_json::to_string(&json!({
                "type": "response.output_item.done",
                "output_index": output_index,
                "item": {
                    "type": "message",
                    "id": msg_id,
                    "status": "completed",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": text, "annotations": []}],
                },
            }))
            .unwrap_or_default(),
        )
}

fn sse_function_call_added_event(
    fc_id: &str,
    call_id: &str,
    name: &str,
    arguments: &str,
    output_index: u64,
) -> Event {
    Event::default()
        .event("response.output_item.added")
        .data(
            serde_json::to_string(&json!({
                "type": "response.output_item.added",
                "output_index": output_index,
                "item": {
                    "type": "function_call",
                    "id": fc_id,
                    "call_id": call_id,
                    "name": name,
                    "arguments": arguments,
                    "status": "completed",
                },
            }))
            .unwrap_or_default(),
        )
}

fn sse_function_call_done_event(
    fc_id: &str,
    call_id: &str,
    name: &str,
    arguments: &str,
    output_index: u64,
) -> Event {
    Event::default()
        .event("response.output_item.done")
        .data(
            serde_json::to_string(&json!({
                "type": "response.output_item.done",
                "output_index": output_index,
                "item": {
                    "type": "function_call",
                    "id": fc_id,
                    "call_id": call_id,
                    "name": name,
                    "arguments": arguments,
                    "status": "completed",
                },
            }))
            .unwrap_or_default(),
        )
}

pub async fn handle_models() -> impl IntoResponse {
    Json(json!({
        "object": "list",
        "data": [
            {"id": "deepseek-v4-pro", "object": "model", "owned_by": "deepseek"},
            {"id": "deepseek-v4-flash", "object": "model", "owned_by": "deepseek"},
            {"id": "glm-5.1", "object": "model", "owned_by": "zhipu"},
        ]
    }))
}

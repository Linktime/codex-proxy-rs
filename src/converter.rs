use crate::models::*;
use crate::reasoning_store::ReasoningStore;

pub async fn convert_input(
    req: &ResponsesRequest,
    store: &ReasoningStore,
    session_id: &str,
) -> Vec<ChatMessage> {
    let mut messages = Vec::new();

    if let Some(ref instructions) = req.instructions {
        if !instructions.is_empty() {
            messages.push(ChatMessage {
                role: "system".into(),
                content: Some(serde_json::Value::String(instructions.clone())),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            });
        }
    }

    match &req.input {
        InputValue::None => {}
        InputValue::Text(s) => {
            messages.push(ChatMessage {
                role: "user".into(),
                content: Some(serde_json::Value::String(s.clone())),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            });
        }
        InputValue::Items(items) => {
            let mut pending_tc: Vec<ChatToolCall> = Vec::new();
            let mut pending_assistant: Option<ChatMessage> = None;

            for item in items {
                match item {
                    InputItem::FunctionCall {
                        call_id,
                        name,
                        arguments,
                    } => {
                        let id = if call_id.is_empty() {
                            crate::sse::generate_id("call")
                        } else {
                            call_id.clone()
                        };
                        pending_tc.push(ChatToolCall {
                            id,
                            type_: "function".into(),
                            function: ChatToolCallFunction {
                                name: if name.is_empty() {
                                    String::new()
                                } else {
                                    name.clone()
                                },
                                arguments: arguments.clone(),
                            },
                        });
                    }
                    InputItem::FunctionCallOutput { call_id, output } => {
                        // Merge pending_assistant + pending_tc into ONE assistant message
                        if let Some(pa) = pending_assistant.take() {
                            if !pending_tc.is_empty() {
                                let mut pa = pa;
                                pa.tool_calls = Some(std::mem::take(&mut pending_tc));
                                messages.push(pa);
                            } else {
                                messages.push(pa);
                            }
                        } else if !pending_tc.is_empty() {
                            emit_tc(&mut messages, &mut pending_tc, store, session_id).await;
                        }

                        let tool_output = content_value_to_string(output);
                        messages.push(ChatMessage {
                            role: "tool".into(),
                            content: Some(serde_json::Value::String(tool_output)),
                            tool_calls: None,
                            tool_call_id: Some(if call_id.is_empty() {
                                String::new()
                            } else {
                                call_id.clone()
                            }),
                            reasoning_content: None,
                        });
                    }
                    InputItem::Message { role, content } => {
                        // Emit pending assistant
                        if let Some(pa) = pending_assistant.take() {
                            messages.push(pa);
                        }
                        // Emit pending tool calls (standalone)
                        if !pending_tc.is_empty() {
                            emit_tc(&mut messages, &mut pending_tc, store, session_id).await;
                        }

                        let mut r = role.clone();
                        if r == "developer" {
                            r = "system".into();
                        }
                        if r.is_empty() {
                            r = "user".into();
                        }

                        let text = content_value_to_string(content);
                        let mut msg = ChatMessage {
                            role: r.clone(),
                            content: if text.is_empty() {
                                Some(serde_json::Value::String(String::new()))
                            } else {
                                Some(serde_json::Value::String(text.clone()))
                            },
                            tool_calls: None,
                            tool_call_id: None,
                            reasoning_content: None,
                        };

                        if r == "assistant" {
                            let hash = ReasoningStore::content_hash(&text);
                            let rc = store
                                .lookup_by_hash(session_id, &hash)
                                .await
                                .ok()
                                .flatten();
                            if rc.is_none() && !pending_tc.is_empty() {
                                // Try looking up by tool call id prefix from previous tc
                                for tc in &pending_tc {
                                    if let Ok(Some(found)) =
                                        store.lookup_by_tool_call_id(session_id, &tc.id).await
                                    {
                                        msg.reasoning_content = Some(found);
                                        break;
                                    }
                                }
                            }
                            if let Some(rc) = rc {
                                msg.reasoning_content = Some(rc);
                            }
                            pending_assistant = Some(msg);
                            continue;
                        }

                        messages.push(msg);
                    }
                }
            }

            // Emit remaining pending
            if let Some(pa) = pending_assistant.take() {
                messages.push(pa);
            }
            if !pending_tc.is_empty() {
                emit_tc(&mut messages, &mut pending_tc, store, session_id).await;
            }
        }
    }

    messages
}

async fn emit_tc(
    messages: &mut Vec<ChatMessage>,
    pending_tc: &mut Vec<ChatToolCall>,
    store: &ReasoningStore,
    session_id: &str,
) {
    if pending_tc.is_empty() {
        return;
    }
    let mut rc = String::new();
    for tc in pending_tc.iter() {
        if let Ok(Some(found)) = store.lookup_by_tool_call_id(session_id, &tc.id).await {
            rc = found;
            break;
        }
    }
    let mut msg = ChatMessage {
        role: "assistant".into(),
        content: Some(serde_json::Value::Null),
        tool_calls: Some(std::mem::take(pending_tc)),
        tool_call_id: None,
        reasoning_content: None,
    };
    if !rc.is_empty() {
        msg.reasoning_content = Some(rc);
    }
    messages.push(msg);
}

fn content_value_to_string(cv: &ContentValue) -> String {
    match cv {
        ContentValue::None => String::new(),
        ContentValue::Text(s) => s.clone(),
        ContentValue::Parts(parts) => parts
            .iter()
            .filter_map(|p| {
                if let Some(ref t) = p.type_ {
                    if matches!(t.as_str(), "input_text" | "text" | "output_text") {
                        return p.text.clone();
                    }
                    None
                } else {
                    p.text.clone()
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

pub fn convert_tools(tools: Option<Vec<ResponsesTool>>) -> Option<Vec<ChatTool>> {
    let tools = tools?;
    let mut out = Vec::new();
    for tool in tools {
        if tool.type_.as_deref() == Some("function") || tool.type_.is_none() {
            let mut func = ChatToolFunction {
                name: tool.name.unwrap_or_default(),
                description: None,
                parameters: None,
            };
            if let Some(desc) = tool.description {
                func.description = Some(desc);
            }
            if let Some(params) = tool.parameters {
                func.parameters = Some(params);
            }
            out.push(ChatTool {
                type_: "function".into(),
                function: func,
            });
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

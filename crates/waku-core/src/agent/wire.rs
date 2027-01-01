//! Provider wire helpers retained from the desktop ACP and Codex drivers
//! (9a5ccdf, before the terminal-only split). Keep this layer independent
//! of desktop UI state so remote daemons can share the same decoding rules.
use serde_json::Value;
use std::path::Path;

pub(super) fn image_mime_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "svg" => Some("image/svg+xml"),
        "ico" => Some("image/x-icon"),
        "tif" | "tiff" => Some("image/tiff"),
        _ => None,
    }
}

pub(super) fn permission_reason(params: &Value) -> Option<String> {
    let content = params
        .pointer("/toolCall/content")
        .and_then(Value::as_array)?;
    let reason = content
        .iter()
        .filter_map(|entry| {
            entry
                .pointer("/content/text")
                .or_else(|| entry.get("text"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!reason.is_empty()).then(|| truncate(&reason, 400))
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    text.chars()
        .take(max_chars)
        .chain(std::iter::once('…'))
        .collect()
}

pub(super) fn antigravity_canonical_tool_name(raw_name: &str) -> Option<&'static str> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_run = trimmed
        .strip_prefix("Run ")
        .or_else(|| trimmed.strip_prefix("run "))
        .map(str::trim)
        .unwrap_or(trimmed);
    let normalized = without_run.to_ascii_lowercase().replace(['-', ' '], "_");
    let leaf = normalized
        .rsplit("__")
        .next()
        .unwrap_or(&normalized)
        .rsplit([':', '.', '/'])
        .next()
        .unwrap_or(&normalized);
    match leaf {
        "swarm" => Some("swarm"),
        "post_message" => Some("post_message"),
        "read_board" => Some("read_board"),
        "swarm_wait" => Some("swarm_wait"),
        "invoke_subagent" => Some("invoke_subagent"),
        "define_subagent" => Some("define_subagent"),
        "send_message" => Some("send_message"),
        "manage_subagents" => Some("manage_subagents"),
        "schedule" => Some("schedule"),
        "manage_task" => Some("manage_task"),
        "run_workflow" => Some("run_workflow"),
        "exit_plan_mode" => Some("exit_plan_mode"),
        "boost" => Some("boost"),
        _ => None,
    }
}

pub(super) fn is_session_not_found_message(detail: &str) -> bool {
    if detail.contains("auth")
        || detail.contains("unauthorized")
        || detail.contains("forbidden")
        || detail.contains("credential")
        || detail.contains("token")
        || detail.contains("login")
        || detail.contains("api key")
        || detail.contains("api_key")
        || detail.contains("permission denied")
        || detail.contains("connection closed")
        || detail.contains("broken pipe")
        || detail.contains("eof")
        || detail.contains("process exited")
    {
        return false;
    }
    if detail.contains("unknown session")
        || detail.contains("no such session")
        || detail.contains("session expired")
    {
        return true;
    }
    let names_missing = detail.contains("not found")
        || detail.contains("not_found")
        || detail.contains("does not exist");
    let names_session = detail.contains("session")
        || detail.contains("conversation")
        || detail.contains("trajectory")
        || detail.contains("thread")
        || detail.contains("chat");
    names_missing && names_session
}

pub(super) fn matches_current_thread(params: &Value, current_thread_id: Option<&str>) -> bool {
    let Some(current) = current_thread_id else {
        return true;
    };
    let Some(notification_thread_id) = params
        .get("threadId")
        .or_else(|| params.pointer("/turn/threadId"))
        .and_then(Value::as_str)
    else {
        return true;
    };
    notification_thread_id == current
}

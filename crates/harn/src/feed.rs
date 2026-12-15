//! Live feed of what the agent is doing, from Claude Code's `stream-json`
//! events: one short line per tool call or bit of text, printed as it happens.

use serde_json::Value;

/// Longest line we print, in characters.
const WIDTH: usize = 160;

/// The lines worth showing for one `stream-json` event. Most events (system,
/// tool results that worked, the final result) show nothing.
pub fn render(event: &Value) -> Vec<String> {
    match event["type"].as_str() {
        Some("assistant") => blocks(event)
            .filter_map(|b| match b["type"].as_str() {
                Some("text") => text_line(b["text"].as_str().unwrap_or("")),
                Some("tool_use") => Some(tool_line(b)),
                _ => None,
            })
            .collect(),
        Some("user") => blocks(event)
            .filter(|b| b["type"] == "tool_result" && b["is_error"] == true)
            .map(|b| clip(&format!("  ✗ {}", first_line(&result_text(b)))))
            .collect(),
        _ => Vec::new(),
    }
}

fn blocks(event: &Value) -> impl Iterator<Item = &Value> {
    event["message"]["content"].as_array().into_iter().flatten()
}

pub fn text_line(text: &str) -> Option<String> {
    let t = first_line(text);
    (!t.is_empty()).then(|| clip(&format!("  │ {t}")))
}

fn tool_line(block: &Value) -> String {
    tool_line_of(&tool_detail(block))
}

/// The feed line for a tool call already summarised as `detail`.
pub fn tool_line_of(detail: &str) -> String {
    clip(&format!("  → {detail}"))
}

/// A one-line summary of a `tool_use` block: its name plus the first line of
/// whichever "what it's doing" field is present, e.g. `Bash cargo test`.
pub fn tool_detail(block: &Value) -> String {
    let name = block["name"].as_str().unwrap_or("tool");
    let input = &block["input"];
    let detail = [
        "command",
        "file_path",
        "pattern",
        "path",
        "url",
        "description",
    ]
    .iter()
    .find_map(|k| input[*k].as_str())
    .unwrap_or("");
    format!("{name} {}", first_line(detail))
        .trim_end()
        .to_string()
}

fn result_text(block: &Value) -> String {
    match &block["content"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

fn first_line(s: &str) -> &str {
    s.trim().lines().next().unwrap_or("").trim()
}

fn clip(s: &str) -> String {
    if s.chars().count() <= WIDTH {
        return s.to_string();
    }
    let mut out: String = s.chars().take(WIDTH - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shows_text_and_tool_calls() {
        let e = json!({"type": "assistant", "message": {"content": [
            {"type": "text", "text": "Let me look at the code.\nMore."},
            {"type": "tool_use", "name": "Read", "input": {"file_path": "src/main.rs"}},
            {"type": "tool_use", "name": "Bash", "input": {"command": "cargo test", "description": "run tests"}},
            {"type": "thinking", "thinking": "hidden"},
        ]}});
        assert_eq!(
            render(&e),
            [
                "  │ Let me look at the code.",
                "  → Read src/main.rs",
                "  → Bash cargo test"
            ]
        );
    }

    #[test]
    fn shows_only_failed_tool_results() {
        let e = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "is_error": true, "content": "error: no such file\nmore"},
            {"type": "tool_result", "content": "ok"},
        ]}});
        assert_eq!(render(&e), ["  ✗ error: no such file"]);
    }

    #[test]
    fn ignores_other_events_and_clips() {
        assert!(render(&json!({"type": "system", "subtype": "init"})).is_empty());
        assert!(render(&json!({"type": "result"})).is_empty());
        let long = json!({"type": "assistant", "message": {"content": [
            {"type": "text", "text": "x".repeat(500)}]}});
        assert_eq!(render(&long)[0].chars().count(), WIDTH);
    }
}

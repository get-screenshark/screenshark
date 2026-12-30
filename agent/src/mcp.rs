//! An MCP server on stdin/stdout (JSON-RPC, one message per line): the tools, for agents
//! such as Claude Code, Cursor and Codex. Logs go to stderr.

use std::io::{BufRead, Write};

use base64::Engine as _;
use serde_json::{Value, json};

use crate::tools::{self, TOOLS};

const INSTRUCTIONS: &str = "ScreenShark records the screen and turns recordings into polished videos. \
Typical flow: list_projects (or start_recording / stop_recording) → inspect_project → edit (cut, trim, \
set_speed, add_zoom, auto_zoom, add_text, add_mask, set_style, transcribe + remove_filler_words) → check \
with render_frame or contact_sheet → export or share. Times are output seconds of the edited video; \
positions are 0…1 of the screen. Every edit is saved at once; undo reverts the last one.\n\n\
Rules when recording: (1) no dead time: pause_recording whenever you think, plan, read results or \
otherwise don't act on screen, and resume_recording right before the next visible action; (2) prepare \
first, before start_recording or while paused: close a browser's automation banner (Chrome's \"… started \
debugging this browser\") and bring the tab you'll drive to the front; (3) a single browser tab: by \
default record only its page content (start_recording with area = the page viewport, no address bar, \
tabs or toolbar; on Linux, which has no area, crop to it afterwards with set_style crop), and include \
the address bar only if the user asks. The screenshark skill \
(installed by `screenshark setup`) has the full steps, including how to measure the page area.";

pub fn serve() {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(&line) {
            Ok(m) => m,
            Err(e) => {
                send(
                    &mut out,
                    &json!({ "jsonrpc": "2.0", "id": null,
                    "error": { "code": -32700, "message": e.to_string() } }),
                );
                continue;
            }
        };
        let Some(id) = message.get("id").cloned() else {
            // A notification (initialized, cancelled…): nothing to answer.
            continue;
        };
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let reply = match method {
            "initialize" => Ok(json!({
                "protocolVersion": params.get("protocolVersion").cloned().unwrap_or(json!("2025-06-18")),
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "screenshark", "title": "ScreenShark", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS,
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": TOOLS.iter().map(|t| json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": t.schema(),
            })).collect::<Vec<_>>() })),
            "tools/call" => Ok(call(&params, &mut out)),
            _ => Err(json!({ "code": -32601, "message": format!("Unknown method {method}") })),
        };
        let response = match reply {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
        };
        send(&mut out, &response);
    }
}

fn call(params: &Value, out: &mut std::io::Stdout) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let token = params.pointer("/_meta/progressToken").cloned();
    let Some(tool) = tools::find(name) else {
        return error(&format!("Unknown tool {name}"));
    };
    let mut last = -1.0_f32;
    let mut progress = |step: &str, f: f32| {
        // Whole percents only: a long export reports thousands of steps.
        let f = (f * 100.0).floor() / 100.0;
        if let Some(token) = &token
            && f > last
        {
            last = f;
            send(
                out,
                &json!({ "jsonrpc": "2.0", "method": "notifications/progress",
                "params": { "progressToken": token, "progress": f, "total": 1.0, "message": step } }),
            );
        }
    };
    match (tool.run)(&args, &mut progress) {
        Ok(reply) => {
            let mut content = vec![json!({ "type": "text", "text": reply.json.to_string() })];
            for image in reply.images {
                content.push(json!({
                    "type": "image",
                    "data": base64::engine::general_purpose::STANDARD.encode(&image.bytes),
                    "mimeType": image.mime,
                }));
            }
            json!({ "content": content, "structuredContent": reply.json, "isError": false })
        }
        Err(e) => error(&e),
    }
}

fn error(message: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": message }], "isError": true })
}

fn send(out: &mut impl Write, message: &Value) {
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}

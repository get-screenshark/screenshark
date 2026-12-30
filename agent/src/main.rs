//! ScreenShark for AI agents and scripts.
//!
//! ```text
//! screenshark mcp                          an MCP server on stdio
//! screenshark tools                        the tools, with their arguments
//! screenshark <tool> [--arg value]…        run one; prints JSON
//! screenshark <tool> --json '{"…": …}'     arguments as JSON
//! screenshark skill [install|zip <file>]   the agent skill (see skill.rs)
//! screenshark login | logout               the ScreenShark account sharing uploads to
//! screenshark recorder                     records for the recording tools when the app
//!                                          isn't running (they start it; see app.rs)
//! ```

mod app;
mod mcp;
mod project;
mod setup;
mod skill;
mod tools;

use std::io::Write;
use std::process::ExitCode;

use serde_json::{Map, Value, json};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("mcp") => {
            mcp::serve();
            ExitCode::SUCCESS
        }
        // The recorder the recording tools start when the app isn't running (see app.rs).
        Some("recorder") => match screenshark_recorder::serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        None | Some("help" | "--help" | "-h") if args.len() <= 1 => {
            help();
            ExitCode::SUCCESS
        }
        Some("help") | Some("tools") if args.len() == 2 => describe(&args[1]),
        Some("tools") => {
            let list: Vec<Value> = tools::TOOLS
                .iter()
                .map(|t| json!({ "name": t.name, "description": t.description, "arguments": t.schema() }))
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&list).unwrap_or_default()
            );
            ExitCode::SUCCESS
        }
        Some("agents") => match setup::list() {
            Ok(list) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&list).unwrap_or_default()
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        Some("setup") => match setup::run(
            args.iter().any(|a| a == "--quiet"),
            args.iter()
                .position(|a| a == "--agent")
                .and_then(|i| args.get(i + 1))
                .map(String::as_str),
        ) {
            Ok(done) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&done).unwrap_or_default()
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        Some("skill") => match skill::command(&args[1..]) {
            Ok(out) => {
                println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        Some("login") => print(login()),
        Some("logout") => print(logout()),
        Some("--version" | "-V") => {
            println!("screenshark {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(name) => run(name, &args[1..]),
        None => ExitCode::SUCCESS,
    }
}

/// Prints `result` as JSON, or what went wrong.
fn print(result: Result<Value, String>) -> ExitCode {
    match result {
        Ok(out) => {
            println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// Signs in through the browser, as the app does; the sign-in is shared with the app (the
/// same keychain item). One already there is kept.
fn login() -> Result<Value, String> {
    use screenshark_project::account;
    if let Some(account) = account::stored() {
        return Ok(json!({
            "ok": true,
            "signed_in": account.email,
            "note": "Already signed in (`screenshark logout` first to switch accounts)",
        }));
    }
    let pending = account::begin()?;
    eprintln!(
        "Sign in in your browser. If it didn't open, go to:\n  {}\nWaiting…",
        pending.url
    );
    let account = pending.wait(std::sync::Arc::default())?;
    Ok(json!({ "ok": true, "signed_in": account.email }))
}

/// Signs out here, and ends the session with the API.
fn logout() -> Result<Value, String> {
    match screenshark_project::account::sign_out() {
        Some(revoke) => {
            revoke.send();
            Ok(json!({ "ok": true, "signed_out": true }))
        }
        None => Ok(json!({ "ok": true, "signed_out": false, "note": "Wasn't signed in" })),
    }
}

fn help() {
    println!(
        "ScreenShark for AI agents and scripts.\n\n\
         Usage:\n  screenshark <tool> [--arg value]…   run a tool; prints JSON\n  \
         screenshark <tool> --json '{{…}}'     arguments as JSON\n  \
         screenshark help <tool>               a tool's arguments\n  \
         screenshark tools                     every tool, as JSON\n  \
         screenshark mcp                       an MCP server on stdio\n  \
         screenshark setup                     put `screenshark` on the PATH; connect the agents found (--agent <id>: one)\n  \
         screenshark agents                    the AI agents found, and whether they're connected\n  \
         screenshark skill [install|zip <f>]   the agent skill: where it is; install it (--to <dir>); a ZIP for Claude Desktop\n  \
         screenshark login                     sign in to ScreenShark in the browser (for share)\n  \
         screenshark logout                    sign out (the app too: they share the sign-in)\n\n\
         Times are output seconds of the edited video; positions are 0…1 of the screen.\n\
         `--project` takes a path or a name; leave it out for the newest recording.\n\nTools:"
    );
    for t in tools::TOOLS {
        let first = t.description.split(". ").next().unwrap_or(t.description);
        println!(
            "  {:<20} {}",
            t.name.replace('_', "-"),
            first.trim_end_matches('.')
        );
    }
}

fn describe(name: &str) -> ExitCode {
    let Some(tool) = tools::find(name) else {
        eprintln!("No tool {name}: `screenshark help` lists them");
        return ExitCode::FAILURE;
    };
    println!("{}\n\n{}", tool.name.replace('_', "-"), tool.description);
    let schema = tool.schema();
    if let Some(props) = schema["properties"].as_object() {
        println!("\nArguments:");
        for (k, v) in props {
            let required = tool.required.contains(&k.as_str());
            println!(
                "  --{:<12} {}{}",
                k,
                v["description"].as_str().unwrap_or(""),
                if required { " (required)" } else { "" }
            );
        }
    }
    ExitCode::SUCCESS
}

/// `--key value` pairs (a value that parses as JSON is taken as JSON: numbers, true, lists),
/// `--flag` alone for true, `--json '{…}'`, and a lone first word for the project.
fn parse(args: &[String]) -> Result<Value, String> {
    let mut map = Map::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some(key) = arg.strip_prefix("--") {
            let (key, inline) = match key.split_once('=') {
                Some((k, v)) => (k, Some(v.to_string())),
                None => (key, None),
            };
            let value = match inline {
                Some(v) => Some(v),
                None if i + 1 < args.len() && !args[i + 1].starts_with("--") => {
                    i += 1;
                    Some(args[i].clone())
                }
                None => None,
            };
            if key == "json" {
                let v: Value = serde_json::from_str(value.as_deref().unwrap_or("{}"))
                    .map_err(|e| format!("--json: {e}"))?;
                if let Value::Object(m) = v {
                    map.extend(m);
                }
            } else {
                let value = match value {
                    None => Value::Bool(true),
                    Some(v) => match serde_json::from_str::<Value>(&v) {
                        Ok(
                            j @ (Value::Number(_)
                            | Value::Bool(_)
                            | Value::Array(_)
                            | Value::Object(_)),
                        ) => j,
                        _ => Value::String(v),
                    },
                };
                map.insert(key.replace('-', "_"), value);
            }
        } else if !map.contains_key("project") {
            map.insert("project".into(), Value::String(arg.clone()));
        } else {
            return Err(format!("Unexpected {arg}"));
        }
        i += 1;
    }
    Ok(Value::Object(map))
}

fn run(name: &str, rest: &[String]) -> ExitCode {
    let Some(tool) = tools::find(name) else {
        eprintln!("No tool {name}: `screenshark help` lists them");
        return ExitCode::FAILURE;
    };
    let args = match parse(rest) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut last = -1;
    let mut progress = |step: &str, f: f32| {
        let pct = (f * 100.0) as i32;
        if pct != last {
            last = pct;
            eprint!("\r{step}… {pct}%   ");
            let _ = std::io::stderr().flush();
        }
    };
    let result = (tool.run)(&args, &mut progress);
    if last >= 0 {
        eprintln!();
    }
    match result {
        Ok(reply) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&reply.json).unwrap_or_default()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("{}", json!({ "error": e }));
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

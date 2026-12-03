//! run-pass subcommand — spawn one review pass and collect its comments and cost.
//!
//! Composes the pass prompt deterministically (pass_contract.md -> the
//! activated personas' L1 index -> the review input) and hands it to a
//! headless agent on stdin.

use crate::skillenv::{guidelines_root, skill_dir, PERSONAS};
use crate::util::die;
use regex::Regex;
use serde_json::{json, Value};
use std::io::Write;

fn noise_re() -> Regex {
    Regex::new(r"^\[claude-code:[^\]]*\]").unwrap()
}

/// Read a file with UTF-8 lossy decoding; die when it is missing.
fn read_or_die(path: &std::path::Path) -> String {
    std::fs::read(path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_else(|e| die(&format!("error: read {}: {}", path.display(), e)))
}

pub fn build_prompt(
    input_path: &str,
    personas: &[(&'static str, &'static str)],
    checks: &str,
) -> String {
    let root = guidelines_root();
    let skill = skill_dir();
    let mut parts: Vec<String> = vec![
        read_or_die(&skill.join("pass_contract.md")),
        "\n".to_string(),
        "---".to_string(),
        "\n".to_string(),
    ];
    for (name, rel) in personas {
        // The table stores paths under docs/src/guidelines/; the root may be
        // overridden, so keep only the persona-relative suffix.
        let suffix = rel
            .split_once("docs/src/guidelines/")
            .map(|(_, path)| path)
            .unwrap_or(rel);
        let index = std::path::Path::new(&root).join(suffix);
        parts.push(format!("# Guideline index: {}", name));
        parts.push("\n".to_string());
        parts.push(read_or_die(&index));
        parts.push("\n".to_string());
    }
    // os.path.abspath without symlink resolution.
    let abs_root = if std::path::Path::new(&root).is_absolute() {
        root.clone()
    } else {
        std::env::current_dir()
            .unwrap_or_default()
            .join(&root)
            .to_string_lossy()
            .into_owned()
    };
    parts.extend([
        "---".to_string(),
        "# Deterministic checks".to_string(),
        "Use these results as review context. Do not duplicate findings already reported by checks."
            .to_string(),
        "```json".to_string(),
        checks.to_string(),
        "```".to_string(),
        String::new(),
        format!("Guideline root: {}", abs_root),
        "Links in an index are relative to its own persona directory.".to_string(),
        "Open a topic file only on a suspected violation, and read only that rule's section."
            .to_string(),
        String::new(),
        "The working tree is NOT checked out at the reviewed revision.".to_string(),
        "Review the REVIEW INPUT as given; do not run git commands.".to_string(),
        String::new(),
        read_or_die(std::path::Path::new(input_path)),
    ]);
    parts.join("\n")
}

fn strip_noise(text: &str) -> String {
    let re = noise_re();
    text.lines()
        .filter(|l| !re.is_match(l))
        .collect::<Vec<_>>()
        .join("\n")
}

fn extract_json(text: &str) -> Option<&str> {
    let start = text.find('[')?;
    let end = text.rfind(']')?;
    if end < start {
        return None;
    }
    Some(&text[start..=end])
}

/// Escape line breaks that appear inside JSON string literals. A line break
/// outside a string is structural whitespace and is left alone; one inside a
/// string is invalid JSON and becomes the two characters `\n`.
fn escape_raw_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in text.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            if ch == '\n' {
                out.push_str("\\n");
                continue;
            }
            if ch == '\r' {
                out.push_str("\\r");
                continue;
            }
        } else if ch == '"' {
            in_string = true;
        }
        out.push(ch);
    }
    out
}

/// Recover a JSON document in which the model left a quote inside a string
/// literal unescaped, as in `"target_arch != "riscv32""`. Such a quote ends
/// the string early and the parser fails at the token that follows it.
///
/// The repair uses the parser's own error position: a quote that the parser
/// treated as a terminator, but that is followed by a character which cannot
/// legally follow a terminator (anything but `,` `}` `]` `:` or whitespace),
/// is content and gets escaped. Each round fixes one quote and re-parses, so
/// several occurrences are handled; a bound keeps a hopeless document from
/// spinning. Returns the first error when no repair helps.
fn repair_unescaped_quotes(text: &str) -> Result<Value, serde_json::Error> {
    let mut candidate = text.to_owned();
    for _ in 0..64 {
        match serde_json::from_str(&candidate) {
            Ok(v) => return Ok(v),
            Err(error) => {
                let Some(offset) = error_offset(&candidate, &error) else {
                    return Err(error);
                };
                let Some(fix) = find_early_terminator(&candidate, offset) else {
                    return Err(error);
                };
                candidate.insert(fix, '\\');
            }
        }
    }
    serde_json::from_str(&candidate)
}

/// Byte offset of a serde_json error, computed from its line and column.
fn error_offset(text: &str, error: &serde_json::Error) -> Option<usize> {
    let line = error.line().checked_sub(1)?;
    let column = error.column().checked_sub(1)?;
    let start = text
        .lines()
        .nth(line)
        .map(|l| l.as_ptr() as usize - text.as_ptr() as usize)?;
    let line_text = text.get(start..)?;
    let mut offset = 0;
    for (i, _) in line_text.char_indices().take(column) {
        offset = i + line_text[i..].chars().next().map_or(1, char::len_utf8);
    }
    Some((start + offset).min(text.len()))
}

/// The latest `"` before `offset` that is inside a string and is followed by
/// something other than a structural character. Scanning backwards keeps the
/// first such quote in document order irrelevant; what matters is the one the
/// parser actually tripped on, which is the last one before the error.
fn find_early_terminator(text: &str, offset: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = offset;
    let mut in_string = false;
    let mut escaped = false;
    // Walk from the start to know the quote state at every position.
    let mut states = Vec::with_capacity(bytes.len());
    for &b in bytes {
        states.push(in_string);
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else if b == b'"' {
            in_string = true;
        }
    }
    while i > 0 {
        i -= 1;
        if bytes[i] != b'"' || !states[i] || (i > 0 && bytes[i - 1] == b'\\') {
            continue;
        }
        match bytes.get(i + 1) {
            Some(b',') | Some(b'}') | Some(b']') | Some(b':') => continue,
            Some(b) if b.is_ascii_whitespace() => continue,
            _ => return Some(i),
        }
    }
    None
}

/// A `std::process::Output` stand-in so pipe and file stdio paths share code.
struct AgentOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Default path: piped stdio; the prompt is far larger than a pipe buffer,
/// so feed stdin on a writer thread.
fn run_with_pipes(child: &mut std::process::Command, prompt: &str) -> AgentOutput {
    let mut child = child
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| {
            die(&format!(
                "error: cannot run `{}`: {}",
                child.get_program().to_string_lossy(),
                e
            ))
        });
    let mut stdin = child.stdin.take().unwrap();
    let prompt = prompt.to_string();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(prompt.as_bytes());
    });
    let out = child
        .wait_with_output()
        .unwrap_or_else(|e| die(&format!("error: {}", e)));
    let _ = writer.join();
    AgentOutput {
        status: out.status,
        stdout: out.stdout,
        stderr: out.stderr,
    }
}

/// Sandboxed fallback (RCR_STDIO=file): all three streams go through temp
/// files, which sidesteps pipe-based confinement of spawned agents.
fn run_with_file_stdio(child: &mut std::process::Command, prompt: &str) -> AgentOutput {
    let dir = std::env::temp_dir();
    let tag = format!("rcr-agent-{}", std::process::id());
    let in_path = dir.join(format!("{}.in", tag));
    let out_path = dir.join(format!("{}.out", tag));
    let err_path = dir.join(format!("{}.err", tag));
    std::fs::write(&in_path, prompt)
        .unwrap_or_else(|e| die(&format!("error: write {}: {}", in_path.display(), e)));
    let status = {
        let fin = std::fs::File::open(&in_path)
            .unwrap_or_else(|e| die(&format!("error: open {}: {}", in_path.display(), e)));
        let fout = std::fs::File::create(&out_path)
            .unwrap_or_else(|e| die(&format!("error: create {}: {}", out_path.display(), e)));
        let ferr = std::fs::File::create(&err_path)
            .unwrap_or_else(|e| die(&format!("error: create {}: {}", err_path.display(), e)));
        let mut child = child
            .stdin(fin)
            .stdout(fout)
            .stderr(ferr)
            .spawn()
            .unwrap_or_else(|e| {
                die(&format!(
                    "error: cannot run `{}`: {}",
                    child.get_program().to_string_lossy(),
                    e
                ))
            });
        child
            .wait()
            .unwrap_or_else(|e| die(&format!("error: {}", e)))
    };
    let stdout = std::fs::read(&out_path).unwrap_or_default();
    let stderr = std::fs::read(&err_path).unwrap_or_default();
    let _ = std::fs::remove_file(&in_path);
    let _ = std::fs::remove_file(&out_path);
    let _ = std::fs::remove_file(&err_path);
    AgentOutput {
        status,
        stdout,
        stderr,
    }
}

/// Run the agent; return (answer text, usage envelope or None).
fn run_agent(prompt: &str, agent: &str) -> (String, Option<Value>) {
    let mut cmd: Vec<String> = Vec::new();
    let mut child_env: Vec<(String, String)> = Vec::new();
    match agent {
        "claude" => {
            cmd.extend(
                [
                    "claude",
                    "-p",
                    "--output-format",
                    "json",
                    "--allowedTools",
                    "Read,Write",
                    "--permission-mode",
                    "acceptEdits",
                ]
                .iter()
                .map(|s| s.to_string()),
            );
            // Pin a model per pass with RCR_MODEL.
            if let Ok(m) = std::env::var("RCR_MODEL") {
                cmd.push("--model".to_string());
                cmd.push(m);
            }
        }
        "codex" => {
            // Codex reads the prompt from stdin when the prompt argument is "-".
            // --json emits JSONL events; usage arrives on "turn.completed".
            cmd.extend(
                [
                    "codex",
                    "exec",
                    "--json",
                    "-s",
                    "read-only",
                    "--skip-git-repo-check",
                ]
                .iter()
                .map(|s| s.to_string()),
            );
            if let Ok(m) = std::env::var("RCR_MODEL") {
                cmd.push("--model".to_string());
                cmd.push(m);
            }
            cmd.push("-".to_string());
        }
        "dsh" => {
            // dsh headless reads the prompt from stdin with "-" and answers on
            // stdout; --json emits run events whose step_end carries usage.
            // Route through the cc-switch gateway unless the caller overrode it.
            for (k, v) in [
                ("DEEPSEEK_API_KEY", "not-needed"),
                ("DEEPSEEK_BASE_URL", "http://127.0.0.1:15721"),
            ] {
                if std::env::var_os(k).is_none() {
                    child_env.push((k.to_string(), v.to_string()));
                }
            }
            let dsh = std::env::var("RCR_DSH_BIN").unwrap_or_else(|_| "dsh".to_string());
            // .cmd launchers cannot be spawned directly on Windows; go through cmd /C.
            if dsh.to_ascii_lowercase().ends_with(".cmd")
                || dsh.to_ascii_lowercase().ends_with(".bat")
            {
                cmd.push("cmd".to_string());
                cmd.push("/C".to_string());
            }
            cmd.push(dsh);
            cmd.extend(
                ["--profile", "headless", "--json"]
                    .iter()
                    .map(|s| s.to_string()),
            );
            if let Ok(p) = std::env::var("RCR_DSH_PATCH") {
                cmd.push("--patch".to_string());
                cmd.push(p);
            }
            cmd.push("-".to_string());
        }
        "pi" => {
            // Pi (https://pi.dev) is a command-line coding agent. In print mode
            // it reads the review prompt from stdin, sends it to the configured
            // model, and emits the response and usage as JSONL events.
            // The review pass enables only read-only tools.
            let pi = std::env::var("RCR_PI_BIN").unwrap_or_else(|_| "pi".to_string());
            // .cmd launchers cannot be spawned directly on Windows; go through cmd /C.
            if pi.to_ascii_lowercase().ends_with(".cmd")
                || pi.to_ascii_lowercase().ends_with(".bat")
            {
                cmd.push("cmd".to_string());
                cmd.push("/C".to_string());
            }
            cmd.push(pi);
            cmd.extend(
                [
                    "-p",
                    "--mode",
                    "json",
                    "--no-session",
                    "--no-skills",
                    "--no-extensions",
                    "--no-mcp",
                    "--no-prompt-templates",
                    "--no-themes",
                    "--no-context-files",
                    "--tools",
                    "read,grep,find,ls",
                ]
                .iter()
                .map(|s| s.to_string()),
            );
            // Pin the model per pass with RCR_MODEL as provider/model. The
            // provider is named explicitly: a bare pattern such as
            // deepseek/deepseek-chat also matches an OpenRouter model id, and
            // pi would then look for that provider's credential.
            if let Ok(m) = std::env::var("RCR_MODEL") {
                match m.split_once('/') {
                    Some((provider, model)) => {
                        cmd.push("--provider".to_string());
                        cmd.push(provider.to_string());
                        cmd.push("--model".to_string());
                        cmd.push(model.to_string());
                    }
                    None => {
                        cmd.push("--model".to_string());
                        cmd.push(m);
                    }
                }
            }
            if let Ok(t) = std::env::var("RCR_THINKING") {
                cmd.push("--thinking".to_string());
                cmd.push(t);
            }
            // No message argument: with piped stdin and -p, pi reads the prompt
            // from stdin. pi exits 0 even when the model call fails, so the
            // event stream, not the exit status, decides whether a pass ran.
        }
        _ => match std::env::var("RCR_AGENT_CMD") {
            Ok(c) => cmd = c.split_whitespace().map(str::to_string).collect(),
            Err(_) => {
                die("error: no agent command; set RCR_AGENT_CMD or use --agent claude|codex|dsh|pi")
            }
        },
    }

    let mut child = std::process::Command::new(&cmd[0]);
    child.args(&cmd[1..]).envs(child_env);

    // Pipes are the default, but some sandboxes deny file writes to processes
    // reached through piped stdio; RCR_STDIO=file routes all three streams
    // through temp files instead.
    let out = if std::env::var("RCR_STDIO").ok().as_deref() == Some("file") {
        run_with_file_stdio(&mut child, prompt)
    } else {
        run_with_pipes(&mut child, prompt)
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = if err.trim().is_empty() {
            String::from_utf8_lossy(&out.stdout).into_owned()
        } else {
            err.trim().to_string()
        };
        die(&format!("error: {}\n{}", cmd.join(" "), err));
    }

    let text = strip_noise(&String::from_utf8_lossy(&out.stdout))
        .trim()
        .to_string();
    match agent {
        // Claude prints one JSON envelope; the answer is in "result".
        "claude" => {
            let env: Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(_) => return (text, None),
            };
            let usage = json!({
                "total_cost_usd": env.get("total_cost_usd").cloned().unwrap_or(Value::Null),
                "duration_api_ms": env.get("duration_api_ms").cloned().unwrap_or(Value::Null),
                "num_turns": env.get("num_turns").cloned().unwrap_or(Value::Null),
                "session_id": env.get("session_id").cloned().unwrap_or(Value::Null),
                "usage": env.get("usage").cloned().unwrap_or(Value::Null),
                "model_usage": env.get("modelUsage").cloned().unwrap_or(Value::Null),
            });
            let result = env
                .get("result")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            (result, Some(usage))
        }
        // Codex --json prints JSONL events; the final agent_message is the
        // answer, and each turn.completed carries its usage.
        "codex" => {
            let mut answer = String::new();
            let mut usage = json!({
                "input_tokens": 0i64,
                "cache_creation_input_tokens": 0i64,
                "cache_read_input_tokens": 0i64,
                "output_tokens": 0i64,
                "reasoning_output_tokens": 0i64,
            });
            let mut num_turns = 0i64;
            for line in text.lines() {
                let ev: Value = match serde_json::from_str(line) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                match ev.get("type").and_then(Value::as_str) {
                    Some("item.completed") => {
                        if ev["item"]["type"] == "agent_message" {
                            if let Some(t) = ev
                                .get("item")
                                .and_then(|i| i.get("text"))
                                .and_then(Value::as_str)
                            {
                                answer = t.to_string();
                            }
                        }
                    }
                    Some("turn.completed") => {
                        num_turns += 1;
                        let u = ev.get("usage").cloned().unwrap_or(Value::Null);
                        for (dst, src) in [
                            ("input_tokens", "input_tokens"),
                            ("cache_creation_input_tokens", "cache_write_input_tokens"),
                            ("cache_read_input_tokens", "cached_input_tokens"),
                            ("output_tokens", "output_tokens"),
                            ("reasoning_output_tokens", "reasoning_output_tokens"),
                        ] {
                            let add = u.get(src).and_then(Value::as_i64).unwrap_or(0);
                            if let Some(cur) = usage.get_mut(dst).and_then(|v| v.as_i64()) {
                                usage[dst] = json!(cur + add);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if answer.is_empty() {
                return (text, None);
            }
            let envelope = json!({
                "usage": usage,
                "num_turns": num_turns,
                "session_id": Value::Null,
                "agent": "codex",
            });
            (answer, Some(envelope))
        }
        // dsh --json prints run events; "text" events are the answer chunks and
        // step_end statuses carry per-step usage.
        "dsh" => {
            let mut chunks: Vec<String> = Vec::new();
            let mut usage = json!({
                "input_tokens": 0i64,
                "cache_creation_input_tokens": 0i64,
                "cache_read_input_tokens": 0i64,
                "output_tokens": 0i64,
            });
            let mut session_id = Value::Null;
            let mut num_turns = 0i64;
            for line in text.lines() {
                let ev: Value = match serde_json::from_str(line) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                match ev.get("type").and_then(Value::as_str) {
                    Some("session") => {
                        session_id = ev.get("sessionId").cloned().unwrap_or(Value::Null);
                    }
                    Some("text") => {
                        if let Some(t) = ev.get("text").and_then(Value::as_str) {
                            chunks.push(t.to_string());
                        }
                    }
                    Some("status")
                        if ev.get("phase").and_then(Value::as_str) == Some("step_end") =>
                    {
                        num_turns += 1;
                        let u = ev.get("usage").cloned().unwrap_or(Value::Null);
                        for (dst, src) in [
                            ("input_tokens", "inputTokens"),
                            ("cache_read_input_tokens", "cacheReadTokens"),
                            ("output_tokens", "outputTokens"),
                        ] {
                            let add = u.get(src).and_then(Value::as_i64).unwrap_or(0);
                            if let Some(cur) = usage.get_mut(dst).and_then(|v| v.as_i64()) {
                                usage[dst] = json!(cur + add);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if chunks.is_empty() {
                return (text, None);
            }
            let envelope = json!({
                "usage": usage,
                "num_turns": num_turns,
                "session_id": session_id,
                "agent": "dsh",
            });
            (chunks.join(""), Some(envelope))
        }
        "pi" => {
            let (answer, usage, error) = parse_pi_output(&text);
            if let Some(e) = error {
                die(&format!("error: {}\n{}", cmd.join(" "), e));
            }
            (answer, usage)
        }
        _ => (text, None),
    }
}

/// Parse `pi -p --mode json` output. Returns the final assistant text, a
/// usage envelope, and the final error message when the run did not complete.
///
/// Events (one JSON object per line). Only the last assistant `message_end`
/// is the answer: with tools enabled, earlier assistant messages narrate tool
/// calls, and their text must not reach `extract_json`. Usage is summed over
/// every assistant message; each carries `usage` {input, output, cacheRead,
/// cacheWrite, totalTokens} and `cost.total`. A `stopReason` of `error` or
/// an `auto_retry_end` with `success: false` means the run did not finish.
pub fn parse_pi_output(text: &str) -> (String, Option<Value>, Option<String>) {
    let mut answer = String::new();
    let mut usage = json!({
        "input_tokens": 0i64,
        "cache_creation_input_tokens": 0i64,
        "cache_read_input_tokens": 0i64,
        "output_tokens": 0i64,
    });
    let mut cost_total = 0.0f64;
    let mut session_id = Value::Null;
    let mut model = Value::Null;
    let mut num_turns = 0i64;
    let mut error: Option<String> = None;
    for line in text.lines() {
        let ev: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        match ev.get("type").and_then(Value::as_str) {
            Some("session") => {
                session_id = ev.get("id").cloned().unwrap_or(Value::Null);
            }
            Some("message_end") if ev["message"]["role"] == "assistant" => {
                let message = &ev["message"];
                num_turns += 1;
                let mut text = String::new();
                if let Some(items) = message.get("content").and_then(Value::as_array) {
                    for item in items {
                        if item["type"] == "text" {
                            if let Some(t) = item.get("text").and_then(Value::as_str) {
                                text.push_str(t);
                            }
                        }
                    }
                }
                // The last assistant message is the answer; overwrite earlier ones.
                answer = text;
                let u = &message["usage"];
                for (dst, src) in [
                    ("input_tokens", "input"),
                    ("cache_creation_input_tokens", "cacheWrite"),
                    ("cache_read_input_tokens", "cacheRead"),
                    ("output_tokens", "output"),
                ] {
                    let add = u.get(src).and_then(Value::as_i64).unwrap_or(0);
                    if let Some(cur) = usage.get_mut(dst).and_then(|v| v.as_i64()) {
                        usage[dst] = json!(cur + add);
                    }
                }
                cost_total += u["cost"]["total"].as_f64().unwrap_or(0.0);
                if model.is_null() && message.get("provider").is_some() {
                    model = json!({
                        "provider": message.get("provider").cloned().unwrap_or(Value::Null),
                        "model": message.get("model").cloned().unwrap_or(Value::Null),
                    });
                }
                if message.get("stopReason").and_then(Value::as_str) == Some("error") {
                    error = Some(
                        message
                            .get("errorMessage")
                            .and_then(Value::as_str)
                            .unwrap_or("pi reported stopReason=error")
                            .to_string(),
                    );
                }
            }
            Some("auto_retry_end") if ev.get("success") == Some(&Value::Bool(false)) => {
                error = Some(
                    ev.get("finalError")
                        .and_then(Value::as_str)
                        .unwrap_or("pi gave up retrying")
                        .to_string(),
                );
            }
            _ => {}
        }
    }
    if error.is_none() && answer.trim().is_empty() {
        error = Some("pi returned no assistant text".to_string());
    }
    let envelope = json!({
        "usage": usage,
        "total_cost_usd": cost_total,
        "num_turns": num_turns,
        "session_id": session_id,
        "model": model,
        "agent": "pi",
    });
    (answer, Some(envelope), error)
}

fn py_num(v: Option<&Value>) -> String {
    match v {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => "None".to_string(),
    }
}

pub fn pass_main(argv: &[String]) -> i32 {
    let mut checks_path = None;
    let mut agent = "claude".to_string();
    let mut wanted: Vec<String> = Vec::new();
    let mut rest: Vec<String> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        if argv[i] == "--checks" {
            checks_path = Some(
                argv.get(i + 1)
                    .unwrap_or_else(|| die("error: --checks requires a report path"))
                    .clone(),
            );
            i += 2;
        } else if argv[i] == "--agent" {
            agent = argv[i + 1].clone();
            i += 2;
        } else if argv[i] == "--persona" {
            wanted.push(argv[i + 1].clone());
            i += 2;
        } else {
            rest.push(argv[i].clone());
            i += 1;
        }
    }
    if rest.len() != 2 {
        die("usage: run-pass <review-input> <comments.json> --checks <checks.json> [--persona NAME ...]");
    }
    let (input_path, dest) = (&rest[0], &rest[1]);
    let checks_path = checks_path
        .unwrap_or_else(|| die("error: run checks first and pass --checks <checks.json>"));
    let checks = crate::checks::read_for_review(&checks_path)
        .unwrap_or_else(|error| die(&format!("error: {error:#}")));

    let personas: Vec<(&'static str, &'static str)> = PERSONAS
        .iter()
        .filter(|(n, _)| wanted.is_empty() || wanted.iter().any(|w| w.as_str() == *n))
        .copied()
        .collect();

    let prompt = build_prompt(input_path, &personas, &checks);
    let (answer, usage) = run_agent(&prompt, &agent);

    let body = match extract_json(&answer) {
        Some(b) => b,
        None => {
            let _ = std::fs::write(format!("{}.raw", dest), &answer);
            die(&format!(
                "error: the pass returned no JSON array; raw output in {}.raw",
                dest
            ));
        }
    };
    let comments: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        // Models sometimes leave a quote inside a string unescaped, or break a
        // string across lines; both are invalid JSON. Repair what the error
        // position points at and retry before giving up.
        Err(e) => match repair_unescaped_quotes(body) {
            Ok(v) => v,
            Err(_) => match serde_json::from_str(&escape_raw_newlines(body)) {
                Ok(v) => v,
                Err(_) => {
                    let _ = std::fs::write(format!("{}.raw", dest), &answer);
                    die(&format!(
                        "error: invalid JSON: {}; raw output in {}.raw",
                        e, dest
                    ));
                }
            },
        },
    };

    let n = comments.as_array().map(|a| a.len()).unwrap_or(0);
    std::fs::write(
        dest,
        serde_json::to_string_pretty(&comments).unwrap() + "\n",
    )
    .unwrap_or_else(|e| die(&format!("error: write {}: {}", dest, e)));

    if let Some(mut u) = usage {
        u["personas"] = json!(personas
            .iter()
            .map(|(n, _)| n.to_string())
            .collect::<Vec<_>>());
        std::fs::write(
            format!("{}.usage.json", dest),
            serde_json::to_string_pretty(&u).unwrap() + "\n",
        )
        .unwrap_or_else(|e| die(&format!("error: write usage: {}", e)));
        let tokens = &u["usage"];
        let cost = u["total_cost_usd"].as_f64().unwrap_or(0.0);
        println!(
            "{}: {} comments  |  in={} out={} cache_read={} cost=${:.4}",
            dest,
            n,
            py_num(tokens.get("input_tokens")),
            py_num(tokens.get("output_tokens")),
            py_num(tokens.get("cache_read_input_tokens")),
            cost,
        );
    } else {
        println!("{}: {} comments", dest, n);
    }
    0
}

#[cfg(test)]
mod quote_repair_tests {
    use super::repair_unescaped_quotes;

    // The real output of the first firmware review, kept verbatim: the model
    // wrote `target_arch != "riscv32"` inside a string. Regression guard for
    // the exact shape that failed in CI.
    #[test]
    fn repairs_the_recorded_firmware_review_output() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/unescaped-quote-in-string.json");
        let raw = std::fs::read_to_string(&path).expect("fixture");
        assert!(serde_json::from_str::<serde_json::Value>(&raw).is_err());
        let v = repair_unescaped_quotes(&raw).expect("the recorded output must repair");
        let comments = v.as_array().expect("array");
        assert_eq!(comments.len(), 1);
        assert_eq!(
            comments[0]["file"],
            "firmware/prototyper/src/driver/platform/allwinner/v821/a27l2/device.rs"
        );
        assert_eq!(comments[0]["line"], 134);
        let problem = comments[0]["problem"].as_str().expect("problem");
        let q = char::from(34).to_string();
        let needle = format!("target_arch != {q}riscv32{q}");
        assert!(
            problem.contains(&needle),
            "quote kept verbatim: {}",
            problem
        );
        assert!(problem.contains("A27L2Cache"));
    }

    // The shape from the first failed firmware review: the model wrote
    // `target_arch != "riscv32"` inside a string without escaping the quotes.
    #[test]
    fn escapes_a_quote_that_ends_a_string_early() {
        let raw = concat!(
            "[{\"problem\":\"whenever target_arch != ",
            "\"",
            "riscv32",
            "\"",
            "; and `A27L2Cache`\",\"fix\":\"ok\"}]",
        );
        assert!(serde_json::from_str::<serde_json::Value>(raw).is_err());
        let v = repair_unescaped_quotes(raw).unwrap();
        let expected = concat!(
            "whenever target_arch != ",
            "\"",
            "riscv32",
            "\"",
            "; and `A27L2Cache`",
        );
        assert_eq!(v[0]["problem"], expected);
        assert_eq!(v[0]["fix"], "ok");
    }

    // Limitation: the heuristic looks at what follows a quote, and a quote
    // followed by whitespace is indistinguishable from a real terminator. Two
    // unescaped quotes in one string therefore defeat it; the error is kept
    // rather than guessed at. One occurrence, the shape seen in practice, is
    // handled by the test above.
    #[test]
    fn two_occurrences_in_one_string_are_not_guessed() {
        let raw = concat!(
            "[{\"a\":\"x ",
            "\"",
            "1",
            "\"",
            " y ",
            "\"",
            "2",
            "\"",
            " z\"}]",
        );
        assert!(repair_unescaped_quotes(raw).is_err());
    }

    // A valid document is returned unchanged.
    #[test]
    fn valid_document_is_unchanged() {
        // Escaped quotes in the input are left alone.
        let expected = serde_json::json!([
            {"a": concat!("say ", "\"", "hi", "\""), "b": 1},
        ])
        .to_string();
        let v = repair_unescaped_quotes(&expected).unwrap();
        assert_eq!(v[0]["a"], concat!("say ", "\"", "hi", "\""));
        assert_eq!(v[0]["b"], 1);
    }

    // Hopeless input reports the original error instead of looping.
    #[test]
    fn gives_up_on_unrepairable_input() {
        assert!(repair_unescaped_quotes("not json at all").is_err());
    }
}

#[cfg(test)]
mod newline_tests {
    use super::escape_raw_newlines;

    // Raw line break inside a string; structural newlines between members.
    #[test]
    fn escapes_line_breaks_only_inside_strings() {
        // Build the document at run time: no escape sequences in the source.
        // esc is the JSON escape for a line break (backslash + n).
        let esc = format!("{}n", "\\");
        let text = |s: &str| s.replace("<BR>", &esc);
        let expected = serde_json::json!([
            {"problem": text("line one<BR>line two"), "fix": "ok"},
            {"x": text(&format!("a<BR>{}quoted", "\"")), "y": "b"},
            {"z": text("line three<BR>line four")},
        ])
        .to_string();
        let raw = expected.replace(&esc, "\n");
        assert!(serde_json::from_str::<serde_json::Value>(&raw).is_err());
        let fixed = escape_raw_newlines(&raw);
        assert_eq!(fixed, expected);
        assert!(serde_json::from_str::<serde_json::Value>(&fixed).is_ok());
    }

    // Already-escaped newline: nothing to do.
    #[test]
    fn keeps_valid_json_unchanged() {
        let raw = r#"[{"a":"b","c":"d\n"}]"#;
        assert_eq!(escape_raw_newlines(raw), raw);
    }

    // An escaped quote does not end the string, so the newline after it is
    // still inside the string and must be escaped.
    #[test]
    fn an_escaped_quote_does_not_end_the_string() {
        let raw = [r#"[{"a":"say \"hi\""#, "\n", r#"next"}]"#].concat();
        let fixed = escape_raw_newlines(&raw);
        assert!(fixed.contains(r#"\nnext"#));
        assert!(serde_json::from_str::<serde_json::Value>(&fixed).is_ok());
    }
}

#[cfg(test)]
mod pi_tests {
    use super::parse_pi_output;

    const SESSION: &str = concat!(
        "{\"type\":\"session\",\"version\":3,\"id\":\"s-1\"}\n",
        "{\"type\":\"agent_start\"}\n",
        "{\"type\":\"agent_end\",\"messages\":[]}\n",
    );

    #[test]
    fn keeps_the_last_assistant_text_and_sums_usage() {
        let text = concat!(
            "{\"type\":\"session\",\"version\":3,\"id\":\"s-1\"}\n",
            "{\"type\":\"agent_start\"}\n",
            "{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"[]\"}],\"provider\":\"deepseek\",\"model\":\"deepseek-chat\",\"usage\":{\"input\":10,\"output\":2,\"cacheRead\":3,\"cacheWrite\":4,\"totalTokens\":19,\"cost\":{\"total\":0.5}},\"stopReason\":\"stop\"}}\n",
            "{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\" trailing\"}],\"provider\":\"deepseek\",\"model\":\"deepseek-chat\",\"usage\":{\"input\":1,\"output\":1,\"cacheRead\":0,\"cacheWrite\":0,\"totalTokens\":2,\"cost\":{\"total\":0.25}},\"stopReason\":\"stop\"}}\n",
            "{\"type\":\"agent_end\",\"messages\":[]}\n",
        );
        let (answer, usage, error) = parse_pi_output(text);
        assert_eq!(error, None);
        assert_eq!(answer, " trailing");
        let usage = usage.expect("envelope");
        assert_eq!(usage["usage"]["input_tokens"], 11);
        assert_eq!(usage["usage"]["output_tokens"], 3);
        assert_eq!(usage["usage"]["cache_read_input_tokens"], 3);
        assert_eq!(usage["usage"]["cache_creation_input_tokens"], 4);
        assert_eq!(usage["total_cost_usd"], 0.75);
        assert_eq!(usage["num_turns"], 2);
        assert_eq!(usage["session_id"], "s-1");
        assert_eq!(usage["agent"], "pi");
        assert_eq!(usage["model"]["model"], "deepseek-chat");
    }

    #[test]
    fn reports_an_error_stop_reason() {
        let text = concat!(
            "{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[],\"usage\":{\"input\":0,\"output\":0,\"cacheRead\":0,\"cacheWrite\":0,\"totalTokens\":0,\"cost\":{\"total\":0}},\"stopReason\":\"error\",\"errorMessage\":\"401 invalid api key\"}}\n",
            "{\"type\":\"auto_retry_end\",\"success\":false,\"finalError\":\"401 invalid api key\"}\n",
        );
        let (_, _, error) = parse_pi_output(text);
        assert_eq!(error.as_deref(), Some("401 invalid api key"));
    }

    #[test]
    fn no_assistant_message_is_an_error() {
        let (_, _, error) = parse_pi_output(SESSION);
        assert_eq!(error.as_deref(), Some("pi returned no assistant text"));
    }
}

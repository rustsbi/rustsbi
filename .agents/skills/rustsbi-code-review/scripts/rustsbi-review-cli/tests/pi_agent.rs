//! End-to-end `--agent pi`: the review CLI drives a stub `pi` that records
//! its argv and stdin, then replays a recorded JSONL session.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

const CLI: &str = env!("CARGO_BIN_EXE_rustsbi-review-cli");

const SESSION: &str = concat!(
    "{\"type\":\"session\",\"version\":3,\"id\":\"s-7\"}\n",
    // A tool-narrating message whose text contains brackets must not leak
    // into the answer.
    "{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Reading [the] index first.\"}],\"usage\":{\"input\":10,\"output\":5,\"cacheRead\":0,\"cacheWrite\":0,\"totalTokens\":15,\"cost\":{\"total\":0}},\"stopReason\":\"toolUse\"}}\n",
    "{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"[{\\\"file\\\":\\\"a.rs\\\",\\\"line\\\":1,\\\"persona\\\":\\\"development\\\",\\\"title\\\":\\\"x\\\",\\\"body\\\":\\\"y\\\"}]\"}],\"provider\":\"deepseek\",\"model\":\"deepseek-chat\",\"usage\":{\"input\":120,\"output\":30,\"cacheRead\":0,\"cacheWrite\":0,\"totalTokens\":150,\"cost\":{\"total\":0.001}},\"stopReason\":\"stop\"}}\n",
    "{\"type\":\"agent_end\",\"messages\":[]}\n",
);

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("pass_contract.md"),
        "Return a JSON comment array.\n",
    )
    .unwrap();
    for persona in ["maintainability", "development", "documentation"] {
        let path = root.join(format!("guidelines/for-{persona}"));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("README.md"), "Review the changed code.\n").unwrap();
    }
    std::fs::write(root.join("input.md"), "# REVIEW INPUT\nmode: files\n").unwrap();
    std::fs::write(
        root.join("checks.json"),
        r#"{"schema":1,"review_allowed":true,"overall":"passed","results":[]}"#,
    )
    .unwrap();
    dir
}

fn stub_pi(root: &std::path::Path, body: &str) {
    let pi = root.join("pi");
    std::fs::write(root.join("pi-session.jsonl"), body).unwrap();
    std::fs::write(
        &pi,
        r#"#!/bin/sh
printf '%s\n' "$@" > "$PI_ARGV"
cat > "$PI_STDIN"
cat pi-session.jsonl
"#,
    )
    .unwrap();
    std::fs::set_permissions(&pi, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn path_with(root: &std::path::Path) -> std::ffi::OsString {
    std::env::join_paths(
        std::iter::once(root.to_path_buf()).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )),
    )
    .unwrap()
}

#[test]
fn pi_pass_runs_print_mode_read_only_and_records_usage() {
    let dir = fixture();
    let root = dir.path();
    stub_pi(root, SESSION);
    let output = Command::new(CLI)
        .current_dir(root)
        .args([
            "run-pass",
            "input.md",
            "comments.json",
            "--checks",
            "checks.json",
            "--agent",
            "pi",
        ])
        .env("PATH", path_with(root))
        .env("RCR_SKILL_HOME", root)
        .env("RCR_GUIDELINES_ROOT", root.join("guidelines"))
        .env("RCR_MODEL", "deepseek/deepseek-chat")
        .env("PI_ARGV", root.join("argv.txt"))
        .env("PI_STDIN", root.join("stdin.txt"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let argv = std::fs::read_to_string(root.join("argv.txt")).unwrap();
    for flag in [
        "-p",
        "--mode",
        "json",
        "--no-session",
        "--no-skills",
        "--no-extensions",
        "--tools",
        "read,grep,find,ls",
        "--provider",
        "deepseek",
        "--model",
        "deepseek-chat",
    ] {
        assert!(argv.lines().any(|a| a == flag), "argv lacks {flag}: {argv}");
    }
    assert!(argv
        .lines()
        .all(|a| a != "edit" && a != "write" && a != "bash"));
    assert!(
        argv.lines().all(|a| a != "-"),
        "a message argument would shadow stdin"
    );
    let stdin = std::fs::read_to_string(root.join("stdin.txt")).unwrap();
    assert!(stdin.contains("# REVIEW INPUT"));
    let comments: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("comments.json")).unwrap()).unwrap();
    assert_eq!(comments[0]["file"], "a.rs");
    let usage: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("comments.json.usage.json")).unwrap())
            .unwrap();
    assert_eq!(usage["agent"], "pi");
    assert_eq!(usage["usage"]["input_tokens"], 130);
    assert_eq!(usage["usage"]["output_tokens"], 35);
    assert_eq!(usage["model"]["model"], "deepseek-chat");
    assert_eq!(usage["personas"].as_array().unwrap().len(), 3);
}

#[test]
fn pi_pass_fails_loudly_on_an_error_stop() {
    let dir = fixture();
    let root = dir.path();
    let failed = concat!(
        "{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[],\"usage\":{\"input\":0,\"output\":0,\"cacheRead\":0,\"cacheWrite\":0,\"totalTokens\":0,\"cost\":{\"total\":0}},\"stopReason\":\"error\",\"errorMessage\":\"401 invalid api key\"}}\n",
        "{\"type\":\"auto_retry_end\",\"success\":false,\"finalError\":\"401 invalid api key\"}\n",
    );
    stub_pi(root, failed);
    let output = Command::new(CLI)
        .current_dir(root)
        .args([
            "run-pass",
            "input.md",
            "comments.json",
            "--checks",
            "checks.json",
            "--agent",
            "pi",
        ])
        .env("PATH", path_with(root))
        .env("RCR_SKILL_HOME", root)
        .env("RCR_GUIDELINES_ROOT", root.join("guidelines"))
        .env("PI_ARGV", root.join("argv.txt"))
        .env("PI_STDIN", root.join("stdin.txt"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("401 invalid api key"), "{error}");
    assert!(!root.join("comments.json").exists());
}

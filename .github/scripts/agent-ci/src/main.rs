// SPDX-License-Identifier: MulanPSL-2.0

mod review;
mod triage;

use anyhow::{anyhow, ensure, Context, Result};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    process::{Command, Stdio},
    sync::LazyLock,
};

struct Args(BTreeMap<String, String>);

impl Args {
    fn parse(raw: impl Iterator<Item = String>, keys: &[&str]) -> Result<Self> {
        let mut raw = raw;
        let mut values = BTreeMap::new();
        while let Some(arg) = raw.next() {
            let key = arg.strip_prefix("--").unwrap_or_default();
            ensure!(keys.contains(&key), "unknown argument: {arg}");
            let value = raw
                .next()
                .with_context(|| format!("missing value for {arg}"))?;
            ensure!(
                values.insert(key.to_owned(), value).is_none(),
                "duplicate argument: {arg}"
            );
        }
        for key in keys {
            ensure!(values.contains_key(*key), "missing argument: --{key}");
        }
        Ok(Self(values))
    }

    fn get(&self, key: &str) -> &str {
        &self.0[key]
    }
}

fn read_json(path: &str) -> Result<Value> {
    serde_json::from_slice(&fs::read(path).with_context(|| format!("read {path}"))?)
        .with_context(|| format!("parse {path}"))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn required<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("missing text field: {key}"))
}

fn short(value: &str, length: usize) -> String {
    value.chars().take(length).collect()
}

fn neutralise(text: &str) -> String {
    static COMMENTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").unwrap());
    static MENTIONS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"@[A-Za-z0-9][A-Za-z0-9_/-]*").unwrap());
    MENTIONS
        .replace_all(
            &COMMENTS.replace_all(text, ""),
            |captures: &regex::Captures<'_>| captures[0].replacen('@', "&#64;", 1),
        )
        .into_owned()
}

fn api(method: &str, endpoint: &str, body: Option<Value>) -> Result<Value> {
    let mut gh = Command::new("gh");
    gh.args(["api", "-X", method]);
    if body.is_some() {
        gh.args(["--input", "-"]).stdin(Stdio::piped());
    }
    let mut child = gh
        .arg(endpoint)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start gh api")?;
    let written = if let Some(body) = body {
        let mut stdin = child.stdin.take().context("open gh input")?;
        stdin.write_all(body.to_string().as_bytes())
    } else {
        Ok(())
    };
    let output = child.wait_with_output().context("wait for gh api")?;
    ensure!(
        output.status.success(),
        "gh api {method} {endpoint}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    written.context("write gh api body")?;
    if output.stdout.is_empty() {
        Ok(Value::Null)
    } else {
        serde_json::from_slice(&output.stdout).with_context(|| format!("decode gh api {endpoint}"))
    }
}

fn current_login() -> Result<String> {
    if let Ok(login) = env::var("AGENT_LOGIN") {
        if !login.is_empty() {
            return Ok(login);
        }
    }
    match api("GET", "user", None) {
        Ok(user) => Ok(required(&user, "login")?.to_owned()),
        Err(error)
            if env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
                && error
                    .to_string()
                    .contains("Resource not accessible by integration") =>
        {
            Ok("github-actions[bot]".to_owned())
        }
        Err(error) => Err(error),
    }
}

fn issue_comments(repo: &str, number: u64, login: &str) -> Result<Vec<Value>> {
    let comments = api(
        "GET",
        &format!("repos/{repo}/issues/{number}/comments?per_page=100"),
        None,
    )?;
    Ok(comments
        .as_array()
        .context("expected an array of issue comments")?
        .iter()
        .filter(|comment| comment["user"]["login"] == login)
        .cloned()
        .collect())
}

fn save_result(path: &str, value: &Value) -> Result<()> {
    if let Some(summary) = env::var_os("GITHUB_STEP_SUMMARY") {
        let mut summary = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(summary)?;
        for (key, value) in value
            .as_object()
            .context("expected an object for the result")?
        {
            let value = value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            writeln!(
                summary,
                "- {}: {}",
                key.replace('_', " "),
                value.replace(['\r', '\n'], " ")
            )?;
        }
    }
    fs::write(path, serde_json::to_vec_pretty(value)?).with_context(|| format!("write {path}"))?;
    println!("{value}");
    Ok(())
}

fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    let command = args.next().unwrap_or_default();
    let keys: &[&str] = match command.as_str() {
        "review" => &[
            "pr", "meta", "comments", "report", "checks", "out", "model", "mode",
        ],
        "blocked" => &["pr", "checks", "report", "out"],
        "issue-prompt" => &["run", "template", "log", "labels", "out"],
        "patch-prompt" => &["issue", "template", "out"],
        "patch-meta" => &["issue", "answer", "checks", "out", "commit"],
        "issue" => &["run", "analysis", "log", "labels", "out"],
        "patch" => &["issue", "meta", "checks-report", "out"],
        _ => return Err(anyhow!("usage: rustsbi-agent-ci <review|blocked|issue-prompt|issue|patch-prompt|patch-meta|patch> [--option value ...]")),
    };
    let args = Args::parse(args, keys)?;
    match command.as_str() {
        "review" | "blocked" => review::run(&command, &args),
        _ => triage::run(&command, &args),
    }
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

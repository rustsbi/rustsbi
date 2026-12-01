// SPDX-License-Identifier: MulanPSL-2.0

use std::borrow::Cow;
use std::collections::HashSet;
use std::env;
use std::fs;

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde_json::{json, Value};

use crate::{api, current_login, neutralise, read_json, required, save_result, text, Args};

const ISSUE_MARK: &str = "<!-- rustsbi-agent-issue";
const FENCE: &str = "```";

pub(crate) fn run(command: &str, a: &Args) -> Result<()> {
    match command {
        "issue-prompt" => issue_prompt(a),
        "issue" => post_issue(a),
        _ => bail!("unknown triage command: {command}"),
    }
}

fn read_text(path: &str) -> Result<String> {
    Ok(fs::read_to_string(path)
        .with_context(|| format!("read {path}"))?
        .replace("\r\n", "\n")
        .replace('\r', "\n"))
}

fn write_text(path: &str, contents: &str) -> Result<()> {
    fs::write(path, contents).with_context(|| format!("write {path}"))
}

fn tail(s: &str, count: usize) -> &str {
    s.char_indices()
        .rev()
        .nth(count)
        .map_or(s, |(i, ch)| &s[i + ch.len_utf8()..])
}

fn prefix(s: &str, count: usize) -> &str {
    s.char_indices().nth(count).map_or(s, |(i, _)| &s[..i])
}

fn array<'a>(value: &'a Value, key: &str) -> Result<&'a [Value]> {
    value[key]
        .as_array()
        .map(Vec::as_slice)
        .with_context(|| format!("missing or invalid {key} array"))
}

fn jobs(run: &Value) -> Result<Vec<&str>> {
    array(run, "jobs")?
        .iter()
        .map(|job| job.as_str().context("job name must be a string"))
        .collect()
}

fn number(value: &Value) -> Result<u64> {
    value["number"]
        .as_u64()
        .context("missing or invalid number")
}

fn render(mut template: String, fields: &[(&str, &str)]) -> String {
    for (name, value) in fields {
        template = template.replace(&format!("{{{{{name}}}}}"), value);
    }
    template
}

fn issue_prompt(a: &Args) -> Result<()> {
    let run = read_json(a.get("run"))?;
    let labels = read_text(a.get("labels"))?;
    let log_path = a.get("log");
    let bytes = fs::read(log_path).with_context(|| format!("read {log_path}"))?;
    let raw_log = String::from_utf8_lossy(&bytes)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let end = tail(&raw_log, 60_000);
    let log = if end.len() == raw_log.len() {
        raw_log
    } else {
        format!("... (truncated) ...\n{end}")
    };
    let prompt = render(
        read_text(a.get("template"))?,
        &[
            ("WORKFLOW", required(&run, "workflow_name")?),
            ("BRANCH", required(&run, "head_branch")?),
            ("SHA", required(&run, "head_sha")?),
            ("RUN_URL", required(&run, "url")?),
            ("JOBS", &jobs(&run)?.join(", ")),
            ("LABELS", labels.trim()),
            ("LOG", &log),
        ],
    );
    write_text(a.get("out"), &prompt)
}

fn extract_json(answer: &str, include_excerpt: bool) -> Result<Value> {
    let answer = Regex::new(r"(?s)<!--.*?-->")?.replace_all(answer, "");
    let mut answer = answer.trim();
    if answer.starts_with(FENCE) {
        answer = answer.split_once('\n').map_or("", |(_, rest)| rest);
        if let Some((rest, _)) = answer.rsplit_once(FENCE) {
            answer = rest;
        }
    }
    match (answer.find('{'), answer.rfind('}')) {
        (Some(start), Some(end)) if start <= end => {
            serde_json::from_str(&answer[start..=end]).context("the model returned invalid JSON")
        }
        _ if include_excerpt => bail!("the model returned no JSON object: {}", prefix(answer, 500)),
        _ => bail!("the model returned no JSON object"),
    }
}

fn field<'a>(value: &'a Value, key: &str, default: &'a str) -> Cow<'a, str> {
    match value.get(key) {
        None => Cow::Borrowed(default),
        Some(Value::String(s)) => Cow::Borrowed(s),
        Some(Value::Null) => Cow::Borrowed("None"),
        Some(Value::Bool(true)) => Cow::Borrowed("True"),
        Some(Value::Bool(false)) => Cow::Borrowed("False"),
        Some(other) => Cow::Owned(other.to_string()),
    }
}

fn repo() -> Result<String> {
    env::var("GITHUB_REPOSITORY").context("GITHUB_REPOSITORY is not set")
}

fn quote_query(s: &str) -> String {
    use std::fmt::Write as _;

    let mut encoded = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~/".contains(&b) {
            encoded.push(char::from(b));
        } else {
            write!(&mut encoded, "%{b:02X}").expect("writing to a String cannot fail");
        }
    }
    encoded
}

fn known_labels<'a>(analysis: &'a Value, labels: &str) -> Vec<&'a str> {
    let known: HashSet<_> = labels
        .split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    analysis["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|label| known.contains(label))
        .collect()
}

fn post_issue(a: &Args) -> Result<()> {
    let run = read_json(a.get("run"))?;
    let analysis = extract_json(&read_text(a.get("analysis"))?, false)?;
    let repo = repo()?;
    let workflow = required(&run, "workflow_name")?;
    let jobs = jobs(&run)?;
    let marker = format!(
        "{ISSUE_MARK} workflow=\"{workflow}\" jobs=\"{}\" -->",
        jobs.join(",")
    );
    for key in ["title", "summary", "cause", "fix"] {
        if field(&analysis, key, "").trim().is_empty() {
            bail!("the analysis lacks the field {key}");
        }
    }
    let label_file = read_text(a.get("labels"))?;
    let labels = known_labels(&analysis, &label_file);
    let url = required(&run, "url")?;
    let sha = prefix(required(&run, "head_sha")?, 12);
    let branch = required(&run, "head_branch")?;
    let jobs = jobs
        .iter()
        .map(|job| format!("`{job}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let log = read_text(a.get("log"))?;
    let body = [
        marker.clone(),
        format!("**Summary.** {}", neutralise(field(&analysis, "summary", "").trim())),
        String::new(),
        format!("**Failed run.** {url} on `{branch}` at `{sha}` ({workflow}; jobs: {jobs})."),
        String::new(),
        format!("**Cause.** {}", neutralise(field(&analysis, "cause", "").trim())),
        String::new(),
        format!("**Proposed fix.** {}", neutralise(field(&analysis, "fix", "").trim())),
        String::new(),
        "<details><summary>Failed log (tail)</summary>".into(),
        String::new(),
        format!("{FENCE}\n{}\n{FENCE}", tail(log.trim(), 6000)),
        "</details>".into(),
        String::new(),
        "Opened by the agent issue workflow. The analysis and the fix are a model's proposal and need a maintainer's confirmation.".into(),
    ].join("\n");
    // Search can return similar issues. Only an exact marker match is a repeat.
    let marker_terms = marker.trim_matches(['<', '!', '-', '>', ' ']).trim();
    let query = quote_query(&format!(
        "repo:{repo} is:issue is:open \"{marker_terms}\" in:body"
    ));
    let me = current_login()?;
    let hits = api("GET", &format!("search/issues?q={query}"), None)?;
    let existing = hits["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| text(item, "body").contains(&marker));
    let post = if let Some(existing) = existing {
        let endpoint = format!("repos/{repo}/issues/{}/comments", number(existing)?);
        let comment = format!("Still failing: {url} at `{sha}`.");
        let comments = api("GET", &format!("{endpoint}?per_page=100"), None)?;
        let already_posted = comments
            .as_array()
            .context("expected issue comments array")?
            .iter()
            .any(|c| text(&c["user"], "login") == me && text(c, "body").contains(&comment));
        if !already_posted {
            api("POST", &endpoint, Some(json!({"body": comment})))?;
        }
        json!({"issue_url": required(existing, "html_url")?, "action": "commented"})
    } else {
        let title = format!("[Bug]: {}", field(&analysis, "title", "").trim());
        let request = json!({"title": prefix(&title, 256), "body": body, "labels": labels});
        let issue = api("POST", &format!("repos/{repo}/issues"), Some(request))?;
        json!({"issue_url": required(&issue, "html_url")?, "action": "opened"})
    };
    save_result(a.get("out"), &post)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_bare_or_fenced_json() {
        let bare = r#"{"title":"t","labels":["C-bug"]}"#;
        let expected = json!({"title": "t", "labels": ["C-bug"]});
        for answer in [
            bare.to_owned(),
            format!("{FENCE}json\n{bare}\n{FENCE}"),
            format!("Here it is:\n{FENCE}json\n{bare}\n{FENCE}\ndone"),
        ] {
            assert_eq!(extract_json(&answer, false).unwrap(), expected);
        }
    }

    #[test]
    fn strips_html_comments_before_json_extraction() {
        assert_eq!(
            extract_json("<!-- { bad }\n -->{\"a\": 1}", false).unwrap(),
            json!({"a": 1})
        );
    }

    #[test]
    fn rejects_missing_or_invalid_json() {
        assert!(extract_json("no json here", false)
            .unwrap_err()
            .to_string()
            .contains("no JSON object"));
        assert!(extract_json("{not json}", false)
            .unwrap_err()
            .to_string()
            .contains("invalid JSON"));
    }

    #[test]
    fn limits_are_in_characters() {
        assert_eq!(prefix("a坏字", 2), "a坏");
        assert_eq!(tail("a坏字", 2), "坏字");
    }

    #[test]
    fn only_known_labels_are_kept_in_model_order() {
        let analysis = json!({"labels": ["C-bug", "unknown", "I-ci"]});
        assert_eq!(
            known_labels(&analysis, " I-ci, F-foo\nC-bug\n"),
            ["C-bug", "I-ci"]
        );
    }

    #[test]
    fn search_query_encodes_spaces_and_utf8() {
        assert_eq!(
            quote_query("repo:a/b \"字&x\""),
            "repo%3Aa/b%20%22%E5%AD%97%26x%22"
        );
    }
}

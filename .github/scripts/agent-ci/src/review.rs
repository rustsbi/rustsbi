// SPDX-License-Identifier: MulanPSL-2.0

use crate::{
    api, current_login, issue_comments, neutralise, read_json, required, save_result, short, text,
    Args,
};
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::BTreeMap, env, fs, process::Command, sync::LazyLock};

const MARKER: &str = "<!-- rustsbi-agent-review -->";
const OLD: &str = "Superseded by a later run on the same head.";
type Ranges = BTreeMap<String, Vec<(u64, u64)>>;

fn diff_ranges(diff: &str) -> Ranges {
    static HUNK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@").unwrap());
    let mut ranges: Ranges = BTreeMap::new();
    let mut path = None;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            path = None;
        } else if let Some(name) = line.strip_prefix("+++ ") {
            path = name.trim_end_matches('\t').strip_prefix("b/");
        } else if let (Some(path), Some(hunk)) = (path, HUNK.captures(line)) {
            let start = hunk[1].parse::<u64>().unwrap_or(0);
            let count = hunk
                .get(2)
                .map_or(1, |n| n.as_str().parse::<u64>().unwrap_or(0));
            if count > 0 && start > 0 {
                ranges
                    .entry(path.to_owned())
                    .or_default()
                    .push((start, start.saturating_add(count - 1)));
            }
        }
    }
    ranges
}

fn anchor(ranges: &Ranges, path: &str, line: u64) -> Option<u64> {
    ranges
        .get(path)?
        .iter()
        .map(|&(start, end)| line.clamp(start, end))
        .min_by_key(|&candidate| (candidate.abs_diff(line), candidate))
}

fn inline_body(comment: &Value) -> String {
    let severity = comment["severity"].as_str().unwrap_or("minor");
    let mut body = format!("**{}** ({severity})", text(comment, "grounding"));
    let gist = text(comment, "rule_gist").trim();
    if !gist.is_empty() {
        body.push_str(&format!(" — *{gist}*"));
    }
    body.push_str(&format!("\n\n{}", text(comment, "problem").trim()));
    let diff = text(comment, "diff").trim();
    if !diff.is_empty() {
        body.push_str(&format!("\n\n~~~diff\n{diff}\n~~~"));
    }
    let fix = text(comment, "fix").trim();
    if !fix.is_empty() {
        body.push_str(&format!("\n\n**Fix.** {fix}"));
    }
    neutralise(&body)
}

fn review_body(report: &str, summary: &str) -> String {
    let report = report
        .strip_prefix("---\n")
        .and_then(|r| r.split_once("\n---\n"))
        .map_or(report, |(_, rest)| rest.trim_start_matches('\n'));
    if let Some((before, after)) = report.split_once("<!-- SUMMARY -->") {
        format!(
            "{MARKER}\n{}{summary}{}",
            neutralise(before),
            neutralise(after)
        )
    } else {
        format!("{MARKER}\n{summary}\n\n{}", neutralise(report))
    }
}

fn verdict(checks: &Value) -> &Value {
    checks
        .get("verdict")
        .filter(|v| v.is_object())
        .unwrap_or(checks)
}

fn post_summary(repo: &str, number: u64, login: &str, body: String) -> Result<Value> {
    let comments = issue_comments(repo, number, login)?;
    let previous = comments
        .iter()
        .rev()
        .find(|c| text(c, "body").starts_with(MARKER));
    let body = Some(json!({"body": body}));
    if let Some(id) = previous.and_then(|c| c["id"].as_u64()) {
        api("PATCH", &format!("repos/{repo}/issues/comments/{id}"), body)
    } else {
        api(
            "POST",
            &format!("repos/{repo}/issues/{number}/comments"),
            body,
        )
    }
}

fn replace_inline(
    repo: &str,
    number: u64,
    login: &str,
    head: &str,
    payload: Vec<Value>,
    unanchored: usize,
) -> Result<Option<String>> {
    let pr = format!("repos/{repo}/pulls/{number}");
    let reviews = api("GET", &format!("{pr}/reviews?per_page=100"), None)?;
    let prior: Vec<_> = reviews
        .as_array()
        .context("expected an array of reviews")?
        .iter()
        .filter(|r| {
            r["user"]["login"] == login
                && r["commit_id"] == head
                && text(r, "body").starts_with("Agent review of ")
                && !text(r, "body").contains(OLD)
        })
        .collect();
    let result = if payload.is_empty() {
        None
    } else {
        let suffix = if unanchored == 0 {
            String::new()
        } else {
            format!(", {unanchored} without a changed line to anchor to (see the summary comment)")
        };
        let body = format!(
            "Agent review of \x60{}\x60: {} inline comment(s){suffix}.",
            short(head, 12),
            payload.len()
        );
        let review = api(
            "POST",
            &format!("{pr}/reviews"),
            Some(json!({
                "commit_id": head, "event": "COMMENT", "body": body, "comments": payload,
            })),
        )?;
        Some(required(&review, "html_url")?.to_owned())
    };
    if !prior.is_empty() {
        let comments = api("GET", &format!("{pr}/comments?per_page=100"), None)?;
        for review in prior {
            let id = review["id"].as_u64().context("missing review ID")?;
            for comment in comments
                .as_array()
                .context("expected an array of review comments")?
            {
                if comment["pull_request_review_id"] == id && comment["user"]["login"] == login {
                    let id = comment["id"].as_u64().context("missing comment ID")?;
                    api("DELETE", &format!("repos/{repo}/pulls/comments/{id}"), None)?;
                }
            }
            let body = format!("{}\n\n_{OLD}_", text(review, "body"));
            api(
                "PUT",
                &format!("{pr}/reviews/{id}"),
                Some(json!({"body": body})),
            )?;
        }
    }
    Ok(result)
}

pub(crate) fn run(command: &str, args: &Args) -> Result<()> {
    let pr = read_json(args.get("pr"))?;
    let repo = env::var("GITHUB_REPOSITORY").context("set GITHUB_REPOSITORY")?;
    let login = current_login()?;
    let number = pr["number"]
        .as_u64()
        .context("missing pull request number")?;
    let pr_head = required(&pr, "headRefOid")?;
    let title = neutralise(required(&pr, "title")?.trim());
    let checks = if command == "blocked" {
        read_json(args.get("checks")).unwrap_or_else(|_| {
            json!({
                "overall": "error", "blocking_reason": "the checks did not produce a report",
            })
        })
    } else {
        read_json(args.get("checks"))?
    };
    let state = verdict(&checks)["overall"].as_str().unwrap_or("?");
    if command == "blocked" {
        let reason = verdict(&checks)["blocking_reason"]
            .as_str()
            .unwrap_or("the deterministic checks did not permit a review");
        let head = checks["head"]
            .as_str()
            .or_else(|| checks["scope"]["head"].as_str())
            .unwrap_or(pr_head);
        let report = fs::read_to_string(args.get("report"))
            .unwrap_or_else(|_| "(no report was written)".into());
        let body = format!("{MARKER}\n## Agent review of {title}\n\n\x60{}\x60: the deterministic checks did not permit a model pass, so no review comments were written.\n\n**Reason.** {} (overall: {state})\n\n<details><summary>Checks report</summary>\n\n{}\n</details>", short(head, 12), neutralise(reason), neutralise(&report));
        let comment = post_summary(&repo, number, &login, body)?;
        return save_result(
            args.get("out"),
            &json!({"summary_comment_url": required(&comment, "html_url")?, "blocked_reason": reason}),
        );
    }

    let metadata = fs::read_to_string(args.get("meta"))?;
    let meta: BTreeMap<_, _> = metadata
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), value.trim()))
        .collect();
    let base = meta.get("base").context("review metadata has no base")?;
    let head = meta.get("head").context("review metadata has no head")?;
    let diff = Command::new("git")
        .args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "-U0",
            base,
            head,
            "--",
        ])
        .output()
        .context("run git diff")?;
    ensure!(
        diff.status.success(),
        "git diff: {}",
        String::from_utf8_lossy(&diff.stderr)
    );
    let ranges = diff_ranges(&String::from_utf8_lossy(&diff.stdout));
    let comments = read_json(args.get("comments"))?;
    let comments = comments
        .as_array()
        .context("expected an array of review findings")?;
    let mut tally = [0; 4];
    let mut payload = Vec::new();
    for comment in comments {
        let severity = match text(comment, "severity") {
            "critical" => 0,
            "major" => 1,
            "nit" => 3,
            _ => 2,
        };
        tally[severity] += 1;
        let path = text(comment, "file");
        if let Some(line) = comment["line"]
            .as_u64()
            .filter(|&n| n > 0)
            .and_then(|n| anchor(&ranges, path, n))
        {
            payload.push(
                json!({"path": path, "line": line, "side": "RIGHT", "body": inline_body(comment)}),
            );
        }
    }
    let inline = payload.len();
    let unanchored = comments.len() - inline;
    let [critical, major, minor, nit] = tally;
    let (url, model, mode) = (required(&pr, "url")?, args.get("model"), args.get("mode"));
    let summary = format!("## Agent review of {title}\n\nReviewed \x60{}..{}\x60 ({url}) against \x60docs/src/guidelines\x60 with \x60{model}\x60 via pi ({mode} mode). This comment is replaced on every run.\n\n| critical | major | minor | nit | inline |\n|---|---|---|---|---|\n| {critical} | {major} | {minor} | {nit} | {inline} |\n\nDeterministic checks (convention, build, lint, test on the affected packages): **{state}**.\n", short(base, 12), short(head, 12));
    let report = fs::read_to_string(args.get("report"))?;
    let trigger = env::var("AGENT_BOT_LOGIN").unwrap_or_else(|_| "rustsbi-agent".to_owned());
    let body = format!("{}\n\n---\nPosted by the agent review workflow. Re-run it from the Actions tab or with a comment \x60@{trigger} review\x60.\n", review_body(&report, &summary));
    let comment = post_summary(&repo, number, &login, body)?;
    let mut result = json!({"summary_comment_url": required(&comment, "html_url")?, "inline": inline, "unanchored": unanchored});
    if let Some(url) = replace_inline(&repo, number, &login, pr_head, payload, unanchored)? {
        result["review_url"] = json!(url);
    }
    save_result(args.get("out"), &result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_to_new_lines_and_skips_deletion_only_hunks() {
        let ranges = diff_ranges("diff --git a/with space b/with space\n+++ b/with space\t\n@@ -1 +2,3 @@\n@@ -7 +8 @@\ndiff --git a/deleted b/deleted\n+++ b/deleted\n@@ -1 +0,0 @@\n");
        assert_eq!(anchor(&ranges, "with space", 3), Some(3));
        assert_eq!(anchor(&ranges, "with space", 6), Some(4));
        assert_eq!(anchor(&ranges, "deleted", 1), None);
    }

    #[test]
    fn replaces_summary_and_retains_only_the_trusted_marker() {
        let report = "---\nhead: abc\n---\n\n<!-- SUMMARY -->\n\nReport @someone <!-- stray -->";
        let body = review_body(report, "Summary");
        assert_eq!(body, format!("{MARKER}\nSummary\n\nReport &#64;someone "));
        assert_eq!(
            review_body("Standalone report", "Summary"),
            format!("{MARKER}\nSummary\n\nStandalone report")
        );
    }

    #[test]
    fn renders_inline_snippets_and_neutralises_mentions_in_all_fields() {
        let comment = json!({"grounding":"@org/team", "problem":"Try @person", "diff":"+// @someone", "fix":"Change it"});
        assert_eq!(inline_body(&comment), "**&#64;org/team** (minor)\n\nTry &#64;person\n\n~~~diff\n+// &#64;someone\n~~~\n\n**Fix.** Change it");
    }

    #[test]
    fn accepts_flat_and_nested_check_verdicts() {
        assert_eq!(verdict(&json!({"overall":"passed"}))["overall"], "passed");
        assert_eq!(
            verdict(&json!({"verdict":{"overall":"blocked"}}))["overall"],
            "blocked"
        );
    }
}

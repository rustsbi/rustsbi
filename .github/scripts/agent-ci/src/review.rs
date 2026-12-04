// SPDX-License-Identifier: MulanPSL-2.0

use crate::{
    api, current_login, issue_comments, neutralise, read_json, required, save_result, short, text,
    Args,
};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{collections::BTreeMap, env, fs};

const MARKER: &str = "<!-- rustsbi-agent-review -->";

fn markdown_body(report: &str) -> Option<&str> {
    let report = report
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .filter(|(metadata, _)| {
            metadata.lines().all(|line| {
                line.split_once(": ").is_some_and(|(key, _)| {
                    matches!(
                        key,
                        "date" | "mode" | "base" | "files" | "head" | "branch" | "title"
                    )
                })
            })
        })
        .map_or(report, |(_, body)| body)
        .trim();
    let payload = report
        .strip_prefix("```")
        .or_else(|| report.strip_prefix("~~~"))
        .and_then(|fence| fence.split_once('\n'))
        .map_or(report, |(_, payload)| payload.trim_start());
    // A legacy findings array or a checks JSON object is not a public report.
    if report.is_empty()
        || payload.starts_with(['[', '{'])
            && serde_json::Deserializer::from_str(payload)
                .into_iter::<Value>()
                .next()
                .is_some_and(|value| value.is_ok())
    {
        return None;
    }
    Some(report)
}

fn review_body(report: &str, summary: &str) -> String {
    let report = markdown_body(report).unwrap_or(
        "The model did not produce a Markdown review. See the workflow run for details.",
    );
    format!("{MARKER}\n{summary}\n\n{}", neutralise(report))
}

fn blocked_body(title: &str, head: &str, state: &str, reason: &str, report: &str) -> String {
    let reason = markdown_body(reason).unwrap_or("The checks did not permit a model pass.");
    let report = markdown_body(report)
        .unwrap_or("No Markdown checks report is available. See the workflow run for details.");
    format!("{MARKER}\n## Agent review of {title}\n\n`{}`: the deterministic checks did not permit a model pass, so no review findings were generated.\n\n**Reason.** {} (overall: {state})\n\n<details><summary>Checks report</summary>\n\n{}\n</details>", short(head, 12), neutralise(reason), neutralise(report))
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
    let state = match verdict(&checks)["overall"].as_str() {
        Some(state @ ("passed" | "failed" | "blocked" | "error")) => state,
        _ => "unknown",
    };
    if command == "blocked" {
        let reason = verdict(&checks)["blocking_reason"]
            .as_str()
            .unwrap_or("the deterministic checks did not permit a review");
        let head = checks["head"]
            .as_str()
            .or_else(|| checks["scope"]["head"].as_str())
            .unwrap_or(pr_head);
        let report = fs::read_to_string(args.get("report")).unwrap_or_default();
        let body = blocked_body(&title, head, state, reason, &report);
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

    let (url, mode) = (required(&pr, "url")?, args.get("mode"));
    let summary = format!("## Agent review of {title}\n\nReviewed \x60{}..{}\x60 ({url}) against \x60docs/src/guidelines\x60 via pi ({mode} mode). This comment is replaced on every run.\n\nDeterministic checks (convention, build, lint, test on the affected packages): **{state}**.", short(base, 12), short(head, 12));
    let report = fs::read_to_string(args.get("report")).unwrap_or_default();
    let trigger = env::var("AGENT_BOT_LOGIN").unwrap_or_else(|_| "rustsbi-agent".to_owned());
    let body = format!("{}\n\n---\nPosted by the agent review workflow. Re-run it from the Actions tab or with a comment \x60@{trigger} review\x60.\n", review_body(&report, &summary));
    let comment = post_summary(&repo, number, &login, body)?;
    save_result(
        args.get("out"),
        &json!({"summary_comment_url": required(&comment, "html_url")?}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepends_summary_and_neutralises_markers_in_report_text() {
        let report = format!(
            "---\nFirst finding\n\n<!-- SUMMARY -->\n\n---\n\nSecond finding @someone {MARKER}"
        );
        assert_eq!(
            review_body(&report, "Summary"),
            format!(
                "{MARKER}\nSummary\n\n---\nFirst finding\n\n\n\n---\n\nSecond finding &#64;someone "
            )
        );
    }

    #[test]
    fn accepts_standalone_markdown() {
        assert_eq!(
            review_body("Standalone report", "Summary"),
            format!("{MARKER}\nSummary\n\nStandalone report")
        );
    }

    #[test]
    fn strips_assembled_metadata_before_posting() {
        assert_eq!(
            review_body("---\nhead: deadbeef\n---\n\n### Finding\n", "Summary"),
            format!("{MARKER}\nSummary\n\n### Finding")
        );
    }

    #[test]
    fn never_posts_a_raw_report_in_either_path() {
        for payload in [r#"[{"file":"legacy.rs"}]"#, r#"{"scope":{}}"#, "[]"] {
            for report in [
                payload.to_string(),
                format!("---\nhead: deadbeef\n---\n\n{payload}"),
                format!("```json\n{payload}\n```"),
            ] {
                let review = review_body(&report, "Checks passed");
                assert!(review.contains("did not produce a Markdown review"));
                assert!(!review.contains(payload));
                let blocked = blocked_body("PR", "deadbeef", "blocked", "Failed to build", &report);
                assert!(blocked.contains("**Reason.** Failed to build"));
                assert!(!blocked.contains(payload));
            }
        }
        let blocked = blocked_body(
            "PR",
            "deadbeef",
            "blocked",
            "Failed to build",
            "# Deterministic Checks Report",
        );
        assert!(blocked.contains("# Deterministic Checks Report"));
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

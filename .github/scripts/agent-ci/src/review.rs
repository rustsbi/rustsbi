// SPDX-License-Identifier: MulanPSL-2.0

use crate::{
    api, current_login, issue_comments, neutralise, read_json, required, save_result, short, text,
    Args,
};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{collections::BTreeMap, env, fs};

const MARKER: &str = "<!-- rustsbi-agent-review -->";

fn review_body(report: &str, summary: &str) -> String {
    format!("{MARKER}\n{summary}\n\n{}", neutralise(report))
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

    let (url, model, mode) = (required(&pr, "url")?, args.get("model"), args.get("mode"));
    let summary = format!("## Agent review of {title}\n\nReviewed \x60{}..{}\x60 ({url}) against \x60docs/src/guidelines\x60 with \x60{model}\x60 via pi ({mode} mode). This comment is replaced on every run.\n\nDeterministic checks (convention, build, lint, test on the affected packages): **{state}**.", short(base, 12), short(head, 12));
    let report = fs::read_to_string(args.get("report"))?;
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
    fn accepts_flat_and_nested_check_verdicts() {
        assert_eq!(verdict(&json!({"overall":"passed"}))["overall"], "passed");
        assert_eq!(
            verdict(&json!({"verdict":{"overall":"blocked"}}))["overall"],
            "blocked"
        );
    }
}

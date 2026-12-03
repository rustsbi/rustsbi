#!/usr/bin/env bash
# Run pi once in print mode with a prompt from a file and print the final
# assistant text. Shared by the agent workflows.
#
# Usage: pi-run.sh <prompt-file> [<tools>]
# Environment: PI_MODEL (provider/model), PI_THINKING (optional), RCR_PI_BIN
# (optional), PI_EVENTS (optional path to keep the raw event stream),
# DEEPSEEK_API_KEY (or the provider's own credential), MODEL_BASE_URL
# (optional; see pi-endpoint.sh).
#
# pi exits 0 even when the model call fails, so the event stream decides: an
# assistant message with stopReason=error, or a retry loop that gave up,
# fails this script with pi's own message.
set -euo pipefail

prompt=$1
tools=${2:-read,grep,find,ls}
pi=${RCR_PI_BIN:-pi}
: "${PI_MODEL:?PI_MODEL must be provider/model}"
events=${PI_EVENTS:-$(mktemp)}

# Name the provider explicitly: a bare provider/model pattern can also match a
# model id of an aggregator such as OpenRouter, and pi would then want that
# aggregator's credential instead of the provider's own.
provider="${PI_MODEL%%/*}"
model="${PI_MODEL#*/}"
args=(-p --mode json --no-session --no-skills --no-extensions --no-mcp
  --no-prompt-templates --no-themes --no-context-files
  --tools "$tools" --provider "$provider" --model "$model")
[ -n "${PI_THINKING:-}" ] && args+=(--thinking "$PI_THINKING")

# Route pi's deepseek provider through MODEL_BASE_URL when it is set.
. "${BASH_SOURCE[0]%/*}/pi-endpoint.sh"
pi_configure_endpoint

"$pi" "${args[@]}" < "$prompt" > "$events"
if jq -e 'select(.type == "message_end" and .message.role == "assistant"
                    and .message.stopReason == "error")
               or select(.type == "auto_retry_end" and .success == false)' "$events" > /dev/null; then
  message="$(jq -rs '[.[] | select(.type == "message_end" and .message.role == "assistant"
                                 and .message.stopReason == "error") | .message.errorMessage]
                          + [.[] | select(.type == "auto_retry_end" and .success == false) | .finalError]
                          | map(select(. != null)) | last' -r "$events")"
  echo "::error::pi failed: $message" >&2
  exit 1
fi
if ! jq -e 'select(.type == "message_end" and .message.role == "assistant")' "$events" > /dev/null; then
  echo "::error::pi returned no assistant message" >&2
  exit 1
fi

# The final assistant message is the answer; earlier ones narrate tool calls.
jq -rs '[.[] | select(.type == "message_end" and .message.role == "assistant")] | last
  | .message.content | map(select(.type == "text") | .text) | join("")' -r "$events"
jq -rs '[.[] | select(.type == "message_end" and .message.role == "assistant")
        | .message.usage | {input, output, cacheRead, cost: .cost.total}] | add' -c "$events" >&2

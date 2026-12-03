# Sourced by the agent scripts that run pi. Not executable on its own.
#
# pi has no base URL setting for a built-in provider in the environment; it
# reads the override from models.json in its agent directory. With
# MODEL_BASE_URL set, the deepseek provider is routed through that endpoint;
# its models and its DEEPSEEK_API_KEY authentication stay unchanged. Without
# it nothing is written and pi uses the provider's own endpoint.
pi_configure_endpoint() {
  [ -n "${MODEL_BASE_URL:-}" ] || return 0
  local base_url="${MODEL_BASE_URL%/}"
  # The normalised value differs from the secret once the trailing slash is
  # gone, so Actions would not mask it; mask it explicitly before any use.
  echo "::add-mask::$base_url"
  [[ "$base_url" =~ ^https?://[^[:space:]]+$ ]] \
    || { echo "::error::unexpected MODEL_BASE_URL" >&2; return 1; }
  local agent_dir="${PI_CODING_AGENT_DIR:-$HOME/.pi/agent}"
  mkdir -p "$agent_dir"
  jq -n --arg url "$base_url" '{providers: {deepseek: {baseUrl: $url}}}' > "$agent_dir/models.json"
}

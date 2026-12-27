#!/usr/bin/env bash
set -euo pipefail

BURNLOG_REPO="WillieCubed/burnlog"
TAP_REPO="WillieCubed/homebrew-tap"
TOKEN_URL="https://github.com/settings/personal-access-tokens/new"

echo "Checking prerequisites..."
for cmd in gh curl jq; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "error: missing required command: $cmd" >&2
    exit 1
  fi
done
gh auth status >/dev/null

echo ""
echo "Step 1: Create a fine-grained GitHub Personal Access Token."
echo "  URL: $TOKEN_URL"
echo "  Token name: burnlog-homebrew-tap-dispatch"
echo "  Repository access: Only select repositories -> $TAP_REPO"
echo "  Repository permissions -> Contents: Read and write"
echo ""
read -r -p "Open the token creation page in your browser? [Y/n] " open_ans
if [[ -z "${open_ans:-}" || "$open_ans" =~ ^[Yy]$ ]]; then
  if command -v open >/dev/null 2>&1; then
    open "$TOKEN_URL"
  elif command -v xdg-open >/dev/null 2>&1; then
    xdg-open "$TOKEN_URL" >/dev/null 2>&1 || true
  else
    echo "Open $TOKEN_URL in your browser."
  fi
fi

echo ""
echo "Step 2: Paste the token (input is hidden). It will be verified against $TAP_REPO."
TOKEN=""
while true; do
  read -r -s -p "Token: " TOKEN
  echo ""
  if [[ -z "$TOKEN" ]]; then
    echo "Token cannot be empty. Please paste it again."
    continue
  fi
  resp_file="$(mktemp)"
  http_code="$(curl -sS -o "$resp_file" -w "%{http_code}" \
    -H "Authorization: Bearer $TOKEN" \
    -H "Accept: application/vnd.github+json" \
    "https://api.github.com/repos/$TAP_REPO" || echo "000")"
  can_push="$(jq -r '.permissions.push // false' "$resp_file" 2>/dev/null || echo "false")"
  rm -f "$resp_file"
  if [[ "$http_code" == "200" && "$can_push" == "true" ]]; then
    echo "Verified token has write access to $TAP_REPO."
    break
  fi
  echo "Token check failed (HTTP $http_code, permissions.push=$can_push)."
  echo "Confirm the token covers $TAP_REPO with Contents: Read and write, then try again."
done

echo ""
echo "Step 3: Save HOMEBREW_TAP_TOKEN on $BURNLOG_REPO."
printf '%s' "$TOKEN" | gh secret set HOMEBREW_TAP_TOKEN -R "$BURNLOG_REPO"

echo ""
echo "Step 4: Enable HOMEBREW_BUMP=true on $BURNLOG_REPO."
gh variable set HOMEBREW_BUMP --body true -R "$BURNLOG_REPO"

echo ""
echo "Step 5: Verify repository settings."
echo "Secrets on $BURNLOG_REPO:"
gh secret list -R "$BURNLOG_REPO"
echo "Variables on $BURNLOG_REPO:"
gh variable list -R "$BURNLOG_REPO"

echo ""
read -r -p "Send an idempotent test repository_dispatch for the latest release tag? [y/N] " test_ans
if [[ "$test_ans" =~ ^[Yy]$ ]]; then
  latest_tag="$(gh release view -R "$BURNLOG_REPO" --json tagName --jq '.tagName')"
  version="${latest_tag#v}"
  echo "Dispatching update-binary-formula for $latest_tag to $TAP_REPO..."
  jq -n \
    --arg tag "$latest_tag" \
    --arg match "$version" \
    '{
      event_type: "update-binary-formula",
      client_payload: {
        formula: "burnlog",
        repo: "WillieCubed/burnlog",
        tag: $tag,
        desc: "Single-binary profiler for AI coding agent spend, context bloat, and ROI",
        license: "MIT",
        bin: "burnlog",
        test_args: "--version",
        test_match: $match
      }
    }' | GH_TOKEN="$TOKEN" gh api -X POST "repos/$TAP_REPO/dispatches" --input -
  echo "Dispatched. Check https://github.com/$TAP_REPO/actions"
fi

unset TOKEN
echo ""
echo "Done. Future stable v* tags on $BURNLOG_REPO will bump $TAP_REPO automatically."

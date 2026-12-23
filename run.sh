#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CONFIG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/token-cost"
MANIFEST="$CONFIG_DIR/projects.toml"
DEVICES="$CONFIG_DIR/devices.toml"
CACHE_DEFAULT="${XDG_CACHE_HOME:-$HOME/.cache}/token-cost/reports"

refresh=0
passthrough=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --refresh)
      refresh=1
      shift
      ;;
    --manifest)
      MANIFEST="$2"
      shift 2
      ;;
    --devices)
      DEVICES="$2"
      shift 2
      ;;
    *)
      passthrough+=("$1")
      shift
      ;;
  esac
done

if [[ ! -f "$MANIFEST" ]]; then
  echo "Missing manifest: $MANIFEST" >&2
  echo "Copy $DIR/projects.example.toml to $MANIFEST and customize it." >&2
  exit 1
fi

if [[ ! -f "$DEVICES" ]]; then
  echo "Missing devices config: $DEVICES" >&2
  echo "Copy $DIR/devices.example.toml to $DEVICES and customize it." >&2
  exit 1
fi

meta_cfg="$(python3 "$DIR/token_cost.py" --manifest "$MANIFEST" --print-meta-config)"

sources=()
while IFS= read -r line; do
  IFS=$'\t' read -r name is_local ssh_host cache_dir cc_cmd <<< "$line"
  [[ "$ssh_host" == "-" ]] && ssh_host=""
  mkdir -p "$cache_dir"
  cc_out="$cache_dir/$name-ccusage.json"
  meta_out="$cache_dir/$name-meta.json"

  if [[ "$refresh" -eq 1 || ! -s "$cc_out" ]]; then
    echo "Collecting ccusage from $name..." >&2
    if [[ "$is_local" == "1" ]]; then
      python3 -c 'import json, subprocess, sys; subprocess.run(json.loads(sys.argv[1]), check=True)' "$cc_cmd" > "$cc_out"
    else
      ssh -n -o BatchMode=yes -o ConnectTimeout=10 "$ssh_host" "$(python3 -c 'import json, shlex, sys; print(" ".join(shlex.quote(x) for x in json.loads(sys.argv[1])))' "$cc_cmd")" > "$cc_out"
    fi
  fi

  if [[ "$refresh" -eq 1 || ! -s "$meta_out" ]]; then
    echo "Collecting metadata from $name..." >&2
    if [[ "$is_local" == "1" ]]; then
      TOKEN_COST_META_CONFIG_JSON="$meta_cfg" python3 "$DIR/collect_meta.py" > "$meta_out"
    else
      b64_cfg="$(printf '%s' "$meta_cfg" | base64 | tr -d '\n')"
      ssh -o BatchMode=yes -o ConnectTimeout=10 "$ssh_host" "TOKEN_COST_META_CONFIG_JSON=\"\$(printf '%s' '$b64_cfg' | base64 -d)\" python3 -" < "$DIR/collect_meta.py" > "$meta_out"
    fi
  fi

  sources+=(--source "$name:$cc_out:$meta_out")
done < <(python3 - "$DEVICES" "$CACHE_DEFAULT" <<'PY'
import json, os, sys, tomllib
cfg = tomllib.load(open(sys.argv[1], "rb"))
cache_dir = os.environ.get("TOKEN_COST_CACHE") or cfg.get("cache_dir") or sys.argv[2]
cache_dir = os.path.expanduser(cache_dir)
for d in cfg.get("devices", []):
    is_local = "1" if d.get("local") else "0"
    ssh_host = d.get("ssh_host") or "-"
    cc_cmd = json.dumps(d.get("ccusage_cmd") or ["npx", "-y", "ccusage@latest", "session", "--json", "--by-agent"])
    print(f"{d['name']}\t{is_local}\t{ssh_host}\t{cache_dir}\t{cc_cmd}")
PY
)

exec python3 "$DIR/token_cost.py" --manifest "$MANIFEST" "${sources[@]}" "${passthrough[@]}"

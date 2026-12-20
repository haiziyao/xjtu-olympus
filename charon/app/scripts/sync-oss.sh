#!/usr/bin/env bash
# Re-run the reviewed mirror on its own repository. No OSS credentials here.
set -euo pipefail
cd "$(dirname "$0")/../../.."
repo=haiziyao/XJTU-Launcher
version=$(python3 -c 'import json; print(json.load(open("charon/app/tauri.conf.json"))["version"])')
tag=$(gh api repos/haiziyao/xjtu-olympus/releases/latest --jq .tag_name)
[[ "$tag" == "charon-v$version" ]] || { echo "Expected charon-v$version, found $tag" >&2; exit 1; }
run=$(gh run list -R "$repo" --branch codex/charon-oss --workflow charon-oss.yml --limit 1 --json databaseId --jq '.[0].databaseId')
[[ "$run" =~ ^[0-9]+$ ]]
gh run rerun -R "$repo" "$run"
gh run watch -R "$repo" "$run" --interval 10 --exit-status
curl -fsSL --max-time 30 --retry 2 https://xjtu-launcher.cn/download/v0.0.0/Charon-latest.json |
  python3 -c 'import json,sys
data=json.load(sys.stdin)
if data["version"]!=sys.argv[1] or len(data["platforms"])!=3:
    sys.exit("Unexpected OSS release")
print("Published Charon",data["version"])' "$version"

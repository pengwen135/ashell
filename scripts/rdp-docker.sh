#!/usr/bin/env bash
# Supply only explicit inputs to the builder. The final context stays docker/.
set -euo pipefail
cd "$(dirname "$0")/.."
case "${1:?linux/amd64 or linux/arm64}" in
  linux/amd64|linux/arm64) ;;
  *) exit 2 ;;
esac
ctx="$(mktemp -d)"
trap 'rm -rf "$ctx"' EXIT
mkdir -p "$ctx/scripts" "$ctx/crates/ashell-rdp"
cp scripts/rdp-{stage,build,runtime}.py "$ctx/scripts/"
cp crates/ashell-rdp/*.{go,c,h} crates/ashell-rdp/go.mod "$ctx/crates/ashell-rdp/"
docker buildx build --platform "$1" -f scripts/rdp-alpine.Dockerfile \
  --output "type=local,dest=$ctx/result" "$ctx"
test -x "$ctx/result/ashell-rdp"
test -s "$ctx/result/rdp-manifest.json"
rm -rf docker/rdp
mkdir -p docker/rdp
cp -R "$ctx/result/." docker/rdp/
python3 scripts/rdp-stage.py wasm docker/dist
cmp public/rdp-wasm/SHA256SUMS docker/dist/rdp-wasm/SHA256SUMS

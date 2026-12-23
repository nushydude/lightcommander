#!/usr/bin/env bash
# Runs a pinned cargo-audit on Linux x64. Arguments go to `cargo-audit audit`.
set -euo pipefail

version=0.23.0
sha256=4f01c74ed84b2dffd0b1d37012a62cdf2a92c96e25bdf8eec7fcc0d4d3eb7811
name="cargo-audit-x86_64-unknown-linux-musl-v${version}"

dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
curl --fail --silent --show-error --location --retry 3 --output "$dir/audit.tgz" \
  "https://github.com/rustsec/rustsec/releases/download/cargo-audit%2Fv${version}/${name}.tgz"
echo "${sha256}  ${dir}/audit.tgz" | sha256sum --check --strict - >&2
tar -xzf "$dir/audit.tgz" -C "$dir"
"$(find "$dir" -type f -name cargo-audit)" audit "$@"

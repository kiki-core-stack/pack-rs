#!/usr/bin/env bash

set -euo pipefail
shopt -s inherit_errexit

SCRIPT_DIR="$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cd "${SCRIPT_DIR}"

if [[ -n "$(git status --porcelain)" ]]; then
    echo 'Error: There are uncommitted changes in your working directory'
    echo 'Please commit or discard the changes before proceeding'
    exit 1
fi

./lint.sh
cargo t --all-features
cargo b --all-features

scripts/kit/run.sh x --bun changelogen@latest --bump --hideAuthorEmail
new_version="$(scripts/kit/run.sh -p "require('./package.json').version")"
cargo set-version "${new_version}"
git checkout -- ./CHANGELOG.md ./package.json
git add ./Cargo.toml

# cargo set-version also bumps the crate in Cargo.lock, and cargo publish rejects a tracked one left uncommitted.
if [[ -n "$(git ls-files ./Cargo.lock)" ]]; then
    git add ./Cargo.lock
fi

# Verified before the release commit and tag are pushed, so a rejected crate leaves no orphan tag.
cargo publish --dry-run --allow-dirty
scripts/kit/run.sh x --bun changelogen@latest --hideAuthorEmail --push --release
cargo publish

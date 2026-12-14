#!/bin/bash
# cargo audit が見つけた、修正版のある勧告を、Cargo.lock の更新 PR で直す（.github/workflows/audit.yml）。
# RUSTSEC だけの勧告は GitHub の勧告データベースに載らず、Dependabot のアラートも PR も出ないため。
#
# 修正版のある脆弱な crate ごとに `cargo update -p <crate>@<版>` で Cargo.lock だけを更新し、
# 更新後の cargo audit で実際に消えた勧告があれば、ブランチ audit/cargo-lock へ push して
# main 向けの PR を作り（あれば更新し）、auto-merge を設定する。Cargo.toml の指定範囲を
# 超える更新は行わない（届かなかった勧告は DM で人に知らせる）。マージ後の版上げとリリースは
# bump.yml が、コミットメッセージの接頭辞 fix(deps-audit): を見て行う。
#
# 通知側（audit-report.mjs）が、PR を待っている間の勧告を DM に出さないよう、PR が直す勧告の ID を
# <fixing-file> に書く（作って24時間以内の auto-merge 付き PR だけ。それを過ぎても入らない
# PR は CI の失敗等で止まっているので、通知に戻す）。
#
# Usage: audit-fix-cargo.sh <cargo-audit.json> <fixing-file>
# 環境変数: GH_TOKEN（GitHub App のトークン。push・PR 作成・auto-merge）、REPO
# 前提: main をチェックアウト済み、git の author 設定があること。
set -euo pipefail

before_json="$1"
fixing_file="$2"
branch="audit/cargo-lock"
remote="https://x-access-token:${GH_TOKEN}@github.com/${REPO}.git"
: > "$fixing_file"

targets="$(jq -r '.vulnerabilities.list[]? | select((.versions.patched // []) | length > 0)
    | "\(.package.name)@\(.package.version)"' "$before_json" | sort -u)"
if [ -z "$targets" ]; then
    echo "修正版のある cargo の勧告はありません"
    exit 0
fi

while read -r spec; do
    cargo update -p "$spec" || echo "::warning::$spec を更新できませんでした（Cargo.toml の範囲外等）"
done <<< "$targets"
if git diff --quiet Cargo.lock; then
    echo "Cargo.lock は変わりませんでした（修正版が Cargo.toml の範囲外等）"
    exit 0
fi

after_json="$(mktemp)"
cargo audit --json > "$after_json" || true
ids() { jq -r '.vulnerabilities.list[]?.advisory.id' "$1" | sort -u; }
fixed="$(comm -23 <(ids "$before_json") <(ids "$after_json"))"
if [ -z "$fixed" ]; then
    echo "更新しても勧告が消えないので、PR にしません"
    git checkout -- Cargo.lock
    exit 0
fi
fixed_list="$(tr '\n' ' ' <<< "$fixed" | sed 's/ $//; s/ /、/g')"

# 同じ内容の PR が既にあれば、push し直さない（8時間ごとに CI を回し直さないため）
git add Cargo.lock
git commit -q -m "fix(deps-audit): Cargo.lock の脆弱な依存を更新する（$fixed_list）"
if git fetch -q --depth=1 "$remote" "$branch" 2> /dev/null && git diff --quiet FETCH_HEAD HEAD -- Cargo.lock; then
    echo "$branch は同じ Cargo.lock を既に持っています"
else
    git push -q --force "$remote" "HEAD:refs/heads/$branch"
fi

pr="$(gh pr list --repo "$REPO" --head "$branch" --state open --json number --jq '.[0].number // empty')"
if [ -z "$pr" ]; then
    gh pr create --repo "$REPO" --base main --head "$branch" \
        --title "fix(deps-audit): Cargo.lock の脆弱な依存を更新する（$fixed_list）" \
        --body "cargo audit が見つけた勧告（$fixed_list）を、Cargo.lock の更新で直します。.github/workflows/audit.yml が自動で作った PR です。CI が通ると自動でマージされ、版上げとリリースは bump.yml が行います。" \
        > /dev/null
    pr="$(gh pr list --repo "$REPO" --head "$branch" --state open --json number --jq '.[0].number')"
fi
gh pr merge --repo "$REPO" --auto --squash "$pr"
echo "PR #$pr（$fixed_list）に auto-merge を設定しました" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"

if gh pr view --repo "$REPO" "$pr" --json createdAt --jq '(now - (.createdAt | fromdate)) < 86400' | grep -qx true; then
    echo "$fixed" > "$fixing_file"
fi

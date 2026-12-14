#!/bin/bash
# cargo audit が見つけた、修正版のある勧告を、Cargo.lock の更新 PR で直す（.github/workflows/audit.yml）。
# RUSTSEC だけの勧告は GitHub の勧告データベースに載らず、Dependabot のアラートも PR も出ないため。
#
# サプライチェーン攻撃（公開直後の悪意ある版を取り込む）を避けるため、更新で入る版が公開から
# MIN_AGE_DAYS（既定3）日以上たっているかを crates.io で確かめる。
#   1. 通常モード: 脆弱な crate ごとに `cargo update -p <crate>@<版>` で Cargo.lock だけを更新する
#      （Cargo.toml の指定範囲は超えない）。入る版がすべて3日以上前のものなら、これで進める。
#   2. 3日未満の版が混じるなら、Cargo.lock を戻して precise モードで作り直す: 脆弱な crate を勧告の
#      修正版のうち最小のもの（audit-precise-version.mjs）へ `--precise` で上げる。勧告が示した版は
#      公開からの日数に関わらず取り込む（攻撃者の版なら勧告は出ない）。ただし、それに伴って入る
#      ほかの crate（勧告に無い間接依存）に3日未満の版があれば、PR にせず見送って <skipped-file> に
#      理由を書く（DM で知らせる。3日たてば次の実行で進む）。
# 更新後の cargo audit で、更新前に無かった勧告が増えるなら見送る（これも <skipped-file> に書く）。
# 実際に消えた勧告があれば、ブランチ audit/cargo-lock へ push して main 向けの
# PR を作り（あれば更新し）、auto-merge を設定する。マージ後の版上げとリリースは bump.yml が、
# コミットの件名の接頭辞 fix(deps-audit): を見て行う。
#
# 通知側（audit-report.mjs）が、PR を待っている間の勧告を DM に出さないよう、PR が直す勧告の ID を
# <fixing-file> に書く（作って24時間以内の auto-merge 付き PR だけ。それを過ぎても入らない
# PR は CI の失敗等で止まっているので、通知に戻す）。
#
# Usage: audit-fix-cargo.sh <cargo-audit.json> <fixing-file> <skipped-file>
# 環境変数: GH_TOKEN（GitHub App のトークン。push・PR 作成・auto-merge）、REPO、
#           MIN_AGE_DAYS（既定3）、DRY_RUN（空でなければ、更新の判断を表示して Cargo.lock を戻し、
#           audit・push・PR は行わない。手元の確認用）
# 前提: main をチェックアウト済み、git の author 設定があること。
set -euo pipefail

before_json="$1"
fixing_file="$2"
skipped_file="$3"
branch="audit/cargo-lock"
min_age_days="${MIN_AGE_DAYS:-3}"
here="$(dirname "$0")"
: > "$fixing_file"
: > "$skipped_file"

# Cargo.lock の registry 由来の crate を「名前 版」で出す
lock_packages() {
    awk '/^name = /{gsub(/"/,"",$3); n=$3} /^version = /{gsub(/"/,"",$3); v=$3} /^source = "registry/{print n, v}' "$1" | sort -u
}

# 更新で変わった（増えた・上がった）crate のうち、公開から min_age_days 日未満の版を
# 「名前 版 日数」で出す。引数は除外する crate 名（勧告が示した版を取り込む crate）。
# 公開日時を引けない版も未満として出す（日数は「不明」）。
young_changes() {
    local orig="$1"; shift
    local name version created age
    while read -r name version; do
        for skip in "$@"; do [ "$name" = "$skip" ] && continue 2; done
        sleep 1 # crates.io の API の呼び出し間隔（1秒に1回まで）
        created="$(curl -fsS -A "seiran-audit-fix" "https://crates.io/api/v1/crates/$name/$version" 2> /dev/null \
            | jq -r '.version.created_at // empty' 2> /dev/null || true)"
        if [ -z "$created" ]; then
            echo "$name $version 不明"
            continue
        fi
        age="$(( ($(date +%s) - $(date -d "$created" +%s)) / 86400 ))"
        if [ "$age" -lt "$min_age_days" ]; then echo "$name $version ${age}日"; fi
    done < <(comm -13 <(lock_packages "$orig") <(lock_packages Cargo.lock))
}

targets="$(jq -r '.vulnerabilities.list[]? | select((.versions.patched // []) | length > 0)
    | "\(.package.name)@\(.package.version)"' "$before_json" | sort -u)"
if [ -z "$targets" ]; then
    echo "修正版のある cargo の勧告はありません"
    exit 0
fi

orig_lock="$(mktemp)"
cp Cargo.lock "$orig_lock"
restore() { cp "$orig_lock" Cargo.lock; }

while read -r spec; do
    cargo update -p "$spec" || echo "::warning::$spec を更新できませんでした（Cargo.toml の範囲外等）"
done <<< "$targets"
mode=通常
young="$(young_changes "$orig_lock")"

if [ -n "$young" ]; then
    echo "通常モードで入る版に公開から ${min_age_days} 日未満のものがあります。precise モードで作り直します:"
    echo "$young"
    restore
    mode=precise
    exempt=()
    while read -r spec; do
        name="${spec%@*}"
        current="${spec#*@}"
        # shellcheck disable=SC2046 # patched の一覧を引数に展開する
        precise="$(node "$here/audit-precise-version.mjs" "$current" $(jq -r --arg n "$name" --arg v "$current" \
            '.vulnerabilities.list[] | select(.package.name == $n and .package.version == $v)
             | .versions.patched[]' "$before_json" | sort -u))"
        if [ -z "$precise" ]; then
            echo "::warning::$spec の勧告の修正版（今の版と互換のもの）がありません"
            continue
        fi
        if cargo update -p "$spec" --precise "$precise"; then
            exempt+=("$name")
        else
            echo "::warning::$spec を $precise へ更新できませんでした"
        fi
    done <<< "$targets"
    young="$(young_changes "$orig_lock" "${exempt[@]}")"
    if [ -n "$young" ]; then
        {
            echo "・cargo の勧告の修正を見送りました（修正に伴って入る、勧告に無い依存の版が公開から ${min_age_days} 日未満。たてば自動で進みます）:"
            while read -r name version age; do echo "　$name $version（公開から$age）"; done <<< "$young"
        } > "$skipped_file"
        cat "$skipped_file"
        restore
        exit 0
    fi
fi

if cmp -s Cargo.lock "$orig_lock"; then
    echo "Cargo.lock は変わりませんでした（修正版が Cargo.toml の範囲外等）"
    exit 0
fi
echo "${mode}モードの更新:"
diff <(lock_packages "$orig_lock") <(lock_packages Cargo.lock) || true
if [ -n "${DRY_RUN:-}" ]; then
    restore
    exit 0
fi

after_json="$(mktemp)"
cargo audit --json > "$after_json" || true
ids() { jq -r '.vulnerabilities.list[]?.advisory.id' "$1" | sort -u; }
# 更新で参照先が古い版に切り替わる crate がありうる（cargo の再解決）ので、更新前に無かった
# 勧告が増えるなら PR にしない
introduced="$(comm -13 <(ids "$before_json") <(ids "$after_json"))"
if [ -n "$introduced" ]; then
    {
        echo "・cargo の勧告の修正を見送りました（更新すると、新たに次の勧告に当たるため。人が確認してください）:"
        while read -r id; do echo "　$id https://rustsec.org/advisories/$id"; done <<< "$introduced"
    } > "$skipped_file"
    cat "$skipped_file"
    restore
    exit 0
fi
fixed="$(comm -23 <(ids "$before_json") <(ids "$after_json"))"
if [ -z "$fixed" ]; then
    echo "更新しても勧告が消えないので、PR にしません"
    restore
    exit 0
fi
fixed_list="$(tr '\n' ' ' <<< "$fixed" | sed 's/ $//; s/ /、/g')"

# 同じ内容の PR が既にあれば、push し直さない（8時間ごとに CI を回し直さないため）
remote="https://x-access-token:${GH_TOKEN}@github.com/${REPO}.git"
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
        --body "cargo audit が見つけた勧告（$fixed_list）を、Cargo.lock の更新で直します（${mode}モード）。.github/workflows/audit.yml が自動で作った PR です。CI が通ると自動でマージされ、版上げとリリースは bump.yml が行います。" \
        > /dev/null
    pr="$(gh pr list --repo "$REPO" --head "$branch" --state open --json number --jq '.[0].number')"
fi
gh pr merge --repo "$REPO" --auto --squash "$pr"
echo "PR #$pr（$fixed_list、${mode}モード）に auto-merge を設定しました" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"

if gh pr view --repo "$REPO" "$pr" --json createdAt --jq '(now - (.createdAt | fromdate)) < 86400' | grep -qx true; then
    echo "$fixed" > "$fixing_file"
fi

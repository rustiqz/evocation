#!/usr/bin/env sh
# PreToolUse hook: runs before a shell command. Does nothing unless the command
# contains `gh pr create`. Then it runs three checks and, if any fails, exits
# with code 2, which blocks the command; stderr is shown to the agent.
#
# The hook gets a JSON description of the tool call on stdin.
cd "$(git rev-parse --show-toplevel)" || exit 0

input=$(cat)
# Prefer the command field; fall back to the whole JSON if jq or the field is missing.
cmd=$(printf '%s' "$input" | jq -r '.tool_input.command // empty' 2>/dev/null)
[ -n "$cmd" ] || cmd=$input

case $cmd in
*"gh pr create"*) ;;
*) exit 0 ;;
esac

failed=""
fail() { failed="$failed
- $1"; }

# 1. The project's own gate.
if ! out=$(./check.sh 2>&1); then
  fail "./check.sh failed. Last lines:
$(printf '%s\n' "$out" | tail -15)"
fi

# 2. No attribution lines in any commit on the branch, or in the PR title/body.
# The body may sit in a file given with --body-file / -F.
body_file=$(printf '%s' "$cmd" | sed -n 's/.*\(--body-file\|-F\)[ =]\([^ "'\'']*\).*/\2/p')
text="$(git log main..HEAD --format=%B)
$cmd
$([ -n "$body_file" ] && [ -f "$body_file" ] && cat "$body_file")"
if printf '%s' "$text" | grep -qiE 'Co-Authored-By|Generated with'; then
  fail "'Co-Authored-By' or 'Generated with' found in a commit on main..HEAD or in the PR title/body"
fi

# 3. web/compare.mjs must list every variant the CLI reports, for every app.
# `evocation list` prints "name: ..." then "  variants: a (default), b, c".
listing=$(cargo run -q -p evocation-cli -- list 2>&1) || fail "evocation list failed: $listing"
flat=$(tr '\n' ' ' <web/compare.mjs)
missing=$(mktemp)
app=""
printf '%s\n' "$listing" | while IFS= read -r line; do
  case $line in
  "  variants: "*)
    # The variants string of this app in compare.mjs.
    listed=$(printf '%s' "$flat" | sed -n "s/.*app: \"$app\", *variants: \[\([^]]*\)\].*/\1/p")
    for v in $(printf '%s' "${line#  variants: }" | sed 's/ (default)//; s/,/ /g'); do
      case $listed in
      *"\"$v\""*) ;;
      *) echo "web/compare.mjs does not list $app variant '$v'" ;;
      esac
    done
    ;;
  [a-z]*) app=${line%%:*} ;;
  esac
done >"$missing"
# One "- " line per missing variant (read from a file, not a pipe, so `fail`
# runs in this shell and keeps what it records).
while IFS= read -r line; do
  fail "$line"
done <"$missing"
rm -f "$missing"

if [ -n "$failed" ]; then
  printf 'Pre-PR check failed; `gh pr create` was blocked:%s\n' "$failed" >&2
  exit 2
fi
exit 0

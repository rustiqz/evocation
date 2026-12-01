#!/usr/bin/env bash
# One tick of the hunt farm (design section 22, R8.1, R8.2, R8.4).
#
# Run by evocation-farm.timer every 10 minutes, as the `farm` user, at the
# lowest CPU and IO priority. A tick:
#   1. exits at once if the pause file exists;
#   2. installs the latest binary from the `farm-latest` release if it
#      changed (checksum verified), starting the counts afresh: seeds found by
#      an older build may not replay on the site;
#   3. hunts chunks of FARM_CHUNK (500) seeds in swarm mode, one chunk at a time, each to
#      the app and variant that has searched the fewest seeds so far (so they
#      take turns), until the time budget is spent;
#   4. writes farm.json and publishes it to the data repository.
#
# Local runs (check.sh does this) set:
#   FARM_ROOT            state directory (default /var/lib/evocation-farm)
#   FARM_BIN             use this evocation binary instead of downloading one
#   FARM_BUDGET_SECONDS  stop starting chunks after this long (default 480)
#   FARM_MAX_CHUNKS      also stop after this many chunks (default: no limit;
#                        tests set it so a tick does an exact amount of work)
#   FARM_NO_PUSH=1       write farm.json but do not push it
#   FARM_CHUNK           seeds per hunt (default 500; check.sh uses fewer)
#   FARM_DATA_REPO       push here instead (check.sh uses a local bare repo)
#
# State in FARM_ROOT:
#   bin/          evocation, evocation.sha256, build.txt, started_at
#   cursors/K     the next seed to hunt for K = <app>-<variant>
#   finds/K.json  {next_seed, failures, by_invariant, recent} for K
#   data/         farm.json, in a git repository pushed to the data repository
#   ssh/          the deploy key and GitHub's pinned host keys (install.sh)
#   pause         if it exists, the farm does nothing (R8.4)
set -euo pipefail

root=${FARM_ROOT:-/var/lib/evocation-farm}
budget=${FARM_BUDGET_SECONDS:-480}
max_chunks=${FARM_MAX_CHUNKS:-}
release=https://github.com/rustiqz/evocation/releases/download/farm-latest
data_repo=${FARM_DATA_REPO:-git@github.com:rustiqz/evocation-data.git}
chunk=${FARM_CHUNK:-500}
recent=20 # finds kept per app and variant

log() { printf 'farm: %s\n' "$*"; } # stdout goes to the journal
now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

# 1. The pause file wins over everything, before any file is touched.
if [[ -e $root/pause ]]; then
  log "paused: $root/pause exists"
  exit 0
fi

for setting in budget chunk max_chunks; do
  if [[ -n ${!setting} && ! ${!setting} =~ ^[0-9]+$ ]]; then
    log "error: $setting must be a whole number, got '${!setting}'"
    exit 2
  fi
done

mkdir -p "$root"/{bin,cursors,finds,data,tmp}
# Timers never overlap, but a manual run might: one tick at a time.
exec 9>"$root/tmp/lock"
if ! flock -n 9; then
  log "another tick is running"
  exit 0
fi

bin=$root/bin/evocation
tmp=$root/tmp

# 2. The binary. Prints nothing on success; exits if there is no binary at all.
install_binary() {
  local sha build got
  if [[ -n ${FARM_BIN:-} ]]; then
    sha=$(sha256sum "$FARM_BIN" | cut -d' ' -f1)
  else
    sha=$(curl -fsSL --max-time 30 "$release/evocation.sha256" | cut -d' ' -f1) || sha=
  fi
  if [[ ! $sha =~ ^[0-9a-f]{64}$ ]]; then
    if [[ -x $bin ]]; then
      log "cannot fetch the release checksum; keeping the current binary"
      return 0
    fi
    log "error: no binary, and the release cannot be fetched"
    exit 1
  fi
  if [[ -x $bin && $(cat "$root/bin/evocation.sha256" 2>/dev/null) == "$sha" ]]; then
    return 0
  fi

  if [[ -n ${FARM_BIN:-} ]]; then
    cp "$FARM_BIN" "$tmp/evocation.new"
    build=local
  else
    curl -fsSL --max-time 300 "$release/evocation" -o "$tmp/evocation.new" || true
    build=$(curl -fsSL --max-time 30 "$release/build.txt" | head -n1 | tr -cd '0-9a-f') || build=
  fi
  got=$(sha256sum "$tmp/evocation.new" 2>/dev/null | cut -d' ' -f1) || got=
  if [[ $got != "$sha" ]]; then
    rm -f "$tmp/evocation.new"
    # The release may be mid-upload; the next tick tries again.
    if [[ -x $bin ]]; then
      log "downloaded binary does not match its checksum; keeping the current one"
      return 0
    fi
    log "error: downloaded binary does not match its checksum"
    exit 1
  fi

  chmod 755 "$tmp/evocation.new"
  mv -f "$tmp/evocation.new" "$bin" # a rename: never half a binary
  rm -f "$root"/cursors/* "$root"/finds/*
  printf '%s\n' "${build:-unknown}" >"$root/bin/build.txt"
  now >"$root/bin/started_at"
  # Written last: until it is, the next tick redoes the install.
  printf '%s\n' "$sha" >"$root/bin/evocation.sha256"
  log "installed build ${build:-unknown}; counts start afresh"
}
install_binary

# Every app and variant, from `evocation list`:
#   lock-service: <description>
#     variants: buggy (default), fenced
mapfile -t targets < <("$bin" list | awk '
  /^[^ ]/ { app = substr($0, 1, index($0, ":") - 1) }
  /^  variants: / {
    sub(/^  variants: /, ""); gsub(/ \(default\)/, "")
    n = split($0, v, ", "); for (i = 1; i <= n; i++) print app " " v[i]
  }')
if [[ ${#targets[@]} -eq 0 ]]; then
  log "error: '$bin list' named no apps"
  exit 1
fi

empty='{"next_seed":0,"failures":0,"by_invariant":{},"recent":[]}'

# Corrupt state heals itself: a finds file or cursor that cannot be read (a
# full disk, a hand edit) would otherwise break every later tick. Its finds
# file is moved aside to finds/<key>.json.corrupt (replacing an older one),
# its cursor is removed, and the key starts again from seed 0.
for t in "${targets[@]}"; do
  key=${t/ /-}
  finds=$root/finds/$key.json
  cur=$root/cursors/$key
  problem=
  if [[ -f $finds ]] && ! jq -e '
      (.next_seed | type == "number" and . >= 0 and . == floor)
      and (.failures | type == "number") and (.by_invariant | type == "object")
      and (.recent | type == "array")' "$finds" >/dev/null 2>&1; then
    problem="$finds cannot be read"
  elif [[ -f $cur && ! $(cat "$cur") =~ ^[0-9]+$ ]]; then
    problem="$cur cannot be read"
  fi
  if [[ -n $problem ]]; then
    log "error: $problem; ${t/ / (}) starts again from seed 0 (old finds in $finds.corrupt)"
    [[ -f $finds ]] && mv -f "$finds" "$finds.corrupt"
    rm -f "$cur"
  fi
done

# The next seed for a key. The finds file is written before the cursor, so
# after a crash between the two the finds file is ahead: take the larger.
cursor() {
  local c f
  c=$(cat "$root/cursors/$1" 2>/dev/null || echo 0)
  f=$(jq -r '.next_seed' "$root/finds/$1.json" 2>/dev/null || echo 0)
  [[ $c =~ ^[0-9]+$ ]] || c=0
  [[ $f =~ ^[0-9]+$ ]] || f=0
  echo $((c > f ? c : f))
}

# Write a file by renaming a complete copy over it.
put() {
  cat >"$1.tmp"
  mv -f "$1.tmp" "$1"
}

# 3. Hunt until the budget is spent.
declare -A broken # keys whose hunt failed this tick: not retried until the next
started=$SECONDS
chunks=0
while true; do
  if ((SECONDS - started >= budget)); then
    log "time budget of $budget s spent"
    break
  fi
  if [[ -n $max_chunks ]] && ((chunks >= max_chunks)); then
    log "chunk limit of $max_chunks reached"
    break
  fi
  if [[ -e $root/pause ]]; then
    log "paused: $root/pause appeared; no more chunks"
    break
  fi
  # The key with the fewest seeds searched; ties go to the first listed.
  pick='' best=''
  for t in "${targets[@]}"; do
    key=${t/ /-}
    [[ -n ${broken[$key]:-} ]] && continue
    c=$(cursor "$key")
    if [[ -z $pick ]] || ((c < best)); then
      pick=$t best=$c
    fi
  done
  [[ -n $pick ]] || break
  read -r app variant <<<"$pick"
  key=$app-$variant
  chunks=$((chunks + 1)) # a failed hunt counts too: it took its turn
  from=$best
  to=$((from + chunk))

  # `hunt` exits 0 for no failure and 1 for failures; 2 is an error.
  code=0
  "$bin" hunt --app "$app" --variant "$variant" --seeds "$from..$to" \
    --all --json --swarm --jobs 1 >"$tmp/hunt.jsonl" 2>"$tmp/hunt.err" || code=$?
  finds=$root/finds/$key.json
  [[ -f $finds ]] || put "$finds" <<<"$empty"
  if [[ $code -gt 1 ]] || ! jq -cs --arg at "$(now)" --arg searched "$from..$to" \
    --argjson next "$to" --argjson keep "$recent" '
      def name: .outcome.invariant // .outcome.kind;
      .[0] as $old | .[1:] as $lines | [$lines[] | select(has("seed"))] as $new
      | if ($lines[-1].searched != $searched) or ($lines[-1].failures != ($new | length))
        then error("unexpected hunt output") else . end
      | { next_seed: $next,
          failures: ($old.failures + ($new | length)),
          by_invariant: (reduce $new[] as $f ($old.by_invariant; .[$f | name] += 1)),
          recent: ([$new | reverse[] | {seed, invariant: name, at: $at}] + $old.recent)[:$keep] }
    ' "$finds" "$tmp/hunt.jsonl" >"$finds.new"; then
    log "error: $app ($variant) seeds $from..$to: exit $code: $(head -c 500 "$tmp/hunt.err")"
    rm -f "$finds.new"
    broken[$key]=1
    continue
  fi
  mv -f "$finds.new" "$finds"
  put "$root/cursors/$key" <<<"$to" # only after the hunt and its finds
  log "$app ($variant) seeds $from..$to: $(($(wc -l <"$tmp/hunt.jsonl") - 1)) failures"
done

# 4. farm.json: one entry per app and variant, in `evocation list` order.
# One key's state can never stop the others from being published: if its
# entry cannot be built it is published as empty, and the next tick heals it.
entry() { # entry APP VARIANT NEXT_SEED FINDS_FILE
  jq -c --arg app "$1" --arg variant "$2" --argjson next "$3" '
    { app: $app, variant: $variant, seeds_searched: $next, next_seed: $next,
      failures, by_invariant, recent_finds: .recent }' "$4"
}
for t in "${targets[@]}"; do
  read -r app variant <<<"$t"
  key=$app-$variant
  finds=$root/finds/$key.json
  [[ -f $finds ]] || finds=/dev/stdin
  if ! entry "$app" "$variant" "$(cursor "$key")" "$finds" <<<"$empty" 2>/dev/null; then
    log "error: cannot read the state of $app ($variant); publishing it as empty"
    entry "$app" "$variant" 0 /dev/stdin <<<"$empty"
  fi
done | jq -s --arg updated "$(now)" --arg build "$(cat "$root/bin/build.txt")" \
  --arg started "$(cat "$root/bin/started_at")" '
  { updated_at: $updated, build: $build, build_started_at: $started,
    swarm: true, variants: . }' | put "$root/data/farm.json"
log "wrote $root/data/farm.json"

# Publish: the data repository keeps one commit, amended and force-pushed,
# so it never grows. A failed push leaves farm.json for the next tick.
if [[ -n ${FARM_NO_PUSH:-} ]]; then
  log "not pushing (FARM_NO_PUSH is set)"
  exit 0
fi
export GIT_SSH_COMMAND="ssh -i $root/ssh/deploy_key -o IdentitiesOnly=yes \
-o UserKnownHostsFile=$root/ssh/known_hosts -o StrictHostKeyChecking=yes \
-o BatchMode=yes -o ConnectTimeout=20"
git=(git -C "$root/data" -c user.name="evocation farm" -c user.email="farm@evocation.invalid")
if [[ ! -d $root/data/.git ]]; then
  "${git[@]}" init -q -b main
fi
# Every time, so a changed FARM_DATA_REPO takes effect.
if "${git[@]}" remote get-url origin >/dev/null 2>&1; then
  "${git[@]}" remote set-url origin "$data_repo"
else
  "${git[@]}" remote add origin "$data_repo"
fi
"${git[@]}" add farm.json
if "${git[@]}" rev-parse -q --verify HEAD >/dev/null; then
  "${git[@]}" commit -q --amend -m "farm.json"
else
  "${git[@]}" commit -q -m "farm.json"
fi
if ! timeout 120 "${git[@]}" push -q -f origin HEAD:main; then
  log "error: push failed; the next tick tries again"
  exit 1
fi
# Drop the amended-away commits from the local clone too.
"${git[@]}" reflog expire --expire=now --all
"${git[@]}" gc -q --prune=now
log "published farm.json"

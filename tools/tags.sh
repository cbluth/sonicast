#!/usr/bin/env bash
# Tag management behind the `make tag*` targets. Tags are named v<version> and are annotated,
# so their message is the GitHub release notes (see .github/workflows/release.yml).
#
#   tags.sh list                      local vs GitHub vs release
#   tags.sh tag   <ver> [ref] [notes] create, or move to ref (default HEAD); notes kept when moving
#   tags.sh untag <ver>               delete locally
#   tags.sh push  <ver>               GitHub's tag := local tag (the workflow rebuilds the release)
#   tags.sh push-untag <ver>          delete on GitHub (the workflow drops the release)
#   tags.sh push-all                  push every tag that's new or differs locally (never deletes)
#   tags.sh pull [force]              local tags := GitHub's (refuses to drop local-only tags unless forced)
set -euo pipefail
REMOTE=${REMOTE:-origin}

die() { echo "tags: $*" >&2; exit 1; }
short() { [ -n "$1" ] && git rev-parse --short "$1" || echo -; }
name() { [[ $1 =~ ^v?[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$ ]] || die "bad version '$1' (want 1.2.3)"; echo "v${1#v}"; }

# GitHub's tags as "name object commit" lines (one ls-remote; annotated tags have a ^{} peeled line)
remote_tags() {
  git ls-remote --tags "$REMOTE" | awk '
    { n = $2; sub("refs/tags/", "", n) }
    n ~ /\^\{\}$/ { sub(/\^\{\}$/, "", n); peel[n] = $1; next }
    { obj[n] = $1 }
    END { for (n in obj) print n, obj[n], (n in peel ? peel[n] : obj[n]) }'
}
remote_obj() { remote_tags | awk -v t="$1" '$1 == t { print $2 }'; }
local_obj() { git rev-parse -q --verify "refs/tags/$1" || true; }

# release tag names, best effort: gh if present, else the public API; prints nothing if unknown
releases() {
  if command -v gh >/dev/null && gh auth status >/dev/null 2>&1; then gh release list --limit 200 --json tagName -q '.[].tagName'; return; fi
  local url slug; url=$(git remote get-url "$REMOTE")
  slug=$(sed -E 's#^(git@github\.com:|https://github\.com/)##; s#\.git$##' <<<"$url")
  [ "$slug" != "$url" ] || return 0
  curl -fsS --max-time 5 "https://api.github.com/repos/$slug/releases?per_page=100" 2>/dev/null \
    | grep -o '"tag_name": *"[^"]*"' | sed 's/.*"\([^"]*\)"$/\1/' || true
}

cmd_list() {
  local rt rel main; rt=$(remote_tags); rel=$(releases); main=$(git rev-parse -q --verify "$REMOTE/main" || true)
  local relknown=1; [ -n "$rel" ] || { relknown=0; }
  { git for-each-ref refs/tags --format='%(refname:short)'; awk '{ print $1 }' <<<"$rt"; } | sort -uV | {
    printf '%-12s %-9s %-9s %-13s %-8s %s\n' TAG LOCAL GITHUB STATUS RELEASE NOTES
    while read -r t; do
      [ -n "$t" ] || continue
      local lo lc ro rc st r notes
      lo=$(local_obj "$t"); lc=$([ -n "$lo" ] && git rev-parse "$t^{commit}" || true)
      ro=$(awk -v t="$t" '$1 == t { print $2 }' <<<"$rt"); rc=$(awk -v t="$t" '$1 == t { print $3 }' <<<"$rt")
      if   [ -z "$ro" ]; then st="local only"
      elif [ -z "$lo" ]; then st="GitHub only"
      elif [ "$lo" = "$ro" ]; then st="in sync"
      elif [ "$lc" = "$rc" ]; then st="notes differ"
      else st="moved"; fi
      if [ $relknown = 0 ]; then r="?"; elif grep -qxF "$t" <<<"$rel"; then r=yes; else r=no; fi
      notes=$([ -n "$lo" ] && git tag -l --format='%(contents:subject)' "$t" || echo)
      local lcs rcs; lcs=$(short "$lc"); rcs=$(short "$rc")
      [ -n "$lc" ] && [ "$lc" = "$main" ] && lcs+="*"
      [ -n "$rc" ] && [ "$rc" = "$main" ] && rcs+="*"
      printf '%-12s %-9s %-9s %-13s %-8s %s\n' "$t" "$lcs" "$rcs" "$st" "$r" "$notes"
    done
    echo "(* = the commit main is on; GitHub column as of now, main as of your last fetch/push)"
  }
}

cmd_tag() {
  local t ref notes commit old oldnotes; t=$(name "$1"); ref=${2:-HEAD}; notes=${3:-}
  commit=$(git rev-parse -q --verify "$ref^{commit}") || die "no commit '$ref'"
  old=$(local_obj "$t")
  if [ -n "$old" ]; then
    oldnotes=$(git tag -l --format='%(contents)' "$t")
    [ -n "$notes" ] || notes=$oldnotes
    if [ "$(git rev-parse "$t^{commit}")" = "$commit" ] && [ "$notes" = "$oldnotes" ]; then echo "$t unchanged ($(short "$commit"))"; return; fi
    local was; was=$(git rev-parse "$old^{commit}")
    git tag -f -a "$t" -m "$notes" "$commit" >/dev/null
    if [ "$was" = "$commit" ]; then echo "$t: notes updated ($(short "$commit"))  (local; make push-tag V=${t#v} to publish)"
    else echo "$t: $(short "$was") → $(short "$commit")  (local; make push-tag V=${t#v} to publish)"; fi
  else
    [ -n "$notes" ] || die "new tag $t needs NOTES=\"...\" (they become the release notes)"
    git tag -a "$t" -m "$notes" "$commit"
    echo "$t → $(short "$commit")  (local; make push-tag V=${t#v} to publish)"
  fi
  # the release workflow refuses a tag whose Cargo.toml version differs
  local cv; cv=$(git show "$commit:Cargo.toml" 2>/dev/null | sed -n 's/^version = "\(.*\)"/\1/p' | head -1)
  [ "v$cv" = "$t" ] || echo "warning: Cargo.toml at $(short "$commit") says version $cv, so the release build for $t will fail" >&2
}

cmd_untag() {
  local t; t=$(name "$1")
  [ -n "$(local_obj "$t")" ] || die "no local tag $t"
  git tag -d "$t"
}

push_one() {   # $1 = full tag name
  local t=$1 lo ro; lo=$(local_obj "$t"); [ -n "$lo" ] || die "no local tag $t (make tag V=${t#v} first)"
  ro=$(remote_obj "$t")
  if [ "$lo" = "$ro" ]; then echo "$t already up to date on GitHub"; return; fi
  git push -f "$REMOTE" "refs/tags/$t"
  if [ -n "$ro" ]; then echo "$t replaced on GitHub: the release workflow rebuilds its release"; else echo "$t pushed: the release workflow builds its release"; fi
}
cmd_push() { push_one "$(name "$1")"; }

cmd_push_untag() {
  local t; t=$(name "$1")
  [ -n "$(remote_obj "$t")" ] || { echo "$t isn't on GitHub"; return; }
  git push "$REMOTE" ":refs/tags/$t"
  echo "$t deleted on GitHub: the release workflow drops its release (local tag kept; make untag V=${t#v} to drop it)"
}

cmd_push_all() {
  local rt t n=0; rt=$(remote_tags)
  for t in $(git for-each-ref refs/tags --format='%(refname:short)' | sort -V); do
    [ "$(local_obj "$t")" = "$(awk -v t="$t" '$1 == t { print $2 }' <<<"$rt")" ] && continue
    push_one "$t"; n=$((n + 1))
  done
  [ $n -gt 0 ] || echo "all local tags already match GitHub"
}

cmd_pull() {
  local force=${1:-} rt only; rt=$(remote_tags)
  only=$(git for-each-ref refs/tags --format='%(refname:short)' | while read -r t; do awk -v t="$t" '$1 == t { f = 1 } END { exit !f }' <<<"$rt" || echo "$t"; done)
  if [ -n "$only" ] && [ -z "$force" ]; then
    die "these local tags aren't on GitHub and would be deleted: $(echo $only). Push them (make push-tags) or rerun with FORCE=1"
  fi
  git fetch "$REMOTE" --prune --prune-tags --force --quiet
  echo "local tags now match GitHub"; cmd_list
}

case "${1:-}" in
  list) cmd_list ;;
  tag) [ -n "${2:-}" ] || die "usage: make tag V=1.2.3 [REF=HEAD] [NOTES=...]"; cmd_tag "$2" "${3:-}" "${4:-}" ;;
  untag) [ -n "${2:-}" ] || die "usage: make untag V=1.2.3"; cmd_untag "$2" ;;
  push) [ -n "${2:-}" ] || die "usage: make push-tag V=1.2.3"; cmd_push "$2" ;;
  push-untag) [ -n "${2:-}" ] || die "usage: make push-untag V=1.2.3"; cmd_push_untag "$2" ;;
  push-all) cmd_push_all ;;
  pull) cmd_pull "${2:-}" ;;
  *) sed -n '2,13p' "$0"; exit 1 ;;
esac

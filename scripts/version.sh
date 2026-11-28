#!/usr/bin/env bash
# Melissa's release version from git (DECISIONS 2026-11-28 "Release versions: YY.MM.N"; the Rust
# side is crates/version, which parses and orders the same strings).
#
#   scripts/version.sh               the version of HEAD as an edge build: YY.MM.N-edge.C+g<sha>
#   scripts/version.sh --tag vX      check a release tag (vYY.MM.N or vYY.MM.N-beta.K) and print X:
#                                    the right form, newer than every other release tag, and (when
#                                    known) the commit HEAD is and one on origin/master
#   scripts/version.sh --valid X     exit 0 if X is a release version (YY.MM.N or YY.MM.N-beta.K)
#
# Edge: C is the number of commits in HEAD's history (git rev-list --count; it only grows along
# master), and YY.MM.N is the stable release the build leads to, the later of
#   - the newest release tag in HEAD's history: vYY.MM.N gives YY.MM.(N+1), vYY.MM.N-beta.K gives
#     YY.MM.N (edge sorts after the betas, before their stable);
#   - the month of HEAD's commit (UTC): YY.MM.0.
# Needs the full history and the tags (CI: actions/checkout with fetch-depth: 0).
set -euo pipefail

TAG_RE='^v([1-9][0-9])\.(0[1-9]|1[0-2])\.(0|[1-9][0-9]*)(-beta\.([1-9][0-9]*))?$'

die() { echo "version: $*" >&2; exit 1; }

# key vTAG: a fixed-width key that sorts like the versions (stable after its betas).
key() {
    [[ $1 =~ $TAG_RE ]] || return 1
    local y=${BASH_REMATCH[1]} m=${BASH_REMATCH[2]} n=${BASH_REMATCH[3]} k=${BASH_REMATCH[5]}
    if [ -n "$k" ]; then
        printf '%02d%02d%09d0%09d\n' "$((10#$y))" "$((10#$m))" "$((10#$n))" "$((10#$k))"
    else
        printf '%02d%02d%09d1%09d\n' "$((10#$y))" "$((10#$m))" "$((10#$n))" 0
    fi
}

# release_tags [git tag args]: "key tag" lines for every well-formed release tag, oldest first.
release_tags() {
    local t
    git tag --list 'v*' "$@" | while read -r t; do
        if k=$(key "$t"); then echo "$k $t"; fi
    done | sort
}

edge() {
    [ "$(git rev-parse --is-shallow-repository)" = false ] \
        || die "a shallow clone can't count commits; fetch the full history (fetch-depth: 0)"
    local newest y=0 m=0 n=0 dy dm count sha
    newest=$(release_tags --merged HEAD | tail -n 1 | cut -d' ' -f2)
    if [ -n "$newest" ]; then
        [[ $newest =~ $TAG_RE ]]
        y=$((10#${BASH_REMATCH[1]})) m=$((10#${BASH_REMATCH[2]})) n=$((10#${BASH_REMATCH[3]}))
        [ -n "${BASH_REMATCH[5]}" ] || n=$((n + 1))
    fi
    read -r dy dm < <(TZ=UTC git log -1 --format=%cd --date=format-local:'%y %m' HEAD)
    dy=$((10#$dy)) dm=$((10#$dm))
    if [ "$dy" -gt "$y" ] || { [ "$dy" -eq "$y" ] && [ "$dm" -gt "$m" ]; }; then
        y=$dy m=$dm n=0
    fi
    count=$(git rev-list --count HEAD)
    sha=$(git rev-parse --short HEAD)
    printf '%d.%02d.%d-edge.%d+g%s\n' "$y" "$m" "$n" "$count" "$sha"
}

tag() {
    local t=$1 own other
    own=$(key "$t") || die "'$t' is not a release tag: want vYY.MM.N or vYY.MM.N-beta.K (e.g. v26.12.0, v26.12.0-beta.1)"
    other=$(release_tags | awk -v t="$t" '$2 != t' | tail -n 1)
    if [ -n "$other" ] && [[ ! "${other%% *}" < "$own" ]]; then
        die "$t is not newer than the existing tag ${other#* }"
    fi
    if git rev-parse -q --verify "refs/tags/$t" >/dev/null; then
        [ "$(git rev-parse "$t^{commit}")" = "$(git rev-parse HEAD)" ] \
            || die "$t is not the commit checked out (HEAD)"
    fi
    if git rev-parse -q --verify refs/remotes/origin/master >/dev/null; then
        git merge-base --is-ancestor HEAD refs/remotes/origin/master \
            || die "$t is not on master: releases are cut from master commits"
    fi
    echo "${t#v}"
}

case "${1:-}" in
"") edge ;;
--tag) [ "$#" = 2 ] || die "usage: version.sh --tag vYY.MM.N[-beta.K]"; tag "$2" ;;
--valid) [ "$#" = 2 ] || die "usage: version.sh --valid YY.MM.N[-beta.K]"; key "v$2" >/dev/null ;;
*) die "usage: version.sh [--tag vYY.MM.N[-beta.K] | --valid YY.MM.N[-beta.K]]" ;;
esac

#!/usr/bin/env bash
# Tests for scripts/version.sh in a throwaway git repository (no network): `just container-test`.
# The order of what it prints is checked with crates/version's own rules there (cargo tests);
# here the edge base, the counter and the tag checks.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
v="$here/version.sh"
fails=0
eq() { # description, want, got
    if [ "$2" = "$3" ]; then echo "ok: $1"; else echo "FAIL: $1"$'\n'"  want: $2"$'\n'"  got:  $3"; fails=$((fails + 1)); fi
}

repo=$(mktemp -d)
trap 'rm -rf "$repo"' EXIT
cd "$repo" || exit 1
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
git init -q -b master .
git config user.name test
git config user.email test@example.com
git config tag.gpgSign false
git config commit.gpgSign false
commit() { # commit <UTC date>: an empty commit made then
    GIT_AUTHOR_DATE="$1T12:00:00Z" GIT_COMMITTER_DATE="$1T12:00:00Z" git commit -q --allow-empty -m "$1"
}
edge() { "$v" | sed 's/+g[0-9a-f]*$/+g/'; }

commit 2026-11-20
commit 2026-11-21
eq "no tags: the commit's month" "26.11.0-edge.2+g" "$(edge)"
eq "the sha is HEAD's" "+g$(git rev-parse --short HEAD)" "$("$v" | sed 's/.*\(+g.*\)/\1/')"
commit 2026-12-02
eq "a new month moves the base" "26.12.0-edge.3+g" "$(edge)"
git tag v26.12.0-beta.1
eq "on the beta's commit: after its betas, before its stable" "26.12.0-edge.3+g" "$(edge)"
commit 2026-12-03
git tag v26.12.0-beta.2
commit 2026-12-04
eq "after a later beta: the counter keeps growing" "26.12.0-edge.5+g" "$(edge)"
git tag v26.12.0
eq "on the stable's commit: the next patch" "26.12.1-edge.5+g" "$(edge)"
commit 2026-12-20
eq "after the stable" "26.12.1-edge.6+g" "$(edge)"
commit 2027-01-05
eq "a new month after a stable: that month" "27.01.0-edge.7+g" "$(edge)"
git tag v26.12.1
commit 2027-01-06
eq "a late patch release doesn't go back below the month" "27.01.0-edge.8+g" "$(edge)"
git tag nightly-x
git tag v0.0.3
eq "other tags are ignored" "27.01.0-edge.8+g" "$(edge)"
# A tag on another branch is not in HEAD's history.
git checkout -q -b side
commit 2027-01-07
git tag v27.02.0
git checkout -q master
eq "tags outside HEAD's history are ignored" "27.01.0-edge.8+g" "$(edge)"
git tag -d v27.02.0 >/dev/null

# --tag: the form, newer than every other release tag, the commit checked out.
eq "--tag prints the version" "27.01.0-beta.1" "$("$v" --tag v27.01.0-beta.1 2>&1)"
eq "--tag refuses an older version" "version: v26.12.0-beta.3 is not newer than the existing tag v26.12.1" \
    "$("$v" --tag v26.12.0-beta.3 2>&1)"
for bad in v26.1.0 26.12.0 v26.12.0-rc.1 v26.12.0-beta.0 v26.12.00 v2026.12.0 v26.13.0 "v26.12.0;x"; do
    eq "--tag refuses $bad" no "$(if "$v" --tag "$bad" >/dev/null 2>&1; then echo yes; else echo no; fi)"
done
git tag v27.01.0-beta.1 HEAD~1
eq "--tag refuses a tag that isn't HEAD" "version: v27.01.0-beta.1 is not the commit checked out (HEAD)" \
    "$("$v" --tag v27.01.0-beta.1 2>&1)"
git tag -d v27.01.0-beta.1 >/dev/null
git tag v27.01.0-beta.1
eq "--tag accepts its own tag on HEAD" "27.01.0-beta.1" "$("$v" --tag v27.01.0-beta.1 2>&1)"
# origin/master known: the tag must be on it.
git update-ref refs/remotes/origin/master HEAD~1
eq "--tag refuses a commit that isn't on master" "version: v27.01.0-beta.1 is not on master: releases are cut from master commits" \
    "$("$v" --tag v27.01.0-beta.1 2>&1)"
git update-ref refs/remotes/origin/master HEAD
eq "--tag accepts a commit on master" "27.01.0-beta.1" "$("$v" --tag v27.01.0-beta.1 2>&1)"
eq "--valid stable" yes "$(if "$v" --valid 27.01.0; then echo yes; else echo no; fi)"
eq "--valid edge is not a release" no "$(if "$v" --valid 27.01.0-edge.3+gabc >/dev/null 2>&1; then echo yes; else echo no; fi)"

# A shallow clone can't count: it says so instead of printing a wrong version.
git clone -q --depth 1 "file://$repo" "$repo/shallow" 2>/dev/null
eq "shallow clone refused" no "$(if (cd "$repo/shallow" && "$v" >/dev/null 2>&1); then echo yes; else echo no; fi)"

echo "$fails failed"
[ "$fails" = 0 ]

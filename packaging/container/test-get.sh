#!/bin/sh
# Tests for get.sh (the one-line installer): arguments and environment, which image, the host checks,
# the signature-checked pull, the install files from the image and the upgrade path. id, uname,
# systemctl and podman are stubs; podman's stub plays the registry and the signature check (cosign
# signatures, checked against the key in the policy get.sh hands it). No root, no network.
# POSIX sh like get.sh: `just container-test`, or `sh` / `dash packaging/container/test-get.sh`.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
GET_SH_SOURCED=yes
# shellcheck source=get.sh
. "$root/get.sh"
set +e

fails=0
eq() { # description, want, got
    if [ "$2" = "$3" ]; then echo "ok: $1"; else printf 'FAIL: %s\n  want: %s\n  got:  %s\n' "$1" "$2" "$3"; fails=$((fails + 1)); fi
}
has() { # description, needle, haystack
    case "$3" in *"$2"*) echo "ok: $1" ;; *) printf 'FAIL: %s\n  want: %s\n  in:   %s\n' "$1" "$2" "$3"; fails=$((fails + 1)) ;; esac
}
yes_no() { if "$@" >/dev/null 2>&1; then echo yes; else echo no; fi; }

t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
bin=$t/bin
mkdir -p "$bin" "$t/only" "$t/systemd" "$t/tmp" "$t/state" "$t/libexec" "$t/local"
# Stubs, steered by FAKE_* variables; podman logs its arguments to $FAKE_LOG.
cat > "$bin/id" <<'EOF'
#!/bin/sh
echo "${FAKE_UID:-0}"
EOF
cat > "$bin/uname" <<'EOF'
#!/bin/sh
echo "${FAKE_OS:-Linux}"
EOF
# GitHub's releases API: serves the file $FAKE_RELEASES (none: an empty answer) with HTTP status
# $FAKE_HTTP (200); FAKE_CURL_FAIL makes it fail like a network error.
cat > "$bin/curl" <<'EOF'
#!/bin/sh
echo "curl $*" >> "$FAKE_LOG"
out=
while [ "$#" -gt 0 ]; do
    case "$1" in -o) out=$2; shift ;; esac
    shift
done
[ -z "${FAKE_CURL_FAIL:-}" ] || { echo "curl: (6) Could not resolve host: api.github.com" >&2; exit 6; }
[ -z "$out" ] || cat "${FAKE_RELEASES:-/dev/null}" > "$out"
printf '%s' "${FAKE_HTTP:-200}"
EOF
cat > "$bin/systemctl" <<'EOF'
#!/bin/sh
[ "$*" = "is-active -q melissa.service" ] && [ "${FAKE_ACTIVE:-no}" = yes ]
EOF
# The registry: $FAKE_REG/<tag>/{id,signed-by,root/}. signed-by is the public key whose private half
# signed that image. Local storage: $FAKE_LOCAL/<tag> holds the image ID that tag names.
cat > "$bin/podman" <<'EOF'
#!/bin/sh
echo "$*" >> "$FAKE_LOG"
repo=ghcr.io/svin24/melissa
tag_of() { case "$1" in "$repo":*) echo "${1#"$repo":}" ;; "$repo"@sha256:*) echo "${1#"$repo"@}" ;; *) echo "-" ;; esac; }
case "$1" in
version) echo "${FAKE_PODMAN-5.4.2}" ;;
pull)
    shift; policy=; ref=
    while [ "$#" -gt 0 ]; do
        case "$1" in --signature-policy) policy=$2; shift ;; -*) ;; *) ref=$1 ;; esac
        shift
    done
    echo "Trying to pull $ref..." >&2
    tag=$(tag_of "$ref")
    if [ ! -d "$FAKE_REG/$tag" ]; then
        echo "Error: initializing source docker://$ref: reading manifest $tag in $repo: manifest unknown" >&2; exit 125
    fi
    # podman reads the cosign signatures only when registries.d says so (HOME or XDG_CONFIG_HOME).
    rd=${XDG_CONFIG_HOME:-$HOME/.config}/containers/registries.d
    grep -qs "use-sigstore-attachments: true" "$rd"/*.yaml \
        || { echo "Error: Source image rejected: A signature was required, but no signature exists" >&2; exit 125; }
    [ -r "$policy" ] || { echo "Error: open $policy: no such file or directory" >&2; exit 125; }
    grep -q '"default":\[{"type":"reject"}\]' "$policy" || { echo "Error: the test wants a reject-by-default policy" >&2; exit 125; }
    key=$(sed -n 's/.*"keyPath":"\([^"]*\)".*/\1/p' "$policy")
    if ! cmp -s "$key" "$FAKE_REG/$tag/signed-by"; then
        echo "Error: copying system image from manifest list: Source image rejected: cryptographic signature verification failed: invalid signature when validating ASN.1 encoded signature" >&2
        exit 125
    fi
    echo "Getting image source signatures" >&2
    echo "Copying blob sha256:0123" >&2
    if [ -n "${FAKE_NET_ERROR:-}" ]; then echo "Error: reading blob sha256:0123: connection reset by peer" >&2; exit 125; fi
    echo "Writing manifest to image destination" >&2
    cp "$FAKE_REG/$tag/id" "$FAKE_LOCAL/$tag"
    cat "$FAKE_REG/$tag/id" ;;
image)
    # image inspect --format {{.Id}} REF
    tag=$(tag_of "$5")
    [ -r "$FAKE_LOCAL/$tag" ] || exit 125
    cat "$FAKE_LOCAL/$tag" ;;
create)
    for a in "$@"; do id=$a; done
    echo "ctr-$id" ;;
cp)
    id=${2%%:*}; id=${id#ctr-}; src=${2#*:}
    for d in "$FAKE_REG"/*/; do
        [ "$(cat "$d/id")" = "$id" ] || continue
        [ -d "$d/root$src" ] || { echo "Error: $src: no such file or directory" >&2; exit 125; }
        cp -R "$d/root$src" "$3"; exit 0
    done
    exit 125 ;;
rm) ;;
tag) tag=$(tag_of "$3"); echo "$2" > "$FAKE_LOCAL/$tag" ;;
*) exit 125 ;;
esac
EOF
chmod +x "$bin"/*
ln -s "$bin/id" "$bin/uname" "$t/only/"
export FAKE_LOG="$t/podman.log" FAKE_REG="$t/reg" FAKE_LOCAL="$t/local"
PATH=$bin:$PATH
SYSTEMD_RUN=$t/systemd
STATE=$t/state
LIBEXEC=$t/libexec

# The registry's images. Each one's install.sh reports what it got, and which image the tag named
# while it ran.
key=$here/melissa-signing.pub
printf -- '-----BEGIN PUBLIC KEY-----\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEnotMelissasKeyAtAllxxxxxxxxxxxxxxx\n-----END PUBLIC KEY-----\n' > "$t/other.pub"
image() { # tag id signed-by [no-install]
    mkdir -p "$FAKE_REG/$1/root/usr/share/melissa/install"
    echo "$2" > "$FAKE_REG/$1/id"
    cp "$3" "$FAKE_REG/$1/signed-by"
    [ "${4:-}" = no-install ] && { rm -rf "$FAKE_REG/$1/root/usr"; return; }
    cat > "$FAKE_REG/$1/root/usr/share/melissa/install/install.sh" <<EOF
#!/bin/bash
echo "ran install.sh of $2"
echo "args=\$*"
echo "env=CHANNEL:\${CHANNEL:-} IMAGE:\${IMAGE:-} UI_PORT:\${UI_PORT:-} VERIFY:\${VERIFY:-}"
echo "here=\$(cd "\$(dirname "\$0")" && pwd)"
echo "tag edge names: \$(cat "$FAKE_LOCAL/edge" 2>/dev/null)"
if read -r line; then echo "stdin=\$line"; else echo "stdin=empty"; fi
exit "\${FAKE_INSTALL_STATUS:-0}"
EOF
}
edge_id=1111111111111111111111111111111111111111111111111111111111111111
image edge "$edge_id" "$key"
image 26.12.0 2222222222222222222222222222222222222222222222222222222222222222 "$key"
image tampered 3333333333333333333333333333333333333333333333333333333333333333 "$t/other.pub"
image old 4444444444444444444444444444444444444444444444444444444444444444 "$key" no-install
b1_id=5555555555555555555555555555555555555555555555555555555555555555
b2_id=6666666666666666666666666666666666666666666666666666666666666666
n1_id=7777777777777777777777777777777777777777777777777777777777777777
image 26.12.0-beta.1 "$b1_id" "$key"
image 26.12.0-beta.2 "$b2_id" "$key"
image 26.12.1-beta.1 "$n1_id" "$key"

# GitHub's releases JSON as the API prints it (nested objects, text with commas and quotes, a body that
# mentions the keys). releases "TAG:pre|rel" ...: newest first, as the API lists them.
releases() {
    printf '['
    sep=
    for r in "$@"; do
        printf '%s\n  {\n    "url": "https://api.github.com/repos/svin24/melissa/releases/1",\n' "$sep"
        printf '    "author": {\n      "login": "someone",\n      "type": "User"\n    },\n'
        printf '    "tag_name": "%s",\n    "target_commitish": "master",\n    "name": "%s",\n' "${r%%:*}" "${r%%:*}"
        printf '    "draft": false,\n    "prerelease": %s,\n' "$([ "${r##*:}" = pre ] && echo true || echo false)"
        printf '    "assets": [\n      {\n        "name": "a",\n        "uploader": { "login": "x" }\n      }\n    ],\n'
        printf '    "body": "Notes, with \\"tag_name\\": \\"v99.12.9\\", \\"prerelease\\": true and more"\n  }'
        sep=,
    done
    printf '\n]\n'
}

# --- the pinned key ----------------------------------------------------------------------------
eq "key: get.sh pins melissa-signing.pub (trust.sh's key)" "$(cat "$key")" "$MELISSA_KEY"

# --- the host checks -------------------------------------------------------------------------
eq "host: everything there" "" "$(host_problems)"
eq "host: not root" "run as root (curl ... | sudo sh)" "$(FAKE_UID=1000; export FAKE_UID; host_problems)"
eq "host: not Linux" "Melissa's container install needs Linux" "$(FAKE_OS=Darwin; export FAKE_OS; host_problems)"
eq "host: podman 4" "podman 4.9.3 is too old: need 5.0 or newer (Quadlet)" "$(FAKE_PODMAN=4.9.3; export FAKE_PODMAN; host_problems)"
eq "host: podman 10" "" "$(FAKE_PODMAN=10.0.1; export FAKE_PODMAN; host_problems)"
eq "host: unreadable podman version" "could not read podman's version" "$(FAKE_PODMAN=; export FAKE_PODMAN; host_problems)"
eq "host: no systemd" "systemd is not running as PID 1" "$(SYSTEMD_RUN=$t/none; host_problems)"
# shellcheck disable=SC2123 # on purpose: a PATH without curl, bash and podman
eq "host: tools missing" "curl is not installed
bash is not installed
podman is not installed (need 5.0 or newer)" "$(PATH=$t/only; host_problems)"

# --- which image -----------------------------------------------------------------------------
pick() { (unset CHANNEL IMAGE; for kv in "$@"; do export "${kv?}"; done; pick_image 2>&1) }
eq "image: edge by default" ghcr.io/svin24/melissa:edge "$(pick)"
eq "image: CHANNEL=beta" ghcr.io/svin24/melissa:beta "$(pick CHANNEL=beta)"
eq "image: CHANNEL=stable" ghcr.io/svin24/melissa:stable "$(pick CHANNEL=stable)"
eq "image: unknown channel" "melissa-get: CHANNEL must be edge, beta or stable" "$(pick CHANNEL=nightly)"
eq "image: IMAGE wins" ghcr.io/svin24/melissa:26.12.0 "$(pick CHANNEL=beta IMAGE=ghcr.io/svin24/melissa:26.12.0)"
d=sha256:$edge_id
eq "image: by digest" "ghcr.io/svin24/melissa@$d" "$(pick IMAGE=ghcr.io/svin24/melissa@$d)"
# shellcheck disable=SC2016 # literal: a command substitution must be refused, not run
for bad in localhost/melissa:dev ghcr.io/svin24/melissa-fork:edge ghcr.io/svin24/melissa: 'ghcr.io/svin24/melissa:a;b' \
    'ghcr.io/svin24/melissa:$(x)' ghcr.io/svin24/melissa:-x ghcr.io/svin24/melissa@sha256:abc; do
    eq "image: refuses IMAGE=$bad" no "$(yes_no pick IMAGE="$bad")"
done
echo 'IMAGE=ghcr.io/svin24/melissa:stable' > "$STATE/install.env"
eq "image: a reinstall keeps the recorded image" ghcr.io/svin24/melissa:stable "$(pick)"
eq "image: CHANNEL on a reinstall wins" ghcr.io/svin24/melissa:edge "$(pick CHANNEL=edge)"
echo 'IMAGE=localhost/melissa:latest' > "$STATE/install.env"
has "image: a recorded local build is not replaced silently" "not Melissa's published image" "$(pick)"
eq "image: ...CHANNEL moves it to the published one" ghcr.io/svin24/melissa:beta "$(pick CHANNEL=beta)"
rm -f "$STATE/install.env"

# --- the signature-checked pull --------------------------------------------------------------
v=$t/v; mkdir -p "$v"
trust_files "$v"
eq "trust: the key file is the pinned key" yes "$(yes_no cmp -s "$v/melissa.pub" "$key")"
eq "trust: the policy rejects everything else" yes "$(yes_no grep -q '"default":\[{"type":"reject"}\]' "$v/policy.json")"
eq "trust: the policy names the key file" yes "$(yes_no grep -qF "\"keyPath\":\"$v/melissa.pub\"" "$v/policy.json")"
eq "trust: the policy is valid JSON" yes "$(yes_no python3 -I -c 'import json,sys; json.load(open(sys.argv[1]))' "$v/policy.json")"
eq "trust: registries.d reads cosign signatures" yes "$(yes_no grep -qx '    use-sigstore-attachments: true' "$v/.config/containers/registries.d/melissa.yaml")"
eq "trust: nothing written outside its directory" "" "$(ls -A "$STATE")$(ls -A "$LIBEXEC")"
# Under set -e, as get.sh runs (a failing podman must not cut the error handling short).
vp() { (set -e; verified_pull "$@"); }
: > "$FAKE_LOG"
eq "pull: a signed image gives its ID" "$edge_id" "$(vp ghcr.io/svin24/melissa:edge "$v" 2>/dev/null)"
eq "pull: under get.sh's policy" yes "$(yes_no grep -qF "pull --signature-policy $v/policy.json ghcr.io/svin24/melissa:edge" "$FAKE_LOG")"
out=$(vp ghcr.io/svin24/melissa:tampered "$v" 2>&1)
eq "pull: signed with another key: refused" 1 "$?"
has "pull: ...says so" "REFUSED: ghcr.io/svin24/melissa:tampered does not carry a valid signature from Melissa's key" "$out"
has "pull: ...shows podman's reason" "cryptographic signature verification failed" "$out"
rm "$v/.config/containers/registries.d/melissa.yaml"
eq "pull: without the registries.d entry: refused (fails closed)" no "$(yes_no vp ghcr.io/svin24/melissa:edge "$v")"
trust_files "$v"
out=$(vp ghcr.io/svin24/melissa:beta "$v" 2>&1)
eq "pull: no beta release: refused" 1 "$?"
has "pull: ...says there are no releases on the beta channel yet" "there are no releases on the beta channel yet" "$out"
has "pull: ...points to edge" "Use the edge channel" "$out"
has "pull: no stable release either" "there are no releases on the stable channel yet" "$(vp ghcr.io/svin24/melissa:stable "$v" 2>&1)"
out=$(FAKE_NET_ERROR=yes; export FAKE_NET_ERROR; vp ghcr.io/svin24/melissa:edge "$v" 2>&1)
has "pull: a network error after the check is a download error" "could not download ghcr.io/svin24/melissa:edge" "$out"
eq "pull: ...not a refused signature" no "$(yes_no grep -q REFUSED <<EOF
$out
EOF
)"
has "pull: another missing tag" "ghcr.io/svin24/melissa:26.13.0 is not in the registry" "$(vp ghcr.io/svin24/melissa:26.13.0 "$v" 2>&1)"
rm -f "$FAKE_LOCAL"/*

# --- the install files from the image ----------------------------------------------------------
mkdir -p "$t/x1"
(set -e; extract "$edge_id" "$t/x1")
eq "extract: install.sh from the image" yes "$(yes_no grep -q "ran install.sh of $edge_id" "$t/x1/install/install.sh")"
mkdir -p "$t/x2"
out=$( (set -e; extract 4444444444444444444444444444444444444444444444444444444444444444 "$t/x2") 2>&1)
eq "extract: an image without install files: refused" 1 "$?"
has "extract: ...says so" "the image has no install files in /usr/share/melissa/install" "$out"

# --- main ------------------------------------------------------------------------------------
# In a subshell (it exits); TMPDIR shows that the temporary directory goes away.
run_main() { (set -e; TMPDIR=$t/tmp; main "$@") 2>&1; }
: > "$FAKE_LOG"
out=$(echo "from stdin" | CHANNEL=edge UI_PORT=8090 run_main --preflight)
eq "main: install.sh's status" 0 "$?"
has "main: says what it does first" "melissa-get: Melissa container install: check this host, pull Melissa's signed image" "$out"
has "main: names the uninstall" "$LIBEXEC/uninstall.sh" "$out"
has "main: signature ok" "signature ok: image 111111111111" "$out"
has "main: runs the verified image's install.sh" "ran install.sh of $edge_id" "$out"
has "main: --preflight passed on" "args=--preflight" "$out"
has "main: settings passed on" "env=CHANNEL:edge IMAGE: UI_PORT:8090 VERIFY:" "$out"
has "main: from the temporary directory" "here=$t/tmp/melissa-get." "$out"
has "main: install.sh gets no stdin" "stdin=empty" "$out"
eq "main: temporary directory removed" "" "$(ls -A "$t/tmp")"
eq "main: the container it copied from is removed" yes "$(yes_no grep -qx "rm -f ctr-$edge_id" "$FAKE_LOG")"
out=$(FAKE_INSTALL_STATUS=3 run_main)
eq "main: install.sh fails: same status" 3 "$?"
has "main: no argument: none passed" "args=
" "$out"
eq "main: temporary directory removed after a failure" "" "$(ls -A "$t/tmp")"
out=$(IMAGE=ghcr.io/svin24/melissa:26.12.0 VERIFY=no run_main)
has "main: IMAGE: that image's install.sh" "ran install.sh of 2222222222222222222222222222222222222222222222222222222222222222" "$out"
has "main: VERIFY=no: get.sh checks anyway" "get.sh checks the signature anyway" "$out"

# A signature mismatch: nothing from the image is opened or run.
: > "$FAKE_LOG"
out=$(IMAGE=ghcr.io/svin24/melissa:tampered run_main)
eq "main: wrong signature: exit 1" 1 "$?"
has "main: wrong signature: REFUSED" "REFUSED: ghcr.io/svin24/melissa:tampered does not carry a valid signature" "$out"
eq "main: wrong signature: no install.sh ran" no "$(yes_no grep -q 'ran install.sh' <<EOF
$out
EOF
)"
eq "main: wrong signature: the image was never opened" no "$(yes_no grep -qE '^(create|cp) ' "$FAKE_LOG")"
eq "main: wrong signature: temporary directory removed" "" "$(ls -A "$t/tmp")"

# --- beta and stable are GitHub releases ---------------------------------------------------------
# The newest of each kind, by version (not by list order); beta follows stable.
rv() { releases "$@" | release_version "$ch"; }
ch=stable
eq "releases: stable is the newest release, not a pre-release" 26.12.0 "$(rv v26.12.1-beta.1:pre v26.12.0:rel v26.12.0-beta.2:pre v26.11.3:rel)"
eq "releases: stable ignores pre-releases only" "" "$(rv v26.12.1-beta.1:pre v26.12.0-beta.2:pre)"
eq "releases: stable by version, not list order" 26.12.1 "$(rv v26.12.0:rel v26.12.1:rel v26.11.9:rel)"
eq "releases: 26.12.10 is newer than 26.12.9" 26.12.10 "$(rv v26.12.9:rel v26.12.10:rel)"
ch=beta
eq "releases: beta is the newest pre-release when it is ahead" 26.12.1-beta.1 "$(rv v26.12.1-beta.1:pre v26.12.0:rel v26.12.0-beta.2:pre)"
eq "releases: beta follows a stable that is newer" 26.12.0 "$(rv v26.12.0:rel v26.12.0-beta.2:pre v26.12.0-beta.1:pre)"
eq "releases: beta.10 is newer than beta.9" 26.12.0-beta.10 "$(rv v26.12.0-beta.9:pre v26.12.0-beta.10:pre)"
eq "releases: beta with only pre-releases" 26.12.0-beta.2 "$(rv v26.12.0-beta.1:pre v26.12.0-beta.2:pre)"
eq "releases: beta with only releases" 26.11.0 "$(rv v26.11.0:rel)"
eq "releases: none" "" "$(rv)"
eq "releases: tags of the wrong form are ignored" 26.12.0 "$(rv v99.13.0:rel v26.12.0-edge.5:pre latest:rel v27.1.0:rel v26.12.0:rel nightly:pre)"
eq "releases: a pre-release of a stable-looking tag is ignored" "" "$(rv v26.12.0:pre)"
eq "releases: a release with a beta tag is ignored" "" "$(rv v26.12.0-beta.1:rel)"
eq "releases: text in a body is not a release" "" "$(printf '[{"tag_name": "v26.12.0", "body": "x, \\"prerelease\\": false"}]' | release_version beta)"
eq "releases: one-line JSON works too" 26.12.0 "$(printf '[{"tag_name":"v26.12.0","draft":false,"prerelease":false}]' | release_version beta)"

rel=$t/releases.json
FAKE_RELEASES=$rel; export FAKE_RELEASES
# A beta device: pre-release 26.12.1-beta.1 is the newest (a tag v26.12.2-beta.1 without a Release
# is not in the list, so it is ignored).
releases v26.12.1-beta.1:pre v26.12.0:rel v26.12.0-beta.2:pre v26.12.0-beta.1:pre > "$rel"
: > "$FAKE_LOG"
out=$(CHANNEL=beta run_main)
eq "main beta: exit 0" 0 "$?"
has "main beta: asks the releases API, unauthenticated" "curl -sS --max-time 30 -H Accept: application/vnd.github+json -o $t/tmp/melissa-get." "$(cat "$FAKE_LOG")"
has "main beta: ...at the public URL" "https://api.github.com/repos/svin24/melissa/releases?per_page=100" "$(cat "$FAKE_LOG")"
has "main beta: names the pre-release" "beta is 26.12.1-beta.1" "$out"
has "main beta: installs that release's image" "ran install.sh of $n1_id" "$out"
has "main beta: install.sh still follows the beta name" "env=CHANNEL:beta IMAGE: " "$out"
has "main beta: the pull was of the version's tag" "pull --signature-policy $t/tmp/melissa-get." "$(cat "$FAKE_LOG")"
has "main beta: ...ghcr.io/svin24/melissa:26.12.1-beta.1" "ghcr.io/svin24/melissa:26.12.1-beta.1" "$(grep '^pull' "$FAKE_LOG")"
eq "main beta: the name beta is on that image" "$n1_id" "$(cat "$FAKE_LOCAL/beta")"
rm -f "$FAKE_LOCAL"/*
# Beta follows stable: the release is newer than the newest pre-release.
releases v26.12.1:rel v26.12.1-beta.2:pre v26.12.0:rel > "$rel"
image 26.12.1 8888888888888888888888888888888888888888888888888888888888888888 "$key"
out=$(CHANNEL=beta run_main)
has "main beta follows stable: names the release" "beta is 26.12.1" "$out"
has "main beta follows stable: its image" "ran install.sh of 8888888888888888888888888888888888888888888888888888888888888888" "$out"
rm -f "$FAKE_LOCAL"/*
# Stable ignores the newer pre-release.
releases v26.12.1-beta.1:pre v26.12.0:rel v26.12.0-beta.2:pre > "$rel"
: > "$FAKE_LOG"
out=$(CHANNEL=stable run_main)
eq "main stable: exit 0" 0 "$?"
has "main stable: names the release" "stable is 26.12.0" "$out"
has "main stable: its image" "ran install.sh of 2222222222222222222222222222222222222222222222222222222222222222" "$out"
eq "main stable: nothing of the pre-release pulled" no "$(yes_no grep -q 'beta' <<EOF
$(grep '^pull' "$FAKE_LOG")
EOF
)"
rm -f "$FAKE_LOCAL"/*
# A recorded beta install, no CHANNEL: the channel is looked up again.
echo 'IMAGE=ghcr.io/svin24/melissa:beta' > "$STATE/install.env"
releases v26.12.0-beta.2:pre v26.12.0-beta.1:pre > "$rel"
out=$(run_main)
has "main: a recorded beta image follows the releases" "beta is 26.12.0-beta.2" "$out"
rm -f "$STATE/install.env" "$FAKE_LOCAL"/*
# edge and IMAGE never ask GitHub.
: > "$FAKE_LOG"
CHANNEL=edge run_main >/dev/null
IMAGE=ghcr.io/svin24/melissa:26.12.0 run_main >/dev/null
eq "main: edge and IMAGE do not ask GitHub" no "$(yes_no grep -q '^curl' "$FAKE_LOG")"
rm -f "$FAKE_LOCAL"/*

# No releases at all, or none of the kind: stops, nothing opened.
for ch in stable beta; do
    echo '[]' > "$rel"
    : > "$FAKE_LOG"
    out=$(CHANNEL=$ch run_main)
    eq "main $ch: no releases: exit 1" 1 "$?"
    has "main $ch: no releases: says so" "there are no releases on the $ch channel yet" "$out"
    eq "main $ch: no releases: nothing pulled or opened" "" "$(grep -E '^(pull|create|cp) ' "$FAKE_LOG")"
done
releases v26.12.0-beta.1:pre > "$rel"
out=$(CHANNEL=stable run_main)
eq "main stable: only pre-releases: exit 1" 1 "$?"
has "main stable: only pre-releases: says so" "there are no releases on the stable channel yet" "$out"
# A release whose image is not published.
releases v26.12.5:rel > "$rel"
out=$(CHANNEL=stable run_main)
eq "main stable: release without an image: exit 1" 1 "$?"
has "main stable: ...says so" "ghcr.io/svin24/melissa:26.12.5 is not in the registry" "$out"

# The API failing: rate limit, other HTTP errors, no network. Never a guess, nothing pulled.
releases v26.12.0:rel > "$rel"
for status in 403 429; do
    : > "$FAKE_LOG"
    out=$(FAKE_HTTP=$status; export FAKE_HTTP; CHANNEL=stable run_main)
    eq "api $status: exit 1" 1 "$?"
    has "api $status: says the limit is used up" "limit for anonymous requests is used up" "$out"
    has "api $status: offers IMAGE or edge" "IMAGE=ghcr.io/svin24/melissa:<version> (or CHANNEL=edge)" "$out"
    eq "api $status: nothing pulled" "" "$(grep '^pull' "$FAKE_LOG")"
done
out=$(FAKE_HTTP=500; export FAKE_HTTP; CHANNEL=beta run_main)
eq "api 500: exit 1" 1 "$?"
has "api 500: says so" "could not read Melissa's releases from GitHub (HTTP 500)" "$out"
: > "$FAKE_LOG"
out=$(FAKE_CURL_FAIL=yes; export FAKE_CURL_FAIL; CHANNEL=beta run_main)
eq "api unreachable: exit 1" 1 "$?"
has "api unreachable: says so" "could not read Melissa's releases from GitHub (HTTP 000)" "$out"
has "api unreachable: curl's own reason is shown" "Could not resolve host" "$out"
eq "api unreachable: nothing pulled" "" "$(grep '^pull' "$FAKE_LOG")"
eq "main: temporary directory removed after these" "" "$(ls -A "$t/tmp")"
unset FAKE_RELEASES
rm -f "$FAKE_LOCAL"/*

out=$(FAKE_UID=1000; export FAKE_UID; : > "$FAKE_LOG"; run_main)
eq "main: not root: exit 1" 1 "$?"
has "main: not root: refused" "melissa-get: FAIL: run as root" "$out"
eq "main: not root: nothing pulled" "" "$(grep '^pull' "$FAKE_LOG")"

# --- reinstall and upgrade -----------------------------------------------------------------------
# The host runs edge image 0000... (recorded in install.env); the registry's edge is newer (1111...).
cur=0000000000000000000000000000000000000000000000000000000000000000
cat > "$LIBEXEC/melissa-host-update" <<EOF
#!/bin/sh
echo "helper \$* (edge names \$(cat "$FAKE_LOCAL/edge"))"
[ "\${FAKE_APPLY_RC:-0}" = 0 ] || exit "\$FAKE_APPLY_RC"
echo "$edge_id" > "$FAKE_LOCAL/edge"
EOF
chmod +x "$LIBEXEC/melissa-host-update"
echo 'IMAGE=ghcr.io/svin24/melissa:edge' > "$STATE/install.env"
echo "$cur" > "$FAKE_LOCAL/edge"
out=$(FAKE_ACTIVE=yes run_main)
eq "upgrade: ok" 0 "$?"
has "upgrade: the helper switches first, from the running image" "helper apply (edge names $cur)" "$out"
has "upgrade: then the new image's install.sh, on the new image" "tag edge names: $edge_id" "$out"
has "upgrade: install.sh keeps the recorded image (no IMAGE given)" "env=CHANNEL: IMAGE: " "$out"
echo "$cur" > "$FAKE_LOCAL/edge"
out=$(FAKE_ACTIVE=yes FAKE_APPLY_RC=1 run_main)
eq "upgrade fails: exit 1" 1 "$?"
has "upgrade fails: says so" "the update did not go through" "$out"
eq "upgrade fails: no reinstall" no "$(yes_no grep -q 'ran install.sh' <<EOF
$out
EOF
)"
eq "upgrade fails: the name stays on the running image" "$cur" "$(cat "$FAKE_LOCAL/edge")"
echo "$cur" > "$FAKE_LOCAL/edge"
out=$(FAKE_ACTIVE=yes run_main --preflight)
has "upgrade, --preflight: no switch" "a newer image is downloaded" "$out"
eq "upgrade, --preflight: the helper is not run" no "$(yes_no grep -q 'helper apply' <<EOF
$out
EOF
)"
eq "upgrade, --preflight: the name stays on the running image" "$cur" "$(cat "$FAKE_LOCAL/edge")"
out=$(FAKE_ACTIVE=no run_main)
has "upgrade, Melissa stopped: install.sh starts the new image" "tag edge names: $edge_id" "$out"
eq "upgrade, Melissa stopped: no helper" no "$(yes_no grep -q 'helper apply' <<EOF
$out
EOF
)"
out=$(FAKE_ACTIVE=yes run_main)
eq "reinstall, already current: no helper" no "$(yes_no grep -q 'helper apply' <<EOF
$out
EOF
)"
has "reinstall, already current: install.sh runs" "ran install.sh of $edge_id" "$out"
rm -f "$STATE/install.env"

# --- arguments -------------------------------------------------------------------------------
out=$(run_main --purge)
eq "main: unknown argument: exit 2" 2 "$?"
has "main: unknown argument: usage" "usage: get.sh [--preflight]" "$out"
eq "main: two arguments: exit 2" 2 "$(run_main --preflight x >/dev/null; echo $?)"
eq "main: --help: exit 0" 0 "$(run_main --help >/dev/null; echo $?)"

# Run as a script, not sourced: the usage path, under the shell running these tests.
eq "script: unknown argument: exit 2" 2 "$(unset GET_SH_SOURCED; sh "$root/get.sh" --bad >/dev/null 2>&1; echo $?)"

if [ "$fails" != 0 ]; then echo "$fails failed"; exit 1; fi
echo "all get.sh tests passed"

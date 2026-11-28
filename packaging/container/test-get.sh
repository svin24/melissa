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
cat > "$bin/curl" <<'EOF'
#!/bin/sh
exit 0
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

# A channel without releases.
: > "$FAKE_LOG"
out=$(CHANNEL=stable run_main)
eq "main: no stable release: exit 1" 1 "$?"
has "main: no stable release: says so" "there are no releases on the stable channel yet" "$out"
eq "main: no stable release: nothing opened" no "$(yes_no grep -qE '^(create|cp) ' "$FAKE_LOG")"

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

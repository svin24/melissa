#!/bin/sh
# Melissa's one-line installer (container install). Run as root:
#
#   curl -fsSL https://raw.githubusercontent.com/svin24/melissa/master/get.sh | sudo sh
#   curl -fsSL https://raw.githubusercontent.com/svin24/melissa/master/get.sh | sudo CHANNEL=stable sh
#   curl -fsSL https://raw.githubusercontent.com/svin24/melissa/master/get.sh | sudo sh -s -- --preflight
#
# The same command installs, reinstalls and upgrades. What it does:
#   1. Checks the host: root, Linux, systemd, podman 5 or newer, curl, bash.
#   2. Pulls Melissa's image ghcr.io/svin24/melissa:<CHANNEL> (edge by default) with a temporary
#      podman signature policy that accepts only that repository, and only with a cosign signature
#      made by Melissa's key. The public key is pinned below (MELISSA_KEY, the same key as
#      packaging/container/melissa-signing.pub). A missing or wrong signature stops here.
#   3. Copies the install files (install.sh, uninstall.sh, the Quadlet template, the host helper,
#      ...) out of that verified image (/usr/share/melissa/install) into a temporary directory.
#   4. Upgrade of a running install: switches the image first with the installed host helper
#      (melissa-host-update apply: datastore snapshot, back to the old image if the new one does not
#      start), as Settings → Updates does.
#   5. Runs that install.sh with this environment and the --preflight argument passed on. A reinstall
#      keeps the earlier choices (install.env). install.sh keeps a copy of the install files in
#      /usr/local/libexec/melissa/install, so later runs need no download:
#        sudo /usr/local/libexec/melissa/install/install.sh
#        sudo /usr/local/libexec/melissa/uninstall.sh [--purge]
#   6. Deletes the temporary directory.
# Nothing from the network runs before its signature is checked; only this script itself comes over
# plain HTTPS (read it first: curl -fsSLO ...; less get.sh; sudo sh get.sh).
#
# Which image:
#   CHANNEL=edge      every master commit that passed the release gate (the default)
#   CHANNEL=beta      the newest GitHub pre-release or release (beta follows stable);
#   CHANNEL=stable    the newest GitHub release (not a pre-release). Both ask GitHub's public
#                     releases API (no login) and install that version's image; a tag without a
#                     GitHub Release does not count. No release on that channel yet, or GitHub not
#                     answering (rate limit): it stops and says so.
#   IMAGE=ghcr.io/svin24/melissa:<tag> or @sha256:<digest>: that image (it must be Melissa's).
#   Neither, on a reinstall: the image the earlier install recorded (install.env).
set -eu

SIGNED_REPO=ghcr.io/svin24/melissa
RELEASES_API='https://api.github.com/repos/svin24/melissa/releases?per_page=100'
SYSTEMD_RUN=/run/systemd/system
STATE=/var/lib/melissa-container
LIBEXEC=/usr/local/libexec/melissa
# Where the image keeps the install files (Containerfile).
IMAGE_INSTALL_DIR=/usr/share/melissa/install
# Melissa's image signing key (cosign, ECDSA P-256): packaging/container/melissa-signing.pub.
MELISSA_KEY='-----BEGIN PUBLIC KEY-----
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEgv56hJA+ZzhrUI17vJBTtV7HlZrN
zrrvFMtceOdzwfKPmH091BJzNwAzxD+Gz5lGbz227FpfDSSTT0+FRkewZQ==
-----END PUBLIC KEY-----'

say() { echo "melissa-get: $*"; }
err() { echo "melissa-get: $*" >&2; }

usage() {
    cat <<EOF
usage: get.sh [--preflight]
  curl -fsSL https://raw.githubusercontent.com/svin24/melissa/master/get.sh | sudo sh
  curl -fsSL https://raw.githubusercontent.com/svin24/melissa/master/get.sh | sudo sh -s -- --preflight
  Settings go between sudo and sh, e.g. sudo CHANNEL=stable sh (see packaging/container/README.md).
EOF
}

# host_problems: one line per missing requirement (nothing printed: the host is fine).
host_problems() {
    v=
    [ "$(id -u)" = 0 ] || echo "run as root (curl ... | sudo sh)"
    [ "$(uname -s)" = Linux ] || echo "Melissa's container install needs Linux"
    [ -d "$SYSTEMD_RUN" ] || echo "systemd is not running as PID 1"
    for c in curl bash; do
        command -v "$c" >/dev/null 2>&1 || echo "$c is not installed"
    done
    if command -v podman >/dev/null 2>&1; then
        v=$(podman version --format '{{.Client.Version}}' 2>/dev/null || true)
        case "${v%%.*}" in
        '' | *[!0-9]*) echo "could not read podman's version" ;;
        *) [ "${v%%.*}" -ge 5 ] || echo "podman $v is too old: need 5.0 or newer (Quadlet)" ;;
        esac
    else
        echo "podman is not installed (need 5.0 or newer)"
    fi
}

# recorded_image: the IMAGE an earlier install recorded in install.env (empty: none).
recorded_image() {
    [ -r "$STATE/install.env" ] || return 0
    sed -n 's/^IMAGE=//p' "$STATE/install.env" | tr -d '"' | tail -n 1
}

# melissa_image REF: is REF Melissa's published image, by tag or by digest?
melissa_image() {
    case "$1" in
    "$SIGNED_REPO":*) t=${1#"$SIGNED_REPO":} ;;
    "$SIGNED_REPO"@sha256:*) t=${1#"$SIGNED_REPO"@sha256:}
        case "$t" in *[!0-9a-f]*) return 1 ;; esac
        [ "${#t}" = 64 ]; return ;;
    *) return 1 ;;
    esac
    case "$t" in '' | [.-]* | *[!A-Za-z0-9._-]*) return 1 ;; esac
    [ "${#t}" -le 128 ]
}

# pick_image: the image to install (stdout), from IMAGE, CHANNEL or the earlier install.
pick_image() {
    if [ -n "${IMAGE:-}" ]; then
        melissa_image "$IMAGE" && { echo "$IMAGE"; return 0; }
        err "IMAGE=$IMAGE is not Melissa's published image ($SIGNED_REPO:<tag> or @sha256:<digest>)."
        err "A local build installs from a checkout: packaging/container/README.md, \"A local build\"."
        return 1
    fi
    if [ -n "${CHANNEL:-}" ]; then
        case "$CHANNEL" in
        edge | beta | stable) echo "$SIGNED_REPO:$CHANNEL"; return 0 ;;
        *) err "CHANNEL must be edge, beta or stable"; return 1 ;;
        esac
    fi
    prev=$(recorded_image)
    if [ -z "$prev" ]; then echo "$SIGNED_REPO:edge"; return 0; fi
    melissa_image "$prev" && { echo "$prev"; return 0; }
    err "this host runs $prev (install.env), not Melissa's published image. Reinstall it from"
    err "its checkout (packaging/container/install.sh), or set CHANNEL to move to the published image."
    return 1
}

# release_version CHANNEL: reads GitHub's releases JSON on stdin and prints the newest version
# (no leading v) the channel offers: stable, the newest release that is not a pre-release; beta,
# the newer of the newest pre-release and the newest release. Only tags of the right form count
# for each kind (a release vYY.MM.N, a pre-release vYY.MM.N-beta.K), ordered as scripts/version.sh
# does (a beta before its stable). Prints nothing when there is none.
release_version() {
    # One key per line, so no JSON parser is needed: tag_name comes before prerelease in each release.
    tr '{},' '\n' | awk -v ch="$1" '
        /^ *"tag_name" *:/ { s = $0; sub(/^[^:]*: *"/, "", s); sub(/".*/, "", s); tag = s; next }
        /^ *"prerelease" *:/ {
            if (tag == "") next
            pre = ($0 ~ /true/); isbeta = (tag ~ /-beta\./)
            ok = (tag ~ /^v[1-9][0-9]\.(0[1-9]|1[0-2])\.(0|[1-9][0-9]*)(-beta\.[1-9][0-9]*)?$/)
            if (ok && pre == isbeta && !(ch == "stable" && pre)) {
                v = substr(tag, 2); k = 0; stable = 1
                if (isbeta) { split(v, a, "-beta."); v = a[1]; k = a[2]; stable = 0 }
                split(v, p, ".")
                key = sprintf("%02d%02d%09d%d%09d", p[1], p[2], p[3], stable, k)
                if (best == "" || key > best) { best = key; bestv = substr(tag, 2) }
            }
            tag = ""
        }
        END { if (bestv != "") print bestv }'
}

# latest_release CHANNEL FILE: the version beta or stable stands for now (stdout), from GitHub's
# releases API (FILE holds the answer). Unauthenticated, so the limit is 60 requests an hour per
# address: that, like any other failure, stops with a message and no guess.
latest_release() {
    code=$(curl -sS --max-time 30 -H 'Accept: application/vnd.github+json' \
        -o "$2" -w '%{http_code}' "$RELEASES_API") || code=000
    case "$code" in
    200) ;;
    403 | 429)
        err "GitHub's limit for anonymous requests is used up (it resets within the hour). Try again"
        err "later, or install an image you name: IMAGE=$SIGNED_REPO:<version> (or CHANNEL=edge)."
        return 1 ;;
    *)
        err "could not read Melissa's releases from GitHub (HTTP $code). Try again later, or install"
        err "an image you name: IMAGE=$SIGNED_REPO:<version> (or CHANNEL=edge)."
        return 1 ;;
    esac
    ver=$(release_version "$1" < "$2")
    if [ -z "$ver" ]; then
        err "there are no releases on the $1 channel yet. Use the edge channel for now"
        err "(the default: leave CHANNEL out)."
        return 1
    fi
    echo "$ver"
}

# trust_files DIR: the pinned key, a signature policy that accepts nothing but Melissa's signed
# image, and a registries.d entry telling podman to read the cosign signatures stored next to it.
# Only the pull below uses them (--signature-policy, and a HOME and XDG_CONFIG_HOME of its own);
# nothing on the host changes. install.sh sets up the same check for good (trust.sh).
trust_files() {
    case "$1" in *'"'* | *\\*) err "unusable temporary directory $1"; return 1 ;; esac
    mkdir -p "$1/.config/containers/registries.d"
    printf '%s\n' "$MELISSA_KEY" > "$1/melissa.pub"
    printf '{"default":[{"type":"reject"}],"transports":{"docker":{"%s":[{"type":"sigstoreSigned","keyPath":"%s","signedIdentity":{"type":"matchRepository"}}]}}}\n' \
        "$SIGNED_REPO" "$1/melissa.pub" > "$1/policy.json"
    printf 'docker:\n  %s:\n    use-sigstore-attachments: true\n' "$SIGNED_REPO" \
        > "$1/.config/containers/registries.d/melissa.yaml"
}

# verified_pull IMAGE DIR: pull IMAGE under the policy in DIR (trust_files); prints the image ID.
verified_pull() {
    log=$2/pull.log
    # Progress (stderr) shows as it comes and is kept for the error check; the ID is on stdout.
    # The status goes through a file: a pipeline only reports tee's.
    { rc=0
      HOME=$2 XDG_CONFIG_HOME=$2/.config podman pull --signature-policy "$2/policy.json" "$1" \
          2>&1 >"$2/pull.id" || rc=$?
      echo "$rc" > "$2/pull.rc"; } | tee "$log" >&2
    if [ "$(cat "$2/pull.rc")" = 0 ]; then
        id=$(tail -n 1 "$2/pull.id")
        case "$id" in
        '' | *[!0-9a-f]*) err "podman pull gave no image ID for $1"; return 1 ;;
        esac
        echo "$id"
        return 0
    fi
    if grep -qiE 'manifest unknown|HTTP/[0-9.]+ 404' "$log"; then
        case "$1" in
        "$SIGNED_REPO":beta | "$SIGNED_REPO":stable)
            err "there are no releases on the ${1##*:} channel yet. Use the edge channel for now"
            err "(the default: leave CHANNEL out)." ;;
        *) err "$1 is not in the registry." ;;
        esac
    # Not just "signature": a good pull prints "Getting image source signatures" before a network error.
    elif grep -qiE 'source image rejected|signature verification failed' "$log"; then
        err "REFUSED: $1 does not carry a valid signature from Melissa's key. Nothing was installed."
    else
        err "could not download $1 (see above)."
    fi
    return 1
}

# extract ID DIR: copy the install files out of image ID into DIR/install.
extract() {
    cid=$(podman create --pull=never "$1") || { err "could not open image $1"; return 1; }
    rc=0
    podman cp "$cid:$IMAGE_INSTALL_DIR" "$2/install" >/dev/null 2>&1 || rc=1
    podman rm -f "$cid" >/dev/null 2>&1 || true
    if [ "$rc" != 0 ] || [ ! -f "$2/install/install.sh" ]; then
        err "the image has no install files in $IMAGE_INSTALL_DIR (an image from before get.sh read them"
        err "from the image). Use a newer image, or install from a checkout."
        return 1
    fi
}

# upgrade_first IMAGE OLD NEW PREFLIGHT: an earlier install runs IMAGE, which was OLD before this pull
# and is NEW now. Put the name back on OLD, so nothing switches images behind the owner's back, then
# (not for --preflight) let the installed host helper switch to NEW with its snapshot and rollback.
upgrade_first() {
    [ -n "$2" ] && [ "$2" != "$3" ] && [ "$(recorded_image)" = "$1" ] || return 0
    podman tag "$2" "$1" || { err "could not put $1 back on the image Melissa runs"; return 1; }
    if [ -n "$4" ]; then
        say "a newer image is downloaded; installing switches to it (with a datastore snapshot)"
        return 0
    fi
    if [ -x "$LIBEXEC/melissa-host-update" ] && systemctl is-active -q melissa.service 2>/dev/null; then
        say "updating the running Melissa first (melissa-host-update apply: snapshot, back on failure)"
        if ! "$LIBEXEC/melissa-host-update" apply; then
            err "the update did not go through; Melissa still runs the image it ran before."
            err "Settings → Updates (or $STATE/status/last.json) says why. Nothing was reinstalled."
            return 1
        fi
        return 0
    fi
    # Not running: install.sh starts it on the new image.
    podman tag "$3" "$1"
}

main() {
    case "${1:-}" in
    '' | --preflight) ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
    esac
    [ "$#" -le 1 ] || { usage >&2; exit 2; }

    say "Melissa container install: check this host, pull Melissa's signed image and check its"
    say "  signature against the key in this script, copy install.sh out of that image and run it${1:+ $1}."
    say "  Undo later: sudo $LIBEXEC/uninstall.sh"
    case "${UI_BIND:-127.0.0.1}" in 127.0.0.1) say "  The web UI stays on this machine (127.0.0.1); apps open only from this device until you change Settings → Apps." ;; esac

    problems=$(host_problems)
    if [ -n "$problems" ]; then
        printf '%s\n' "$problems" | sed 's/^/melissa-get: FAIL: /' >&2
        exit 1
    fi
    image=$(pick_image) || exit 1
    case "${VERIFY:-yes}" in yes) ;; *) say "VERIFY=$VERIFY: get.sh checks the signature anyway; install.sh then skips its own check." ;; esac

    tmp=$(mktemp -d "${TMPDIR:-/tmp}/melissa-get.XXXXXX")
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM
    trust_files "$tmp" || exit 1
    # beta and stable are GitHub's releases: the image to pull is that release's own version tag,
    # then the channel's name is put on it (as a pull of the name would), so everything after is as
    # for any other image.
    pull=$image
    case "$image" in
    "$SIGNED_REPO":beta | "$SIGNED_REPO":stable)
        say "asking GitHub for the newest ${image##*:} release"
        ver=$(latest_release "${image##*:}" "$tmp/releases.json") || exit 1
        say "${image##*:} is $ver"
        pull=$SIGNED_REPO:$ver ;;
    esac
    old=$(podman image inspect --format '{{.Id}}' "$image" 2>/dev/null || true)
    say "pulling $pull (signature required)"
    id=$(verified_pull "$pull" "$tmp") || exit 1
    if [ "$pull" != "$image" ]; then
        podman tag "$id" "$image" || { err "could not name the image $image"; exit 1; }
    fi
    say "signature ok: image $(printf '%.12s' "$id")"
    extract "$id" "$tmp" || exit 1
    upgrade_first "$image" "$old" "$id" "${1:-}" || exit 1
    # install.sh picks the same image from the same IMAGE, CHANNEL and install.env.
    say "running install.sh${1:+ $1} from the image"
    # stdin is this script when piped to sh: install.sh reads nothing from it.
    status=0
    bash "$tmp/install/install.sh" "$@" </dev/null || status=$?
    exit "$status"
}

# Tests (packaging/container/test-get.sh) set GET_SH_SOURCED=yes to load only the functions.
[ "${GET_SH_SOURCED:-no}" = yes ] || main "$@"

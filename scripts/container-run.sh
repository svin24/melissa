#!/usr/bin/env bash
# Development/test driver for the Melissa container (systemd as PID 1). For a real install use
# packaging/container/install.sh (Quadlet, systemd). Docs: packaging/container/README.md and
# docs/agent-skills/container-image.md.
#
#   scripts/container-run.sh build      build packaging/container/Containerfile -> $CTR_IMAGE
#   scripts/container-run.sh up         start (create on first use) the container
#   scripts/container-run.sh status     unit states, k3s node, URLs
#   scripts/container-run.sh shell      root shell inside (melissa-setup, melissa-server chat, kubectl)
#   scripts/container-run.sh logs [unit]
#   scripts/container-run.sh down       stop it (state stays in the volume)
#   scripts/container-run.sh rm         remove the container (keeps the volume)
#   scripts/container-run.sh purge      remove the container and its /var volume
#   scripts/container-run.sh preflight  check the host (cgroup delegation, pasta, kernel modules)
#   scripts/container-run.sh smoke      k3s Ready, Traefik, admission policies, RBAC, a NodePort from the host;
#                                       SMOKE_APPS=1 also deploys test apps for the app network permissions
#                                       (also works against an install.sh container: NAME=melissa UI_PORT=8080)
#
# Rootful (run it as root) is the supported mode: root's own image storage (`podman load`), the default
# bridge network, and the UI through a filtered forward inside. Rootless (pasta network) is
# UNSUPPORTED: kept for experiments only, not tested since the move off bootc (container-image.md).
# Environment:
#   NAME=melissa              container name (volume: $NAME-var)
#   CTR_IMAGE=localhost/melissa:dev
#   UI_PORT=18080             host port for the web UI (bound to 127.0.0.1 only)
#   APP_PORT_BASE=30000       host port for app NodePort 30000; 80 ports are mapped (30000-30079).
#                             Another base (e.g. 31000 next to a host k3s) is written to the server's
#                             config at first `up` as `[apps] port_offset`, so app links name it.
#   BIND=127.0.0.1            host address for the app ports (0.0.0.0 to reach apps from the LAN)
#   APP_ADDRESSES=            [apps] addresses written to the server's config at first `up`
#                             (comma separated). Default: 127.0.0.1 when BIND is loopback,
#                             BIND when it is one address, unset (found automatically) for 0.0.0.0.
#   PASTA_DIR=                directory with a working `pasta` (on SELinux hosts where the distro
#                             one is denied; e.g. "$(nix build --no-link --print-out-paths nixpkgs#passt)/bin")
#                             Rootless only; rootful uses the bridge network.
#   HOST_TAILSCALE=           yes (the host runs Tailscale: Settings → Tailscale says it isn't
#                             Melissa's) or no (Melissa's own may be enabled, rootful only).
#                             Unset: not checked, so Melissa doesn't offer its own.
set -euo pipefail

NAME=${NAME:-melissa}
CTR_IMAGE=${CTR_IMAGE:-localhost/melissa:dev}
IMAGE=$CTR_IMAGE
UI_PORT=${UI_PORT:-18080}
APP_PORT_BASE=${APP_PORT_BASE:-30000}
BIND=${BIND:-127.0.0.1}
VOLUME="$NAME-var"
repo=$(cd "$(dirname "$0")/.." && pwd)
ROOTFUL=0; [ "$(id -u)" = 0 ] && ROOTFUL=1
# k3s's pod and service networks inside the container; the podman network must not overlap them.
K3S_CIDRS="10.42.0.0/16 10.43.0.0/16"

die() { echo "container-run: $*" >&2; exit 1; }
[ -n "${PASTA_DIR:-}" ] && export PATH="$PASTA_DIR:$PATH"
in_ctr() { podman exec "$NAME" "$@"; }

controllers() {
    if [ "$ROOTFUL" = 1 ]; then cat /sys/fs/cgroup/cgroup.controllers
    else cat "/sys/fs/cgroup/user.slice/user-$(id -u).slice/user@$(id -u).service/cgroup.controllers"; fi
}

preflight() {
    local ok=0 c
    c=$(controllers 2>/dev/null || true)
    for want in cpu cpuset io memory pids; do
        case " $c " in *" $want "*) ;; *)
            echo "MISSING cgroup controller '$want' for this user (k3s fails: \"failed to find cpuset cgroup (v2)\")."
            echo "  Host prerequisite (root, one time; no reboot, usually no relogin):"
            echo "    sudo mkdir -p /etc/systemd/system/user@.service.d"
            # shellcheck disable=SC2028 # the \n are meant literally: the user runs this printf
            echo "    printf '[Service]\\nDelegate=cpu cpuset io memory pids\\n' | sudo tee /etc/systemd/system/user@.service.d/delegate.conf"
            echo "    sudo systemctl daemon-reload"
            echo "  then check: cat /sys/fs/cgroup/user.slice/user-\$(id -u).slice/user@\$(id -u).service/cgroup.controllers"
            echo "  (log out and in again if cpuset is still missing)."
            ok=1; break ;;
        esac
    done
    if [ "$ROOTFUL" = 0 ] && [ ! -e /etc/systemd/system/user@.service.d/delegate.conf ] \
        && ! grep -qs cpuset /usr/lib/systemd/system/user@.service.d/*.conf; then
        echo "note: no Delegate= drop-in for user@.service found; cpuset may be gone after a reboot."
    fi
    if [ -r /proc/modules ]; then
        for m in br_netfilter overlay; do
            grep -q "^$m " /proc/modules || { echo "MISSING kernel module $m: sudo modprobe $m"; ok=1; }
        done
    fi
    podman container exists "$NAME" 2>/dev/null || for p in "$UI_PORT" "$APP_PORT_BASE" "$((APP_PORT_BASE + 79))"; do
        if ss -Hltn "sport = :$p" 2>/dev/null | grep -q .; then
            echo "host port $p is in use (UI_PORT=$UI_PORT, APP_PORT_BASE=$APP_PORT_BASE): pick others"; ok=1
        fi
    done
    if [ "$ROOTFUL" = 1 ]; then
        preflight_rootful || ok=1
    elif ! podman run --rm --network=pasta --entrypoint true "$IMAGE" >/dev/null 2>&1; then
        echo "pasta networking fails here. On SELinux hosts where /usr/bin/pasta is denied, point"
        echo "PASTA_DIR at another build, e.g. PASTA_DIR=\$(nix build --no-link --print-out-paths nixpkgs#passt)/bin"
        ok=1
    fi
    [ "$ok" = 0 ] && echo "preflight ok (cgroups: $c)"
    return "$ok"
}

# Rootful: the default bridge network must work and must not overlap k3s's networks inside.
preflight_rootful() {
    local ok=0 sub c
    podman image exists "$CTR_IMAGE" || echo "note: no $CTR_IMAGE in root's storage: build it as root or podman load it"
    if ! podman run --rm --network=bridge --entrypoint true "$IMAGE" >/dev/null 2>&1 \
        && ! podman run --rm --network=bridge --entrypoint true "$CTR_IMAGE" >/dev/null 2>&1; then
        echo "rootful bridge networking fails here (podman run --network=bridge)"; ok=1
    fi
    for sub in $(podman network inspect podman --format '{{range .Subnets}}{{.Subnet}} {{end}}' 2>/dev/null); do
        for c in $K3S_CIDRS; do
            if overlaps "$sub" "$c"; then
                echo "podman network 'podman' ($sub) overlaps k3s's $c inside the container"; ok=1
            fi
        done
    done
    echo "rootful: --privileged is root on this host; k3s inside sets host-wide sysctls (vm.overcommit_memory=1,"
    echo "  kernel.panic=10, kernel.panic_on_oops=1, as any k3s on the host does)."
    return "$ok"
}

# overlaps A/len B/len (IPv4 only; anything else: no)
overlaps() {
    local a=${1%/*} al=${1#*/} b=${2%/*} bl=${2#*/} m
    case "$a$b" in *:*) return 1 ;; esac
    # shellcheck disable=SC2086 # split the address at the dots
    ip2n() { local IFS=.; set -- $1; echo $(( ($1 << 24) + ($2 << 16) + ($3 << 8) + $4 )); }
    m=$(( al < bl ? al : bl ))
    [ $(( ($(ip2n "$a") ^ $(ip2n "$b")) >> (32 - m) )) = 0 ]
}

# The app addresses for the server's config: what people on the host (or LAN) type before :port.
app_addresses() {
    if [ -n "${APP_ADDRESSES:-}" ]; then echo "$APP_ADDRESSES"; return; fi
    case "$BIND" in
    127.*|::1|localhost) echo 127.0.0.1 ;;
    0.0.0.0|::|'')
        # Rootless, pasta copies the host's LAN address into the container: found automatically.
        # Rootful, the container only has its bridge address: use the host's (route source address
        # towards a documentation address; nothing is sent).
        if [ "$ROOTFUL" = 1 ]; then
            ip -4 route get 203.0.113.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p'
        fi ;;
    *) echo "$BIND" ;;
    esac
}

# Write [apps] addresses and port_offset into the server's config unless the owner already
# has a config. /etc/melissa lives on the /var volume (see packaging/container/Containerfile).
configure() {
    local list toml='' a offset=$((APP_PORT_BASE - 30000)) body=''
    # Before the rename to generic terms (2026-11-19) the file was queen.toml: keep it.
    in_ctr sh -c 'cd /etc/melissa && if [ -e queen.toml ] && [ ! -e server.toml ]; then mv queen.toml server.toml; fi' || true
    if in_ctr test -e /etc/melissa/server.toml; then
        if [ "$offset" != 0 ] && ! in_ctr grep -qsx "port_offset = $offset" /etc/melissa/server.toml; then
            echo "note: APP_PORT_BASE=$APP_PORT_BASE but /etc/melissa/server.toml has no 'port_offset = $offset'"
            echo "  under [apps]: app links name the wrong port until you add it ('$0 shell')."
        fi
        return 0
    fi
    list=$(app_addresses)
    for a in ${list//,/ }; do toml+="${toml:+, }\"$a\""; done
    [ -z "$toml" ] || body+="addresses = [$toml]"$'\n'
    [ "$offset" = 0 ] || body+="port_offset = $offset"$'\n'
    [ -n "$body" ] || return 0
    printf '# Written by scripts/container-run.sh (container mode): app links use these.\n[apps]\n%s' "$body" \
        | podman exec -i "$NAME" sh -c 'umask 022; cat > /etc/melissa/server.toml'
    in_ctr systemctl try-restart melissa-server
    echo "Lead config: [apps] $(printf '%s' "$body" | paste -sd ' ' -)"
}

wait_for() { # seconds, description, command...
    local end=$(( $(date +%s) + $1 )) what=$2; shift 2
    until "$@" >/dev/null 2>&1; do
        [ "$(date +%s)" -lt "$end" ] || { echo "FAIL: $what (timed out)"; return 1; }
        sleep 3
    done
}

smoke() {
    local fail=0 last=$((APP_PORT_BASE + 79)) code
    pass() { echo "PASS: $*"; }
    bad() { echo "FAIL: $*"; fail=1; }
    wait_for 240 "k3s.service active" in_ctr systemctl is-active -q k3s || return 1
    pass "k3s.service active ($(in_ctr k3s --version | head -1))"
    wait_for 300 "node Ready" sh -c "podman exec $NAME kubectl get nodes --no-headers | grep -q ' Ready '" || return 1
    pass "node Ready"
    sys_ready() {
        local pods; pods=$(in_ctr kubectl -n kube-system get pods --no-headers 2>/dev/null) || return 1
        echo "$pods" | grep -q '^traefik-.* Running ' && ! echo "$pods" | grep -vqE ' (Running|Completed) '
    }
    if wait_for 300 "system pods running" sys_ready; then pass "system pods running (Traefik too)"
    else in_ctr kubectl -n kube-system get pods; return 1; fi
    in_ctr grep -q 'snapshotter = "overlayfs"' /var/lib/rancher/k3s/agent/etc/containerd/config.toml \
        && pass "containerd snapshotter: overlayfs" || echo "note: containerd is not on overlayfs"
    targs() { in_ctr kubectl -n kube-system get deploy traefik -o jsonpath='{.spec.template.spec.containers[0].args}' | grep -q checkNewVersion=false; }
    wait_for 300 "Traefik update check disabled" targs && pass "Traefik update check disabled" || fail=1
    for p in melissa-apps-namespaces melissa-apps-rolebindings melissa-apps-services \
             melissa-apps-workloads melissa-apps-volumes melissa-apps-isolation \
             melissa-gvisor-runtimeclass; do
        in_ctr kubectl get validatingadmissionpolicybinding "$p" >/dev/null 2>&1 \
            && pass "admission policy $p bound" || bad "admission policy $p missing"
    done
    # gVisor (the default isolation for apps): RuntimeClass and containerd entry (just gvisor-test-image
    # deploys apps under it).
    if [ "$(in_ctr kubectl get runtimeclass gvisor -o jsonpath='{.handler}' 2>/dev/null)" = runsc ] \
        && in_ctr grep -q 'containerd.runtimes.runsc' /var/lib/rancher/k3s/agent/etc/containerd/config.toml; then
        pass "gVisor: RuntimeClass gvisor (runsc) and containerd's runsc entry ($(in_ctr runsc --version | head -1))"
    else bad "gVisor: no RuntimeClass gvisor or no runsc entry in containerd's config"; fi
    wait_for 120 "melissa-kubeconfig" in_ctr test -s /run/melissa-kube/apps.kubeconfig || fail=1
    local k=(kubectl --kubeconfig /run/melissa-kube/apps.kubeconfig)
    [ "$(in_ctr "${k[@]}" auth can-i create pods -n kube-system 2>/dev/null)" = no ] \
        && pass "RBAC: melissa-apps cannot touch kube-system" || bad "RBAC: melissa-apps can create pods in kube-system"
    # Policies and Traefik's service load balancer take a little while after the pods run.
    denied() { # kubectl fails when denied: check its output, not its status (pipefail)
        local out; out=$(in_ctr "${k[@]}" create namespace smoke-not-an-app --dry-run=server 2>&1 || true)
        grep -q 'denied request' <<<"$out"
    }
    wait_for 120 "policy denies a non-app namespace" denied \
        && pass "policy: melissa-apps may not create a non-app namespace" || fail=1
    t404() { [ "$(in_ctr curl -s -o /dev/null -w '%{http_code}' -H 'Host: smoke.invalid' http://127.0.0.1/)" = 404 ]; }
    wait_for 240 "Traefik answers on :80 inside" t404 && pass "Traefik answers on :80 inside (404 for an unknown host)" || fail=1
    # A NodePort in front of Traefik on the last app port (no image pull needed), reached from
    # the host through pasta's port forward.
    in_ctr kubectl -n kube-system create service nodeport melissa-smoke --tcp=80:8000 --node-port=30079 \
        --dry-run=client -o yaml | sed 's/app: melissa-smoke/app.kubernetes.io\/name: traefik/' \
        | podman exec -i "$NAME" kubectl apply -f - >/dev/null
    local apphost=$BIND; case "$BIND" in 0.0.0.0|::|'') apphost=127.0.0.1 ;; esac
    code=000
    for _ in $(seq 1 20); do
        code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 3 -H 'Host: smoke.invalid' "http://$apphost:$last/" || true)
        [ "$code" = 404 ] && break; sleep 2
    done
    [ "$code" = 404 ] && pass "NodePort 30079 reachable from the host at $apphost:$last" || bad "NodePort from the host ($apphost:$last): HTTP $code"
    in_ctr kubectl -n kube-system delete service melissa-smoke --wait=false >/dev/null
    pod_isolation || fail=1
    if [ "${SMOKE_APPS:-0}" = 1 ]; then app_network || fail=1
    else echo "note: app network permissions not tested (SMOKE_APPS=1 deploys three test apps)"; fi
    host_power || fail=1
    code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 5 "http://127.0.0.1:$UI_PORT/" || true)
    [ "$code" = 200 ] && pass "web UI http://127.0.0.1:$UI_PORT/" || bad "web UI: HTTP $code"
    [ "$fail" = 0 ] && echo "smoke test complete" || echo "smoke test FAILED"
    return "$fail"
}

# A pod must not reach the server's UI: try from CoreDNS's network namespace (no image pull) the
# node's address on 8080 and 8081 (the rootful forward) and, rootful, the host's UI port via the gateway.
pod_isolation() {
    local cid pid node gw t code fail=0
    cid=$(in_ctr k3s crictl ps -q --name coredns 2>/dev/null | head -1)
    pid=$(in_ctr k3s crictl inspect -o go-template --template '{{.info.pid}}' "$cid" 2>/dev/null) \
        || { echo "FAIL: no CoreDNS pod to test pod isolation from"; return 1; }
    node=$(in_ctr kubectl get node "$NAME" -o jsonpath='{.status.addresses[?(@.type=="InternalIP")].address}')
    t=("$node:8080" "$node:8081")
    if [ "$ROOTFUL" = 1 ]; then
        gw=$(in_ctr ip -4 route show default | awk '{print $3; exit}')
        t+=("$gw:$UI_PORT")
    fi
    for a in "${t[@]}"; do
        code=$(in_ctr nsenter -t "$pid" -n curl -s -o /dev/null -w '%{http_code}' --max-time 3 "http://$a/" || true)
        if [ "$code" = 000 ]; then echo "PASS: a pod cannot reach $a"
        else echo "FAIL: a pod reaches $a (HTTP $code)"; fail=1; fi
    done
    return "$fail"
}

# App network permissions (SMOKE_APPS=1 only: it deploys apps, so never against someone's real
# install). Three busybox apps from k3s's own airgap images (no pull): netpol-b serves HTTP on a
# public port, netpol-a has no permissions, netpol-c has `internet`. Deploys go through the server's
# tools (each approved here as the owner); the link through the owner's JSON API. The namespaces
# are deleted at the end.
app_network() {
    local fail=0 sock=/run/melissa/api.sock busybox node gw b ok
    api() { in_ctr curl -s --unix-socket "$sock" -H 'Content-Type: application/json' "$@"; }
    busybox=$(in_ctr k3s crictl images -o json | grep -o '"docker.io/rancher/mirrored-library-busybox:[^"]*"' | head -1 | tr -d '"')
    [ -n "$busybox" ] || { echo "FAIL: no busybox image in k3s's images"; return 1; }
    deployed() { # app spec: deploy_app through the daemon, approving its confirmation as the owner
        in_ctr melissa-server tool --wait deploy_app "{\"app\":\"$1\",\"spec\":$2}" >/dev/null 2>&1 &
        local pid=$! id=""
        for _ in $(seq 1 60); do
            id=$(api http://localhost/api/confirmations | grep -o '"id":[0-9]*' | head -1 | cut -d: -f2)
            [ -n "$id" ] && break; sleep 1
        done
        [ -n "$id" ] && api -X POST -d '{}' "http://localhost/api/confirmations/$id/approve" >/dev/null
        wait "$pid"
    }
    ready() { in_ctr kubectl -n "app-$1" rollout status "deploy/$1" --timeout=5s >/dev/null 2>&1; }
    # Can app $1 open a TCP connection to $2 (host:port)? busybox nc: -w timeout, no data.
    reaches() { in_ctr kubectl -n "app-$1" exec "deploy/$1" -- sh -c "nc -w 3 ${2%:*} ${2##*:} </dev/null >/dev/null 2>&1"; }
    settle() { # yes|no app target: wait up to a minute for policies to reach kube-router
        local want=$1 got
        for _ in $(seq 1 20); do
            if reaches "$2" "$3"; then got=yes; else got=no; fi
            [ "$got" = "$want" ] && return 0; sleep 3
        done
    }
    expect() { # yes|no app target what
        if reaches "$2" "$3"; then got=yes; else got=no; fi
        if [ "$got" = "$1" ]; then echo "PASS: $4"; else echo "FAIL: $4 (reaches: $got)"; fail=1; fi
    }
    local sleeper="{\"description\":\"network smoke\",\"containers\":[{\"name\":\"main\",\"image\":\"$busybox\",\"command\":[\"sleep\",\"86400\"]}]"
    deployed netpol-b "{\"description\":\"network smoke\",\"containers\":[{\"name\":\"main\",\"image\":\"$busybox\",\"command\":[\"sh\",\"-c\",\"echo ok >/tmp/index.html && exec httpd -f -p 8080 -h /tmp\"],\"ports\":[{\"name\":\"http\",\"port\":8080,\"public\":true}]}]}" || fail=1
    deployed netpol-a "$sleeper}" || fail=1
    deployed netpol-c "$sleeper,\"network\":{\"internet\":true}}" || fail=1
    for a in netpol-a netpol-b netpol-c; do
        wait_for 180 "$a ready" ready "$a" || { echo "FAIL: $a not ready"; return 1; }
    done
    in_ctr kubectl get networkpolicy -A --no-headers | grep -q 'app-netpol-a .*melissa-isolation' \
        && echo "PASS: app namespaces carry NetworkPolicies" || { echo "FAIL: no NetworkPolicy in app-netpol-a"; fail=1; }
    b="netpol-b.app-netpol-b.svc.cluster.local:8080"
    node=$(in_ctr kubectl get node "$NAME" -o jsonpath='{.status.addresses[?(@.type=="InternalIP")].address}')
    gw=$(in_ctr ip -4 route show default | awk '{print $3; exit}')
    settle no netpol-a "$b"
    expect no netpol-a "$b" "a default app can't reach another app"
    expect no netpol-a "1.1.1.1:443" "a default app can't reach the internet"
    expect no netpol-a "$node:6443" "a default app can't reach the Kubernetes API on the node"
    ok=no; in_ctr curl -s --max-time 5 -o /dev/null https://1.1.1.1/ && ok=yes
    if [ "$ok" = yes ]; then expect yes netpol-c "1.1.1.1:443" "with internet, an app reaches a public address"
    else echo "note: this container has no internet; the internet-allowed check is skipped"; fi
    expect no netpol-c "$node:6443" "with internet, still not the Kubernetes API on the node"
    expect no netpol-c "10.43.0.1:443" "with internet, still not the Kubernetes service (10/8)"
    expect no netpol-c "$node:8081" "with internet, still not Melissa's UI forward"
    expect no netpol-c "$gw:$UI_PORT" "with internet, still not the host's UI port"
    expect no netpol-c "$b" "with internet, still not another app"
    # The device port keeps working from the host (NodePort traffic arrives from the node).
    local port; port=$(in_ctr kubectl -n app-netpol-b get svc netpol-b-port -o jsonpath='{.spec.ports[0].nodePort}')
    local apphost=$BIND; case "$BIND" in 0.0.0.0|::|'') apphost=127.0.0.1 ;; esac
    local hport=$((port - 30000 + APP_PORT_BASE))
    [ "$(curl -s --max-time 5 "http://$apphost:$hport/" || true)" = ok ] \
        && echo "PASS: netpol-b's device port answers from the host ($apphost:$hport)" \
        || { echo "FAIL: netpol-b's device port $apphost:$hport"; fail=1; }
    # A link, by the owner (no confirmation): netpol-a may reach netpol-b's http port; c still not.
    local out; out=$(api -X POST -d '{"add_links":[{"app":"netpol-b","port":"http"}]}' http://localhost/api/apps/netpol-a/network)
    grep -q '"changed"' <<<"$out" && echo "PASS: owner added a link (POST /api/apps/netpol-a/network)" \
        || { echo "FAIL: adding a link: $out"; fail=1; }
    settle yes netpol-a "$b"
    expect yes netpol-a "$b" "a linked app reaches its target's port"
    expect no netpol-c "$b" "an app without the link still can't"
    out=$(api -X POST -d '{"remove_links":[{"app":"netpol-b"}]}' http://localhost/api/apps/netpol-a/network)
    settle no netpol-a "$b"
    expect no netpol-a "$b" "a removed link closes again"
    in_ctr kubectl delete namespace app-netpol-a app-netpol-b app-netpol-c --wait=false >/dev/null 2>&1 || true
    return "$fail"
}

# Power and devices are the host's: no logind or sleep units inside (a privileged container's logind
# would act on the host's lid switch and suspend the host), no udev or systemd-sysctl (udevd replayed
# "add" for every host device at each start), and /dev/input is an empty nodev tmpfs.
host_power() {
    local u s fail=0 dev
    for u in systemd-logind.service systemd-logind-varlink.socket sleep.target suspend.target \
        hibernate.target hybrid-sleep.target suspend-then-hibernate.target systemd-suspend.service \
        systemd-udevd.service systemd-udevd-kernel.socket systemd-udev-trigger.service systemd-sysctl.service; do
        s=$(in_ctr systemctl is-enabled "$u" 2>/dev/null || true)
        if [ "$s" = masked ]; then echo "PASS: $u masked"; else echo "FAIL: $u is '$s', not masked"; fail=1; fi
    done
    in_ctr systemctl is-active -q systemd-logind.service && { echo "FAIL: systemd-logind runs inside"; fail=1; }
    # Any device node that shows up under /dev/input must not open (nodev); none should be there.
    dev=$(in_ctr find /dev/input -type c 2>/dev/null | head -1)
    if [ -n "$dev" ] && in_ctr sh -c "exec 3<'$dev'" 2>/dev/null; then
        echo "FAIL: $dev opens inside the container"; fail=1
    elif in_ctr findmnt -n -o FSTYPE,OPTIONS /dev/input | grep -q '^tmpfs .*nodev'; then
        echo "PASS: /dev/input is a nodev tmpfs (${dev:-no device nodes}); input devices can't be opened"
    else
        echo "FAIL: /dev/input is not a nodev tmpfs: $(in_ctr findmnt -n -o FSTYPE,OPTIONS /dev/input || echo host /dev)"; fail=1
    fi
    return "$fail"
}

case "${1:-}" in
build)
    # --network=host: the build fetches crates and k3s (rootless pasta may be denied by SELinux).
    podman build --network=host -f "$repo/packaging/container/Containerfile" \
        --build-arg MELISSA_VERSION="${MELISSA_VERSION:-0.0.0-dev}" \
        --build-arg MELISSA_REVISION="$(git -C "$repo" rev-parse --short HEAD 2>/dev/null || true)" \
        -t "$CTR_IMAGE" "$repo"
    ;;
up)
    if podman container exists "$NAME"; then podman start "$NAME" >/dev/null
    else
        podman image exists "$CTR_IMAGE" || die "no $CTR_IMAGE: run '$0 build' first"
        last=$((APP_PORT_BASE + 79))
        # --privileged: k3s needs to mount, set up netfilter and namespaces for its pods, and the
        #   agent sandbox needs nested namespaces. Rootless, "privileged" means only the
        #   capabilities of your own user namespace; rootful, it is full root on the host.
        # --systemd=always: tmpfs on /run, /tmp; cgroup writable; stop with SIGRTMIN+3.
        # Rootless --network=pasta:--host-lo-to-ns-lo: host 127.0.0.1:UI_PORT reaches the server on
        #   the container's own 127.0.0.1:8080, so the UI stays loopback-only inside (pods cannot reach it).
        # Rootful (no pasta): the bridge network; host 127.0.0.1:UI_PORT goes to :8081 on the container's
        #   eth0, where melissa-ui-forward.socket passes it to 127.0.0.1:8080. Its nftables filter admits
        #   only the bridge gateway (the host) on eth0; pods and other containers are dropped.
        if [ "$ROOTFUL" = 1 ]; then net=(--network=bridge -p "127.0.0.1:$UI_PORT:8081")
        else net=(--network=pasta:--host-lo-to-ns-lo -p "127.0.0.1:$UI_PORT:8080"); fi
        # The container netns's sysctls, as the Quadlet sets them (melissa.container; only net.*).
        # pasta names the interface after the host's, so eth0's own keys only on the bridge; rootless,
        # ping_group_range may only name gids mapped into the user namespace (crun: EINVAL), so rootful only.
        net+=(--sysctl net.ipv4.conf.default.rp_filter=2 --sysctl net.ipv4.conf.default.accept_source_route=0
            --sysctl net.ipv4.conf.default.promote_secondaries=1)
        if [ "$ROOTFUL" = 1 ]; then
            net+=(--sysctl net.ipv4.conf.eth0.rp_filter=2 --sysctl net.ipv4.conf.eth0.accept_source_route=0
                --sysctl net.ipv4.conf.eth0.promote_secondaries=1 --sysctl "net.ipv4.ping_group_range=0 2147483647")
        fi
        podman run -d --name "$NAME" --hostname "$NAME" \
            --privileged --systemd=always --tmpfs /dev/input -e XDG_CONFIG_HOME=/etc \
            ${HOST_TAILSCALE:+-e "MELISSA_HOST_TAILSCALE=$HOST_TAILSCALE"} \
            -e "MELISSA_TAILSCALE_NAME=melissa-$NAME" \
            "${net[@]}" \
            -p "$BIND:$APP_PORT_BASE-$last:30000-30079" \
            -p "$BIND:$APP_PORT_BASE-$last:30000-30079/udp" \
            -v "$VOLUME:/var" \
            --stop-timeout 60 \
            "$CTR_IMAGE" /sbin/init >/dev/null
    fi
    wait_for 60 "systemd in the container" in_ctr test -d /var/lib/melissa-container/etc-melissa
    configure
    echo "Started '$NAME'. Web UI: http://127.0.0.1:$UI_PORT  (k3s takes a minute or two: '$0 status')"
    ;;
status)
    in_ctr systemctl is-system-running || true
    for u in melissa-server k3s melissa-kubeconfig; do printf '  %-20s %s\n' "$u" "$(in_ctr systemctl is-active "$u" || true)"; done
    in_ctr kubectl get nodes 2>/dev/null || echo "  (k3s API not up yet)"
    echo "Web UI: http://127.0.0.1:$UI_PORT   Apps: http://$BIND:$APP_PORT_BASE ..."
    ;;
shell) podman exec -it "$NAME" bash -l ;;
logs) in_ctr journalctl --no-pager -n 200 ${2:+-u "$2"} ;;
down) podman stop "$NAME" ;;
rm) podman rm -f "$NAME" ;;
purge) podman rm -f "$NAME" 2>/dev/null || true; podman volume rm -f "$VOLUME" ;;
preflight) preflight ;;
smoke) smoke ;;
*) sed -n '2,30p' "$0"; exit 2 ;;
esac

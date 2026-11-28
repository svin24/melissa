# Melissa in a container (rootful podman, started by systemd)

Melissa runs as one **rootful** podman container on an existing Linux host: systemd as PID 1 inside
runs the server (web UI), k3s (apps) and the agent sandbox (bubblewrap + egress proxy). systemd on the
host starts it through a Quadlet, so `systemctl start|stop|status melissa` works and it comes up at boot.

Files: `Containerfile` (image), `packages.txt`, `rootfs/` (container-only files on top of
`packaging/common/`, e.g. the Settings → Providers Install/Sign-in units and their polkit rule
`51-melissa-agent-install.rules`), `melissa.container` (Quadlet template), `install.sh`, `uninstall.sh`,
`host/` (the update helper and its path unit, installed on the host), `trust.sh` and `melissa-signing.pub`
(the signature check for the published image; see "Updates"), `escape-test.sh` and
`Containerfile.escape-test` (the sandbox escape suite inside the image; see "Release gate").

## Requirements
- Linux with systemd, cgroup v2 (all of cpu, cpuset, io, memory, pids), podman 5 or newer, root.
- Kernel modules `br_netfilter` and `overlay` (install.sh loads them and adds
  `/etc/modules-load.d/melissa.conf`).
- Free host ports: the UI port (7381; 8080 before 2026-11-28, kept on reinstall), the home network ports
  7380 and 7383 (see "Ports") and the app range (30000–30079).
- The host provides networking, DNS, time and SSH. None of that is in the image. Tailscale is the host's
  when it runs it; otherwise the image carries its own, off until the owner enables it (Settings → Tailscale).
- Ubuntu: no AppArmor profile that restricts `bwrap` (see "Ubuntu and AppArmor"; the preflight checks it).

## Install
Without a checkout (see [get.sh](../../get.sh); `curl -fsSLO` it first to read it):
```
curl -fsSL https://raw.githubusercontent.com/svin24/melissa/master/get.sh | sudo sh
curl -fsSL https://raw.githubusercontent.com/svin24/melissa/master/get.sh | sudo CHANNEL=stable sh       # settings between sudo and sh
curl -fsSL https://raw.githubusercontent.com/svin24/melissa/master/get.sh | sudo sh -s -- --preflight    # only check the host
```
The same command installs, upgrades and reinstalls; no checkout is needed. get.sh:

1. checks for root, Linux, systemd, podman 5+, curl and bash;
2. pulls `ghcr.io/svin24/melissa:$CHANNEL` (`edge` by default; `IMAGE=ghcr.io/svin24/melissa:<tag>` or
   `@sha256:<digest>` for one image; on a reinstall without either, the image in install.env). `beta` and
   `stable` are GitHub Releases (DECISIONS "Release versions: YY.MM.N"): get.sh asks the public releases API
   (`api.github.com/repos/svin24/melissa/releases`, no login) and pulls that version's tag, then names it
   `:beta` or `:stable` locally. Stable is the newest release that is not a pre-release; beta is the newer of
   the newest pre-release and the newest release (beta follows stable). A tag without a GitHub Release is
   ignored. If GitHub answers with its anonymous rate limit (60 an hour per address) or an error, get.sh
   stops and says so (retry later, or `IMAGE=...:<version>`, or edge). The pull uses
   `podman pull --signature-policy`: a temporary policy that rejects everything except that repository
   signed with Melissa's key, plus a temporary registries.d entry so podman reads the cosign signatures.
   The public key is pinned in get.sh itself (`MELISSA_KEY`, the same key as `melissa-signing.pub`;
   test-get.sh checks they match). A wrong or missing signature, or a channel without releases (`beta`
   and `stable` today), stops it here. Nothing on the host changes in this step;
3. copies `/usr/share/melissa/install` (install.sh's `INSTALL_SET`: install.sh, uninstall.sh, trust.sh,
   apparmor.sh, the Quadlet template, the signing key, this README and `host/`) out of the verified
   image, by its ID, into a `mktemp -d` directory;
4. when an earlier install runs that image name on an older image: puts the name back on the old image,
   then (not with `--preflight`) runs the installed `melissa-host-update apply`, so the switch gets the
   datastore snapshot and rollback of Settings → Updates. If that fails, it stops without reinstalling;
5. runs that install.sh with the same environment and argument, then deletes the directory.

`VERIFY=no` does not skip get.sh's check, only install.sh's lasting one.

Why `raw.githubusercontent.com/.../master/get.sh` and not a release asset: it works today (there are
no releases yet, and a release asset needs a release workflow to upload it), it is the edge channel's
own source, and a fix or a key rotation reaches new installs at once. Both are served by GitHub over
HTTPS, so the trust is the same: get.sh itself is the one thing not signature-checked, which is why
it is short and meant to be read first. Once stable releases exist, a release asset
(`releases/latest/download/get.sh`) can be added for people who want a pinned script.

install.sh keeps the install files in `/usr/local/libexec/melissa/install/`, so a reinstall works
without a checkout or a download (`sudo /usr/local/libexec/melissa/install/install.sh`). Every update
of a published image with `VERIFY=yes` (Settings → Updates, the automatic update, a rollback) replaces
that copy with the files of the image Melissa now runs; the installed helper, units and Quadlet change
only when install.sh runs again.

From a source checkout, the published image (no local build):
```
sudo packaging/container/install.sh          # or: just install
just container-smoke                         # sudo: k3s, Traefik, policies, RBAC, NodePort, pod-can't-reach-UI, UI
```
It pulls `ghcr.io/svin24/melissa:edge` (`CHANNEL=edge`, the default): every master commit that passed the
release gate. `CHANNEL=beta` follows the image `:beta` (moved by beta tags `vYY.MM.N-beta.K`, and by stable
tags: beta follows stable) and `CHANNEL=stable` the image `:stable`, once there are any; until then install.sh
stops with "there are no releases on the ... channel yet". (get.sh decides the version from GitHub Releases,
see above.) `CHANNEL` given on a reinstall switches the channel (edge is ahead of beta, beta of stable, so a
switch can go back to an older Melissa; install.sh says so). Before the first pull,
install.sh makes podman require Melissa's signature on that repository (see "Updates"). `VERIFY=no` skips
that; then only TLS to the registry protects the download.

Check a signature by hand with [cosign](https://github.com/sigstore/cosign):
```
cosign verify --key packaging/container/melissa-signing.pub ghcr.io/svin24/melissa:edge
```

A local build instead:
```
just container-build          # rootless build: localhost/melissa:dev
just container-install        # sudo: loads it into root's storage as localhost/melissa:latest, runs install.sh
```
Or by hand:
```
podman save -o melissa.tar localhost/melissa:dev
sudo IMAGE=localhost/melissa:latest IMAGE_ARCHIVE=melissa.tar packaging/container/install.sh
```
A reinstall keeps the image recorded in `/var/lib/melissa-container/install.env` unless `IMAGE` is set.
(That is true of every setting below, see "Reinstall".)

Settings (environment of install.sh): `CHANNEL` (edge), `IMAGE` (`ghcr.io/svin24/melissa:$CHANNEL`),
`VERIFY` (yes), `UI_PORT` (7381), `UI_BIND` (127.0.0.1), `LAN_NAME` (the host's short name; `none`: no
home network HTTPS), `LAN_HTTP_PORT` (7380), `LAN_HTTPS_PORT` (7383), `LAN_BIND` (0.0.0.0), `APP_PORT_BASE`
(30000), `BIND` (0.0.0.0: app ports on every address; Melissa's filter lets only this device in until you
change Settings → Apps, see "Who may open apps"), `APP_ADDRESSES`
(see "Network"), `ALLOW_ADDRESS_MISMATCH` (no), `AUTO_UPDATE` (`registry` | `local` | `off`),
`SCHEDULE` (`daily-03`: when automatic updates run, `daily` or `mon`..`sun` and the hour; a reinstall keeps
the one chosen in Settings), `SET_SYSCTLS` (yes), `DOCKER_FORWARD` (auto; see "Docker on the same host"), `NET_CHECK` (yes).
`install.sh --preflight` only checks.
Running install.sh again updates the installation (the data stays).

### Reinstall: your earlier choices are kept

install.sh writes every install-time setting to `/var/lib/melissa-container/install.env` (`IMAGE`,
`AUTO_UPDATE`, `SCHEDULE`, `VERIFY`, `UI_PORT`, `UI_BIND`, `BIND`, `APP_PORT_BASE`, `APP_ADDRESSES`,
`ALLOW_ADDRESS_MISMATCH`, `SET_SYSCTLS`, `HOST_TAILSCALE`, `TAILSCALE_NAME`, `DOCKER_FORWARD`,
`NET_CHECK`, `NET_CHECK_HOST`). A reinstall or upgrade without environment variables takes them
from there as the defaults and prints one line listing what it kept; a variable you set always wins
(`sudo UI_PORT=9000 packaging/container/install.sh` changes it, and the new value is kept from then on; `APP_ADDRESSES=` clears
the stored addresses). `HOST_TAILSCALE=auto` is stored as the `yes` or `no` it resolved to, so a host
that starts running tailscaled later does not switch Melissa's own Tailscale off on a reinstall; pass
`HOST_TAILSCALE=auto` to decide again. An install.env from before this (without these keys) falls back
to the defaults for the missing ones.

### Upgrading: re-run install.sh before updating to the Secrets-encryption release
Images from 2026-11-28 on encrypt k3s Secrets, and an older image can't read them. The host's update helper
(installed by install.sh) snapshots k3s's datastore before every update so a rollback to an older image can
put it back; a helper from before that takes no snapshot. **Re-run `sudo packaging/container/install.sh`
(same settings) before updating to this release.** Until the host has the new helper, the image keeps
Secrets encryption off for an existing datastore (`k3s-encryption-hold`, from k3s-prepare: it looks for
`snapshots=1` in `/run/melissa-update/helper`) and turns it on at the first start after the helper wrote
that file (any helper run, e.g. the daily check, then the next restart or update).

### Migrating a local-build install
```
sudo IMAGE=ghcr.io/svin24/melissa:edge packaging/container/install.sh
```
switches an installation from `localhost/melissa:latest` to the published image. It keeps the `melissa-var`
volume (apps, chats, logins, config) and sets automatic updates to `registry` (add `AUTO_UPDATE=off` to
keep them off).

Then open the web UI and claim it (see "Signing in"): the first-run setup installs a provider and signs
it in on the page (OpenCode works with free models and no account). Later ones: Settings → Providers.
Or from the host:
```
sudo podman exec -it melissa melissa-setup agent opencode     # free models, no account
sudo podman exec -it melissa melissa-setup agent claude       # Claude subscription (logs in)
sudo podman exec -it melissa melissa-server chat
```

## What install.sh changes on the host
- `/etc/containers/systemd/melissa.container` (Quadlet → `melissa.service`), the volume `melissa-var`.
- `/etc/systemd/system/melissa-update.{path,service}`, `/usr/local/libexec/melissa/melissa-host-update`,
  `/usr/local/libexec/melissa/{uninstall,trust,apparmor}.sh` (uninstall without the checkout),
  `/usr/local/libexec/melissa/install/` (the install files, for a reinstall without the checkout),
  `/usr/local/share/melissa/README.md`, `/var/lib/melissa-container/` (install settings, update status
  and requests, `backup-drives/` where the backup drive is mounted).
- Once the owner picks a backup drive: its mount and automount units in `/etc/systemd/system`
  (`var-lib-melissa\x2dcontainer-backup\x2ddrives-<UUID>.{mount,automount}`) and a drop-in for its
  device (a 10 s timeout while unplugged). uninstall removes them (see "Backup drives").
- `/etc/modules-load.d/melissa.conf` (br_netfilter, overlay).
- Published image only (unless `VERIFY=no`): one entry for `ghcr.io/svin24/melissa` in
  `/etc/containers/policy.json` (created from `/usr/share/containers/policy.json` if missing; the rest of
  the file is kept), the key at `/etc/pki/containers/melissa.pub` and
  `/etc/containers/registries.d/melissa.yaml` (read the signatures stored next to the image). uninstall
  removes all three, and deletes `policy.json` again if install.sh created it and it is back to the default.
- **Host sysctls** in `/etc/sysctl.d/90-melissa-kubelet.conf`: `vm.overcommit_memory=1`,
  `vm.panic_on_oom=0`, `kernel.panic=10`, `kernel.panic_on_oops=1`, `kernel.keys.root_maxkeys=1000000`,
  `kernel.keys.root_maxbytes=25000000`. These are not namespaced: the kubelet inside the privileged
  container sets them on the host anyway (any k3s does), so install.sh sets them openly, prints a notice
  and keeps the old values; uninstall.sh restores them. `SET_SYSCTLS=no` leaves them to the kubelet.
- Melissa's update timers: `melissa-auto-update.timer` (at `SCHEDULE`, off with `AUTO_UPDATE=off`; its time
  in `melissa-auto-update.timer.d/schedule.conf`) and `melissa-check.timer` (daily check, no download). It
  never enables `podman-auto-update.timer`; an install from before 2026-11-28 that had enabled it turns it
  off again, unless other containers use it.
- Only when Docker is on the host: `/etc/systemd/system/melissa-docker-forward.service` and two rules in
  Docker's `DOCKER-USER` chain (see "Docker on the same host"; uninstall removes both).
- Only when the host has AppArmor (Ubuntu): Melissa's profile `/etc/apparmor.d/melissa-container`, loaded,
  for the container alone (see "Ubuntu and AppArmor"; uninstall unloads and removes it).

## Uninstall
```
sudo packaging/container/uninstall.sh            # keeps the data volume and the images
sudo packaging/container/uninstall.sh --purge    # also deletes melissa-var (apps, chats, logins, config) and the images
```
Without a checkout (get.sh installs): `sudo /usr/local/libexec/melissa/uninstall.sh [--purge]`, the copy
install.sh keeps there. It also removes the install files in `/usr/local/libexec/melissa/install/`.

## Network and the web UI
The container sits on podman's default bridge (`podman`, 10.88.0.0/16; must not overlap k3s's
10.42.0.0/16 and 10.43.0.0/16 inside). The server listens on `127.0.0.1:8080` **inside** only. Host
`UI_BIND:UI_PORT` is forwarded to the container's `:8081`, where `melissa-ui-forward.socket`
(`systemd-socket-proxyd`) hands connections to the server. An nftables table (`ui-forward-filter`) accepts
`:8081` only from the bridge gateway on the default-route interface, so **pods and other containers
can't reach the UI**; the smoke test checks that from inside a pod's network namespace.

Apps are reached by their NodePort: container 30000–30079 → host `BIND:APP_PORT_BASE…+79`. install.sh
writes `[apps] addresses` (and `port_offset` for another base) into the server's config so app links
name the right address. Traefik's :80/:443 inside are not published.

`APP_ADDRESSES` defaults from `BIND`: 127.0.0.1 for loopback, `BIND` itself for one address; for
`0.0.0.0` the default route's address, the host's Tailscale addresses and 127.0.0.1 (links then offer
those that Settings → Apps lets in). Every address must be one where `BIND` publishes the ports
(`0.0.0.0` covers all, loopback only loopback, one address only itself), or app links get "connection
refused": the preflight refuses such a mix (e.g. `BIND=127.0.0.1` with a Tailscale address). On a
reinstall, an existing server.toml whose `[apps] addresses` differ from an explicit `APP_ADDRESSES`, or
name addresses `BIND` doesn't cover, or are just `127.0.0.1` (the old loopback default) with a wider
`BIND`, gets just that key rewritten (install.sh prints old and new). `ALLOW_ADDRESS_MISMATCH=yes` skips
the coverage check, for addresses something else forwards. The server is told `BIND` too
(`MELISSA_PUBLISH_BIND` in melissa.container, passed to melissa-server.service) and leaves addresses it
doesn't cover out of the links it gives agents (`reachability` in `app_status`). It can't test them by
connecting: from inside the container a connect to the host's published address fails (no hairpin
through podman's DNAT) even when it works from the host and other machines. An install from before
this has no `MELISSA_PUBLISH_BIND`; rerun install.sh to add it (until then failed probes are only noted).

### Who may open apps (Settings → Apps)
App ports are published on every host address by default; Melissa decides who gets through, with the
setting **Apps open to**: *This device* (default: the same as the old loopback-only install), *Tailnet*
(also Tailscale's 100.64.0.0/10 and fd7a:115c:a1e0::/48) or *Home network* (also the private ranges:
10/8, 172.16/12, 192.168/16, 169.254/16, IPv6 ULA and link-local). Each includes the ones before it.
The owner changes it on the Settings page; an agent can propose it with `set_app_access` when an app
link is left out (`reachability.access` in `app_status`), and the owner approves every widening in the
chat. It applies at once: no restart, no sudo.

How: `melissa-app-access.service` (root, inside the container) loads the nftables table
`melissa_app_access`. It matches traffic to 30000–30079 (TCP and UDP) on its source address in
`prerouting`, before k3s's NodePort DNAT, except from the container itself (`lo`) and pods (`cni0`).
"This device" is the bridge gateway: rootful netavark masquerades connections to the host's
`127.0.0.1:<port>` to it. Everything else is dropped (a drop is final whatever kube-proxy's tables say).
The unit reads the table back to verify it and writes `/run/melissa-app-access/status.json`, which the
page and the app links read. **Fail closed**: if the wanted table can't be loaded or verified it falls
back to "this device", then to letting nothing in; k3s starts only once the table exists; links name
only addresses the filter in force lets in, and the page says what went wrong. Check it with
`sudo podman exec melissa nft list table inet melissa_app_access` and
`sudo podman exec melissa melissa-server app-access status`.

Limits: the container can't see the host's interfaces, so it matches by source range: a host directly on
a carrier-grade NAT network (100.64.0.0/10 outside Tailscale) or on an untrusted private network (hotel
Wi-Fi) lets those peers in under Tailnet or Home network. podman's default network has no IPv6, so IPv6
clients can't reach apps whatever the setting. A host firewall may still apply on top (firewalld lets
podman's published ports through by default, see "firewalld"; others may need 30000–30079 opened). For a restriction at the host as well, set
`BIND` (e.g. `BIND=127.0.0.1`); the server then leaves out addresses `BIND` doesn't cover, and
`set_app_access` can't widen past it.

### Tailscale (Settings → Tailscale)
install.sh checks whether the host runs Tailscale (`tailscale0` exists or `tailscaled.service` is active;
`HOST_TAILSCALE=yes|no` overrides it) and tells the container (`MELISSA_HOST_TAILSCALE` in melissa.container).
- **The host runs it:** Melissa uses the host's as before; Settings → Tailscale only says "Tailscale is not
  managed by Melissa on this system", and Melissa never starts its own.
- **It doesn't:** the image carries the official static Tailscale binaries (pinned in `tailscale.lock`), **off
  by default**. Settings → Tailscale → **Enable** starts `melissa-tailscaled.service` inside the container
  (kernel mode through `/dev/net/tun`, interface `tailscale0`, node name `melissa-<host>` or `TAILSCALE_NAME`,
  state in the `melissa-var` volume under `/var/lib/melissa-tailscale`). **Sign in** opens Tailscale's sign-in
  page in a new tab: whoever opens that link can add this device to their tailnet, so it goes only to the
  browser that asked (never to an agent, a log or the chat). **Disable** asks once, logs the node out and stops
  it. An agent can propose turning it on (`enable_tailscale`); you approve it in the chat.

Apps over Melissa's own Tailscale: tailnet devices reach the app ports on the node's tailnet address or
MagicDNS name (at the NodePort, 30000–30079, whatever `APP_PORT_BASE` is) once Settings → Apps is *Tailnet*
or wider; under *This device* nothing from `tailscale0` gets in. Everything else tailnet devices send to the
container (the web UI, k3s's API, the kubelet) is dropped (`melissa_app_access`'s `input` chain), at every
setting. The web UI reaches the tailnet only through `tailscale serve` (HTTPS, below).

**Open Melissa from your other devices** (Settings → Tailscale, once connected): Turn on asks for your
password and the node's name (it goes into public certificate logs, so pick one that doesn't say who you
are), then runs `tailscale serve --bg --https=443 http://127.0.0.1:8082` inside the container. The UI is then
at `https://<name>.<tailnet>.ts.net` for devices on your tailnet. If your tailnet has HTTPS off, Melissa
shows Tailscale's page to allow it and carries on when it is on. Turn off (or Disable) removes it. Melissa
applies it again at each start. Apps stay plain HTTP on their ports and are never served on that name.

tailscaled listens on 41641/udp, which install.sh publishes on the host (only when the host doesn't run
Tailscale) so other devices can connect directly instead of through DERP relays behind podman's NAT. A host
firewall may still need that port opened for direct connections from other networks.

While it is enabled, tailscaled talks to Tailscale's coordination server and DERP relays; no logs are sent to
Tailscale (`--no-logs-no-support`). Check it with `sudo podman exec melissa tailscale status`.
`uninstall.sh --purge` logs the node out before deleting its state. Changing `HOST_TAILSCALE` later needs
install.sh again. (Settings → Tailscale is now a page of Settings → Remote access.)

### Ports
| Host port | Setting | What |
|---|---|---|
| 7380 | `LAN_HTTP_PORT` | The certificate page (plain HTTP), only while home network HTTPS is on |
| 7381 | `UI_PORT` | The web UI on `UI_BIND` (127.0.0.1); 8080 on installs from before 2026-11-28, kept on reinstall |
| 7382 | | Kept free (pairing, PLAN 105) |
| 7383 | `LAN_HTTPS_PORT` | Melissa and her apps over HTTPS on the home network, only while it is on |
| 30000–30079 | `APP_PORT_BASE` | Apps (Settings → Apps decides who gets in) |

To move an older install to 7381: `sudo UI_PORT=7381 packaging/container/install.sh`, then change SSH
tunnels and the host's `tailscale serve` to the new port.

### Home network HTTPS (Settings → Remote access)
"Open Melissa on your home network" asks for your password, then root's `melissa-home-network.service`
(inside the container) makes a local CA (once, key readable by root only, limited by Name Constraints to
`<name>.local`, its subdomains and the host's home network subnet, at most a /24), issues a certificate for `<name>.local`,
`*.<name>.local` and the LAN address, and opens 7380 and 7383 to private addresses (nft table
`melissa_home_network`; fail closed). `<name>` is `LAN_NAME`, by default the host's short name; the host's
avahi answers `<name>.local` (Fedora has it on), Melissa adds no daemon. App names (`<app>.<name>.local`)
aren't published by mDNS yet. Each phone or laptop installs the CA once from
`http://<name>.local:7380/certificate` (Settings shows a QR code). The host helper reports the LAN address
and prefix (`/run/melissa-update/lan.json`; never a VPN's or a bridge's); when it changes within that
subnet, the certificate is issued again from the same CA. After a move to another network the address
works by name only until the owner uses **Make a new certificate** (a new CA: every device installs it
again). Check
it with `sudo podman exec melissa melissa-server home-network status` and
`sudo podman exec melissa nft list table inet melissa_home_network`. A host firewall must let 7380 and 7383
in from the LAN. Design: `docs/design/HTTPS-ACCESS-2026-11-28.md`, phase 2.

### Signing in
The first person to open the UI claims it: Melissa asks for a one-time **setup code**, printed at the end
of `install.sh`, in its log when it starts (`sudo podman logs melissa`) and by `sudo podman exec melissa
melissa-server setup-code` (valid 1 hour; kept across restarts until it is used or expires). Then a short
setup in the web UI asks for a device name, a provider and a model. That person becomes the owner and invites others from Settings →
People (single-use links, 24 hours). Lost the owner password: `sudo podman exec melissa melissa-server
reset-owner` prints a one-hour link that sets a new one. The CLI (`melissa-server chat`, `ask`, `confirm`)
needs no password: it uses a local socket only root and Melissa's user can open, and acts as the owner.

### From another machine
Melissa takes passwords only over HTTPS or from this device: a sign-in over plain HTTP from another
device is refused. Keep `UI_BIND=127.0.0.1` and use:
- At home: Settings → Remote access → Open Melissa on your home network (above, "Home network HTTPS").
- Melissa's own Tailscale: Settings → Remote access → Tailscale → Open Melissa from your other devices
  (above).
- Tailscale on the host: `sudo tailscale serve --bg http://127.0.0.1:7381` (your `UI_PORT`) serves it on
  your tailnet over HTTPS; Settings → Remote access → Tailscale shows the command. Only for a tailnet of
  people you trust (no Funnel).
- SSH: `ssh -L 7381:127.0.0.1:7381 you@host` (your `UI_PORT`), then open http://127.0.0.1:7381 on your
  machine.
- For apps on the tailnet or the LAN: Settings → Apps (a host firewall other than firewalld must allow
  30000–30079; see "firewalld").

The server checks the host name of every request (against DNS rebinding): `localhost`, loopback addresses,
the node's own MagicDNS name, names in `[web] hosts` in server.toml, and `*.ts.net` over HTTPS from the
host's `tailscale serve`. Other names get "Wrong address". Settings in `[web]`:
- `trust_forwarded`: believe `X-Forwarded-*` on the main listener (the host's `tailscale serve` in front of
  it). Off by default; install.sh sets it when the host runs Tailscale and `UI_BIND` is loopback. Ignored
  when `UI_BIND` is wider: every LAN client would come in as 127.0.0.1 and could name any address.
- `hosts`: more names to answer to, e.g. a LAN name with `UI_BIND` wider than loopback (browsing works;
  sign-in still needs HTTPS or this device).
- `proxy_listen` (127.0.0.1:8082): the listener Melissa's own `tailscale serve` forwards to. Loopback only.

Upgrading: a host `tailscale serve` to the UI port needs `[web] trust_forwarded = true`: run install.sh
again (it adds it), or add it to server.toml by hand. Plain-HTTP LAN access (`UI_BIND` not loopback) now
needs the name in `[web] hosts` to browse, and signing in over plain HTTP from another device is refused
(decided 2026-11-28): use one of the ways above until LAN HTTPS comes.

### Docker on the same host
Docker sets the iptables `FORWARD` policy to DROP and accepts only its own bridges. An nftables accept
(netavark's, for podman's network) doesn't stop the next hook, so Docker's chain still drops the
container's traffic: no DNS, no downloads, no app ports from the LAN.

install.sh sees this (Docker's `DOCKER-USER` chain with a DROP policy, or `docker.service`/`docker.socket`
running or enabled) and installs `melissa-docker-forward.service`. It inserts two rules for podman's
subnet (read from `podman network inspect podman`) into `DOCKER-USER`, Docker's chain for your own rules,
and runs again whenever Docker starts. Without Docker it does nothing. `DOCKER_FORWARD=no` only prints
the commands. By hand (10.88.0.0/16 is podman's default; rules made like this are gone after a reboot):
```
sudo iptables -I DOCKER-USER -s 10.88.0.0/16 -j ACCEPT
sudo iptables -I DOCKER-USER -d 10.88.0.0/16 -j ACCEPT
```
Undo: `sudo iptables -D DOCKER-USER -s 10.88.0.0/16 -j ACCEPT` and the same with `-d`. uninstall.sh
removes the unit and its two rules (only when install.sh added them).

### No network in the container
After the start, install.sh looks up `example.com` from inside the container (a few seconds at most;
`NET_CHECK=no` skips it) and warns when that fails. `melissa-setup` checks the same before a download
and stops at once: "This container can't reach the internet". Likely causes:
- Docker on the host (above): check `sudo iptables -S DOCKER-USER` lists the two rules.
- Another firewall whose forward policy drops podman's network (10.88.0.0/16 by default).
- IP forwarding off on the host: `sysctl net.ipv4.ip_forward` should be 1 (podman turns it on).
Test: `sudo podman exec melissa getent ahosts example.com`.

### firewalld
install.sh only reads firewalld (Fedora, RHEL, openSUSE); it never changes it. podman (netavark, nftables
driver) publishes the web UI and the app ports with its own DNAT rules, and firewalld 2.x
(`StrictForwardPorts`, `/etc/firewalld/firewalld.conf`) decides what happens to them before any zone does:
- **`StrictForwardPorts=no`** (the default): firewalld accepts all DNAT'd traffic, so zone ports and services
  play no part. Melissa's own filter (Settings → Apps) decides who may open apps. The preflight prints the
  default zone and this setting.
- **`StrictForwardPorts=yes`**: firewalld lets through only its own forward-ports, and netavark refuses to
  start any container that publishes ports ("Port forwarding not possible as firewalld StrictForwardPorts
  enabled"), Melissa's included (also the loopback web UI). Adding ports or a service to a zone does not help.
  The preflight stops and prints the commands: set `StrictForwardPorts=no` in `firewalld.conf`, then
  `sudo firewall-cmd --reload`. That holds for every rootful container on the host. The alternative,
  `firewall_driver = "firewalld"` in `containers.conf`, is marked experimental by podman, changes all podman
  networks, and is not tested with Melissa.

netavark puts podman's subnet (10.88.0.0/16) in the `trusted` zone as a runtime-only change, so
`firewall-cmd --reload` drops that entry (netavark's own nftables table stays) until Melissa's container
restarts. To have netavark restore it on every reload: `sudo systemctl enable --now
netavark-firewalld-reload.service` (off by default on Fedora).

### Ubuntu and AppArmor
Supported: Ubuntu 26.04 (the latest; other releases untested). Ubuntu restricts unprivileged user namespaces
(`kernel.apparmor_restrict_unprivileged_userns = 1`) and loads `/etc/apparmor.d/bwrap-userns-restrict`. Its
`bwrap` profile attaches to `/usr/bin/bwrap` by path, inside containers too, and runs what bwrap starts as
`unpriv_bwrap`, which denies every capability: `setpriv` could not switch to the agent's user, and every agent
sandbox would fail.

So on a host with AppArmor, install.sh installs Melissa's own profile and runs the container under it:
- `/etc/apparmor.d/melissa-container` (from `host/apparmor/melissa-container`): `flags=(unconfined)` plus
  `userns,`, the shape of Ubuntu's own profiles for programs that need user namespaces. It is attached by
  name, not by path: only Melissa's container gets it (`PodmanArgs=--security-opt apparmor=melissa-container`
  in the Quadlet; not `AppArmor=`, which Quadlet has only from podman 5.8). Local additions go in
  `/etc/apparmor.d/local/melissa-container`.
- install.sh loads it with `apparmor_parser -r`, checks that it is loaded, records `APPARMOR_PROFILE=yes` in
  install.env and says so (NOTICE). It is loaded again at every boot like every profile there.
  uninstall.sh unloads and deletes it.
- The image's sandbox uses its own copy of bwrap, `/usr/libexec/melissa/bwrap`, which Ubuntu's path-attached
  `bwrap` profile does not match (`find_bwrap` tries it first; `/usr/bin/bwrap` and `PATH` after it).
- The host's restriction stays on for everything else: the sysctl stays 1 and `bwrap-userns-restrict` stays
  loaded. Nothing in `/etc/apparmor.d/disable/` is touched.
- CI's release gate runs the escape suite (and the gVisor test) on Ubuntu 26.04 this way, with the restriction
  asserted on, and checks inside the container that it runs under `melissa-container` ("Release gate").
- Not tried on a real Ubuntu install by us yet; only on the CI runners.

Why the whole container and not a profile for `/usr/libexec/melissa/bwrap`: a path-attached profile would
also match that path in any other container on the host, including pods from images someone crafted with a
file at that path; a profile attached by name applies only where podman is told to use it (docs/DECISIONS.md,
2026-11-27).

Fallback, only when the host restricts and the profile cannot be loaded (no `apparmor_parser`, or it rejects
the profile, e.g. an AppArmor older than 4): the preflight or the install stops, says why, and prints the last
resort, turning Ubuntu's restriction off for the whole host. On a stock Ubuntu host that is:
```
sudo ln -s /etc/apparmor.d/bwrap-userns-restrict /etc/apparmor.d/disable/
sudo apparmor_parser -R /etc/apparmor.d/bwrap-userns-restrict
# only while kernel.apparmor_restrict_unprivileged_userns is 1:
echo 'kernel.apparmor_restrict_unprivileged_userns = 0' | sudo tee /etc/sysctl.d/60-melissa-userns.conf
sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0
```
Undo:
```
sudo rm /etc/apparmor.d/disable/bwrap-userns-restrict && sudo apparmor_parser -r /etc/apparmor.d/bwrap-userns-restrict
sudo rm /etc/sysctl.d/60-melissa-userns.conf && sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=1
```
Caveats of the fallback: it turns off an Ubuntu security restriction for the whole host, not just for Melissa;
any program can then use bwrap (with the sysctl at 0: anything) to create user namespaces; install.sh never
runs these commands and uninstall.sh does not undo them. Either way the container is rootful and
`--privileged`: root in it is root on the host.

## Data and persistence
The container is **recreated from the image at every start** (and on updates). Everything kept lives on
the `melissa-var` volume (`/var`): k3s and app data, the server's state, chats, agent installs and logins
(`/var/lib/melissa/home`). Two things from `/etc` are symlinked onto it: `/etc/melissa` (server.toml,
Settings' providers.toml) and `/etc/rancher/node` (k3s's node password).

### Secrets encryption
k3s encrypts Secrets in its datastore (`secrets-encryption: true` in `10-melissa.yaml`, AES-CBC). The key is
`/var/lib/rancher/k3s/server/cred/encryption-config.json` (root, 0600): a copy of the datastore without it has
unreadable Secrets, so **a backup must include it** with `server/db` and `server/token`, and keep it root-only.
A datastore from before (an update from an older image) is migrated by `melissa-secrets-encrypt.service`: k3s's
`k3s secrets-encrypt rotate-keys` once, while the rotation stage is `start`; `k3s secrets-encrypt status`
inside shows `Current Rotation Stage: reencrypt_finished` when done. An image from before this change can't
read the encrypted Secrets: a rollback to one restores the datastore snapshot (see "Updates").

### Factory reset (Settings → Reset)
Erases Melissa's data and starts her again **unclaimed**, with a new device id and a new setup code.
- **Erased:** people and sign-ins, helpers, chats, files, schedules and permissions, every app and its data
  (the whole k3s datastore), provider sign-ins and API keys (`/var/lib/melissa/home`), Settings
  (`providers.toml`, `ui.toml`, `app-access.toml`, `tailscale.toml`), Melissa's own Tailscale (logged out
  first), the audit log (it starts again with one "factory reset" line) and the journal.
- **Kept:** the image and Melissa's version, `server.toml`, k3s's node password, the voice model, and
  everything on the host (`install.env`, the Quadlet file, the drop-ins; the host's Tailscale is never
  touched).
- **How:** the owner (password entered again) opens Settings → Reset, types `melissa` and confirms. Not
  while an update waits to install. From the host: `sudo podman exec melissa melissa-server factory-reset
  --confirm melissa`. When the web UI doesn't start: `sudo podman exec melissa
  /usr/libexec/melissa/factory-reset --confirm melissa` (runs the reset without the server).
- The server writes a request marker (`/var/lib/melissa-container/reset/factory-reset.json`);
  `melissa-factory-reset.path` starts the root unit `melissa-factory-reset.service`, which stops the server,
  Tailscale and k3s, removes a fixed list (`melissa_settings::factory_reset`), deletes the marker last and
  starts everything again. A marker left by a crash is finished at the next start. Progress:
  `sudo podman exec melissa journalctl -u melissa-factory-reset`. The new setup code:
  `sudo podman exec melissa melissa-server setup-code`.
- Backups: the backup settings and the device's copy of the recovery key are erased too; the backups on
  the drive stay, and the recovery key opens them again.
- To remove everything instead (the volume too), see Uninstall.

## Backups (core only; docs/design/BACKUPS-2026-11-28.md)
Root's `melissa-backup.service` (restic pinned in `restic.lock`) backs up Melissa's state, k3s and every
app's data to a drive, weekly by default. Started by `melissa-backup.path` (server requests in
`/var/lib/melissa-container/backup-request`) and hourly by `melissa-backup.timer` (the schedule). No
Settings page and no drive helper yet; by hand, as root in the container (the target must be a
mounted drive's mount point; an unencrypted backup leaves the apps' secrets out, and provider sign-ins
are never backed up):
- `melissa-server backup setup <empty dir> [--no-encryption]`: set up a drive (prints the recovery key once);
- `melissa-server backup now`, `... snapshots`, `... restore-app <app> [<time>]`, `... status`;
- `melissa-server backup adopt <dir>`: use backups already on a drive (asks for the key).
- A restore keeps the data it replaced next to it as `<volume>.pre-restore-<UTC time>` for 7 days.

### Network facts for Settings → Help (host side)
`sudo /usr/local/libexec/melissa/melissa-host-update network` writes
`/var/lib/melissa-container/status/network.json` (read inside at `/run/melissa-update/network.json`):
`UI_BIND` and `UI_PORT` from `install.env`, whether firewalld runs and with `StrictForwardPorts`, and
whether ufw is active. It only reads, never changes the firewall. It is written at every start and on the
server's `network-check` request (Settings → Help, Check again).

### Backup drives (host side)
The container never touches the host's devices; `melissa-host-update` (root on the host) does:
- `sudo /usr/local/libexec/melissa/melissa-host-update drives` writes
  `/var/lib/melissa-container/status/drives.json` (every filesystem with its size, free space, file
  system, whether it is on the system disk and may hold backups; the server reads it at
  `/run/melissa-update/drives.json`). It is also written at every start, with the daily check and on
  the server's `drives-scan` request.
- `... drive-use <filesystem UUID>` (the server's `backup-drive-use-<UUID>`): writes a mount and an
  automount unit for that filesystem at `/var/lib/melissa-container/backup-drives/<UUID>` (by UUID;
  `nosuid,nodev,noexec`; unmounted after 10 idle minutes so a disk can sleep; `DRIVE_AUTOMOUNT=no`
  for install.sh, kept in `install.env`: mounted whenever plugged in). Inside the container it is
  `/run/melissa-backup/<UUID>`, the backup target. Never formats; refuses the system disk (every
  device of a multi-device btrfs), a disk the host mounted itself (`/home`, `/srv`, ...: reason
  `in_use`), vfat, a read-only or a too small (< 8 GiB) filesystem and an ntfs-3g (FUSE) mount. A
  drive the desktop has mounted under `/run/media` or `/media` is mounted a second time at Melissa's
  place (`mounted_at` lists the other).
- `... drive-forget` (`backup-drive-forget`): unmounts it and removes the units; its backups stay.
  Refused (`busy`) while a backup runs. uninstall.sh does this first; `--purge` stops while a drive
  is still mounted and in use.
- Installs from before 2026-11-28 lack the Quadlet line that shares the drives
  (`Volume=...backup-drives:/run/melissa-backup:rslave`; `drives_shared` is false): re-run install.sh.

## Updates (Settings → Updates)
- **Automatic**: `melissa-auto-update.timer` runs `melissa-host-update auto` at the owner's time
  (Settings → Updates → When: every day or one weekday, a whole hour in the host's time, default
  `daily-03`), within 15 minutes after it (`RandomizedDelaySec=900`). A device that was off then waits for
  the next time (`Persistent=false`). The Quadlet has no `AutoUpdate=`, so a host-wide
  `podman-auto-update.timer` leaves Melissa alone. auto = apply, except that a version that did not start
  or was rolled back from is skipped until a newer one comes out.
- **Daily check**: `melissa-check.timer` looks for a newer image every day, automatic updates on or off. It
  downloads nothing: it compares the tag's manifest digest (`skopeo inspect`, which also gives the version
  and download size; without skopeo one `HEAD` request to the registry) with the running image's.
- **Check / Apply / Roll back**, the switch and the time in Settings. The server can't run the host's
  podman. It creates an empty file in `/run/melissa-update-request` (bind mount of
  `/var/lib/melissa-container/request`) named `check`, `apply`, `rollback`, `auto-on`, `auto-off` or
  `schedule-<daily|mon|...|sun>-<00..23>`. `melissa-update.path` starts `melissa-host-update requests`,
  which acts on those names only (never reads contents; anything else is deleted). The switch and the time
  are written to `install.env` (`AUTO_UPDATE`, `SCHEDULE`) and the timer's drop-in. Results go to
  `/var/lib/melissa-container/status` (read-only inside at `/run/melissa-update`): `status.json` (images,
  schedule, next run, held version, last update), `last.json` (the last action's outcome) and, while one
  runs, `action.json` (step and download progress, about once a second). One action at a time (`flock`).
  - apply: pull (registry; progress from podman's temporary download directory), stop Melissa and snapshot
    k3s's datastore (below), start the new image, wait for the server; if it doesn't come up within 3
    minutes, retag the old image, restart on it and hold the new version (automatic updates skip it;
    Settings offers Try again).
  - rollback: the image Melissa ran before is kept as `localhost/melissa-rollback:previous`; rollback
    retags it, restarts and holds the version it left until a newer one comes out.
  - datastore snapshots: before every image switch the helper copies k3s's `server/db`, `server/cred` (with
    the Secrets encryption key) and `server/token` off the stopped `melissa-var` volume into
    `/var/lib/melissa-container/snapshots/<UTC time>-<image id>` (root, 0700; the newest 3; `meta` records
    the image left and the one coming, the datastore format each needs, and a hash of k3s's token, which
    identifies the datastore). Not enough disk for it: no update. Going back to the image left (a failed
    update, or Roll back) when the two formats differ (another Kubernetes minor, or Secrets encryption on
    or off) restores that update's snapshot, and only that one (named in the in-progress marker, then in
    `rollback-snapshot`): a half-written one means the new image never ran, so nothing is restored.
    Refused when the live datastore is another one (a factory reset since; the reset also asks the helper
    to delete the snapshots with a `forget-snapshots` request). Cluster changes since the update (apps
    deployed or removed) are lost, app data stays. The restore is staged on the volume (`db.restore`) and
    swapped in by renames; a failure puts the original back. If even that fails, Melissa is left stopped,
    `status.json` has `datastore_error` and updates are refused until the owner has looked and removed
    `/var/lib/melissa-container/datastore-error`. The replaced datastore is kept in the snapshot's
    `replaced-<time>/`. Same format: nothing restored. A snapshot is not a backup (same disk, pruned).
  - local image (`localhost/`): nothing to look up; apply and auto restart on a newer image loaded under
    the same name.
- Same from the host: `sudo /usr/local/libexec/melissa/melissa-host-update check|apply|rollback|status`.
- **Signature check** (published image): podman's `/etc/containers/policy.json` requires a `sigstoreSigned`
  signature by Melissa's key (`keyPath`, `matchRepository`) for `ghcr.io/svin24/melissa`. It applies to every
  pull of that repository: install, Settings → Updates and automatic updates. If the signature is missing
  or does not match, podman refuses the pull, the running image stays, and Settings → Updates shows the error.
  Other images are not affected. Local builds (`localhost/`) are not signed and not checked.
- Version: `/usr/lib/melissa/release` in the image (`MELISSA_VERSION`, `MELISSA_REVISION`) and the
  image labels; Settings shows them with the image digest from the helper (or the image name and ID from
  `/run/.containerenv` without it). Versions are dated (docs/DECISIONS.md, "Release versions: YY.MM.N"):
  `26.12.0` stable, `26.12.0-beta.1` beta, `26.12.1-edge.1532+g9e2b5f1` edge (`scripts/version.sh`).
- Channels: the daily check also asks whether the repository's `edge`, `beta` and `stable` tags exist
  (`channels` in status.json); Settings → Updates says "no releases yet" for a channel without one. An
  install that follows such a channel gets "No releases yet" on the page, not an error.

## Release gate (sandbox escape suite)
An image is releasable only after the sandbox escape suite (docs/agent-skills/sandbox-escape-tests.md) passed
**inside it**:

```sh
just container-build            # localhost/melissa:dev from the current commit
just escape-test-image          # or: just escape-test-image localhost/melissa:<tag>
```

`escape-test.sh` builds the Containerfile's `escape-build` stage (the suite's test binary and the test-only
probe helper; the image itself never contains them, its lint checks that), adds them under
`/opt/melissa-escape` to a throwaway copy of the image with k3s and the server masked, copies that into root's
storage, boots it like the Quadlet (rootful, `--privileged --systemd=always`, podman's network, no published
ports, container name `melissa-escape-test`, so an installed `melissa` keeps running; on a host with AppArmor
under Melissa's profile, loaded with `sudo packaging/container/apparmor.sh load` and checked) and runs the suite as
`melissa` with the server unit's hardening. Needs sudo. Output: the probe table and
`target/escape-test-image.log`.

On a pass, and only when the image's revision label is the commit the suite was built from (no local changes
under `crates/`), it tags the image `localhost/melissa:escape-tested`. Any run on an image first removes that
tag from it, so a failing run revokes an earlier pass. CI runs this gate before every publish and pushes only
`:escape-tested`, and only when its image ID is the one it built (see "Published images and CI").

## Published images and CI
`.github/workflows/container.yml` builds the image on GitHub's `ubuntu-26.04` runner the same way as
`just container-build`, runs the release gate, then publishes to `ghcr.io/svin24/melissa`:

| Trigger | Tags |
|---|---|
| push to `master` | the edge version with `_` for `+`, e.g. `26.12.1-edge.1532_g9e2b5f1` (never moved), then `edge`; none for a push that only changes `docs/`, `README.md` or `AGENTS.md` (`edge` stays on the last image) |
| tag `vYY.MM.N-beta.K` | `YY.MM.N-beta.K` (never moved), then `beta` |
| tag `vYY.MM.N` | `YY.MM.N` (never moved), then `YY.MM`, `stable` and `beta` (beta follows stable) |
| manual run | none: build and gate only |

For a release tag, a last job (`release`, after `publish` and `verify`) creates the GitHub Release for it
with generated notes: a normal release for `vYY.MM.N`, a **pre-release** for `vYY.MM.N-beta.K`. It is the
only job with `contents: write`, and only a tag push runs it (nothing runs on ordinary master pushes beyond
the edge publish). A tag whose image failed any gate has no Release.

### Cutting a release
1. Check the tag: `just release-check vYY.MM.N` (or `vYY.MM.N-beta.K`): the form, newer than every release
   tag, the commit on master.
2. Tag that commit and push the tag (`git tag vYY.MM.N && git push origin vYY.MM.N`). This is the owner's
   step and the only one besides the next.
3. Approve the `stable` environment when the `publish` job waits for it. CI then builds, runs both gates,
   publishes and signs the image, verifies it as a device would and creates the GitHub Release (stable: a
   release; beta: a pre-release), and moves `:beta` and `:stable` (a stable tag moves both).

Nothing to upload by hand. A re-run of a failed tag build keeps an existing Release. To withdraw a release,
delete the Release (devices then see the previous one); the image tags stay in the registry.

- The version: a tag is its own (`scripts/version.sh --tag`, also `just release-check vYY.MM.N`: the
  form, newer than every release tag, the commit on master); a master build gets `YY.MM.N-edge.C+g<sha>`
  (`scripts/version.sh`, from the full history). It is compiled into the binaries (`MELISSA_VERSION`), written
  to `/usr/lib/melissa/release` and set as the label `org.opencontainers.image.version`. Crate versions in
  `Cargo.toml` are not release versions. Beta and stable tags publish from the `stable` environment.
- The image is pushed once, to the immutable tag. It is signed by digest with Melissa's cosign key (legacy
  signature format, which podman reads; recorded in the Rekor transparency log) and gets a GitHub build
  provenance attestation. The moving tags are added afterwards, registry-side, to the same digest.
- A last job checks the result as a device would: `cosign verify` without credentials, and a podman pull
  with the policy install.sh writes; the same pull with another key must be refused.
- Before the gate the job loads Melissa's AppArmor profile (`apparmor.sh load`, what install.sh does) and
  asserts that Ubuntu's restriction is still on (`kernel.apparmor_restrict_unprivileged_userns` is 1,
  `bwrap-userns-restrict` loaded). escape-test.sh and gvisor-test.sh run the image under the profile and
  check it applies, so a pass shows the image works on a stock Ubuntu 26.04 ("Ubuntu and AppArmor" above).
- `gvisor-test.sh` is the second hard gate: it runs on its own runner as soon as the escape gate passed,
  with that image, and publishing waits for it (about two minutes).
- Build cache: the Containerfile's cache mounts (cargo registry and target dir, cargo-about, the whisper.cpp
  build; rootless buildah keeps them in `/var/tmp/buildah-cache-<uid>`) are kept between runs with
  `actions/cache`, keyed on the builder's `rustc -vV` and the build inputs (Cargo.lock, Cargo.toml files,
  Containerfile, whisper.lock, whisper-build.sh). Only pushes to master save it, after dropping Melissa's own
  crates (rebuilt every time anyway). Manual runs may read master's cache; release tags build without any
  cache. To start afresh, change `CACHE_PREFIX` in the workflow.
- The signing key's private half lives in the GitHub environments `edge` and `stable`
  (`COSIGN_PRIVATE_KEY`, `COSIGN_PASSWORD`), never in the repo.

## gVisor for apps
Apps run under gVisor by default (the app spec's `isolation`, docs/agent-skills/app-deploy.md): the image
carries runsc and its containerd shim (`gvisor.lock`, about 120 MB unpacked), and `k3s-prepare` gives k3s the
`runsc` runtime and the `gvisor` RuntimeClass at every start. Nothing to set up on the host: the systrap
platform needs no KVM. The startup summary (`journalctl -u melissa-server` inside) says `gVisor: on (runsc
release-…)`. Check an image end to end, next to an installed `melissa` (own name, volume and tag; no ports;
removed afterwards; needs sudo and the network for a busybox image):

```sh
just container-build
just gvisor-test-image          # or: just gvisor-test-image localhost/melissa:<tag>
```

## Security
- `--privileged` rootful: the container has **root on the host**. k3s needs mounts, netfilter and network
  namespaces; the agent sandbox needs nested namespaces. Inside, the server runs as the unprivileged
  `melissa` user and each agent in its own bubblewrap sandbox with an egress proxy, as its own host user
  from `melissa`'s subordinate ids (`/etc/subuid`: `melissa:1879048192:65536`, set in the image; agent users,
  DECISIONS). With rootful podman those ids are the host's own: no host user has them.
- SELinux reads as disabled inside (k3s `selinux: false`); the host confines the container as podman does.
- The host's devices and power stay the host's: `--privileged` shares `/dev` and a writable `/sys`, so the
  image has no udev (a udevd inside replayed "add" for every host device, such as USB drives, at each start),
  and masks udev, `systemd-sysctl`, logind and the sleep targets; `/dev/input` is hidden. The image lint and
  the escape-test gate check this. The container's own network namespace gets its few `net.*` settings
  (loose `rp_filter`, no source routing, unprivileged ping) from `Sysctl=` lines in the Quadlet, and again
  at boot from `melissa-netns-sysctl.service` (for installs with an older Quadlet; it skips itself unless
  the container is on podman's bridge). Nothing inside sets host-wide sysctls.
- The update channel carries three fixed words as file names; the host helper takes no arguments from
  the container.

## Rootless (unsupported)
Rootless podman needs cpuset delegation for the user and pasta networking (`--host-lo-to-ns-lo`); it
worked on 2026-11-19 with the earlier image but is no longer tested. `scripts/container-run.sh` still has
the rootless path for experiments.

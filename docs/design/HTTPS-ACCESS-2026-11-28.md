# HTTPS access from other devices (2026-11-28)

MVP blocker #1: open the web UI from a phone or laptop without sending passwords over plain HTTP.
Owner decisions: DECISIONS 2026-11-28 "HTTPS access from other devices". Open items: PLAN Q22, Q85b, Q87a,
Q87f, Q110. Names and addresses below are placeholders (`melissa-box.example-tailnet.ts.net`, `100.64.0.x`).

## Summary

- **Phase 1 (built): Tailscale serve.** Melissa's own tailscaled terminates HTTPS with a Let's Encrypt
  certificate for `<node>.<tailnet>.ts.net` and proxies to a second loopback listener in the server. The owner
  turns it on from Settings → Tailscale, with the password. Only tailnet devices reach it.
- **Phase 2 (built 2026-11-28, needs real devices): home network HTTPS.** A root-held, name-constrained
  local CA issues a certificate for `<name>.local`, `*.<name>.local` and the LAN address, served on port
  7383; a plain certificate page on 7380 hands out the CA. Settings → Remote access (was Settings →
  Tailscale) turns it on with the password. Apps open by name, `https://<app>.<name>.local:7383`. See
  "Phase 2: how it works" below.
- **Later: a confirm service on its own hostname.** Root's on-screen confirmations (PLAN Q108) can't live on
  the ts.net origin. `ts.net` is on the Public Suffix List, so every node is its own site, but the `melissa`
  uid (and so an unsandboxed agent, Q85h) can rewrite Melissa's serve config and put anything on that origin.
  The confirm service needs a hostname and a listener the `melissa` uid can't touch.

## Phase 1: how it works

```
phone (tailnet) --HTTPS--> tailscaled (in the container, :443 on tailscale0)
                              --HTTP--> 127.0.0.1:8082  [web] proxy_listen, trusts the proxy
host 127.0.0.1:UI_PORT --> container :8081 (socket proxy)
                              --HTTP--> 127.0.0.1:8080  listen, trusts nothing (by default)
```

- **Turning it on.** Settings → Tailscale shows a row "Open Melissa from your other devices" once Melissa's
  Tailscale is connected. Turn on opens a form: a notice that the device name goes into public certificate
  logs, the name (default the node name; it can be changed first, `tailscale set --hostname`), and the
  owner's password (`/ui/settings/tailscale/serve`, a password path, see below). Melissa runs
  `tailscale serve --bg --https=443 http://127.0.0.1:8082` as the server's uid (already tailscaled's
  operator). Audited `tailscale.serve_on`; a rename is audited separately.
- **HTTPS off for the tailnet.** The CLI prints a `https://login.tailscale.com/f/serve?...` page and waits.
  Melissa shows "Allow HTTPS in Tailscale" (opens in a new tab), keeps the CLI waiting in the background and
  polls; Cancel stops it. Same shape as the sign-in URL flow.
- **Every start.** When the setting is on, the server applies the target again (`serve reset`, then serve).
  When the status shows a config that isn't exactly Melissa's (only TCP 443 HTTPS, one handler `/` to the
  target, no Funnel), it applies it again.
- **Turning it off.** Turn off (no confirmation: easy to undo) saves the setting as off, then runs
  `tailscale serve reset`; Disable does that first and says the HTTPS address stops working. Audited
  `tailscale.serve_off`.
- **Something served while it is off.** Melissa's tailscaled serves her UI alone. While the setting is
  off, every read of the state (the Settings page, `tailscale_status`) checks `tailscale serve status` and
  resets anything configured (e.g. an agent, as the `melissa` uid, serving an app port on the node's ts.net
  name), audited `tailscale.serve_off` by `melissa`. A config with Tailscale Services is never "ours".
- **Agents.** `tailscale_status` says whether it is on and the address; there is no tool to turn it on.
- **The host runs its own Tailscale** (`HOST_TAILSCALE=yes`): Melissa doesn't touch it. The row shows
  `sudo tailscale serve --bg http://127.0.0.1:<UI port>` with Copy (an approved exception to "no host commands
  in the UI"); install.sh prints the same.

## Security

- **Two listeners.** Only the second listener (`[web] proxy_listen`, loopback, must differ from `listen`)
  believes `X-Forwarded-Proto/For/Host`. Every listener strips forwarded and Tailscale identity headers first
  (`crates/web/src/front.rs`); the trusting one puts back `X-Forwarded-Proto: https` and the client address.
- **`https()`** is now only `X-Forwarded-Proto: https` after that layer. The old fallback (an `https://`
  Origin) is gone: a browser on plain HTTP could not send one, but any non-browser client could.
- **Cookies.** Over HTTPS only `__Host-melissa_session` (Secure) counts; the plain cookie is ignored, since
  anything that can answer on the host name over HTTP could set it.
- **Passwords over plain HTTP** (`/login`, `/claim`, `/reauth`, `/invite/*`, `/ui/account/password`,
  `/ui/settings/tailscale/serve`) are refused with 403 unless the Host is loopback (this device or an SSH
  tunnel). The form says to open the HTTPS address.
- **Host names** (against DNS rebinding): loopback names, this node's MagicDNS name, `[web] hosts`, and on a
  trusting main listener `*.ts.net` over HTTPS. Anything else gets 421.
- **HSTS** only on the ts.net origin through the serve listener: `max-age=86400`, no `includeSubDomains`, no
  `preload`.
- **Sign-in limits** (Q87a) count per client address (the last `X-Forwarded-For` entry) only on a trusting
  listener; elsewhere every request still comes from loopback. A full table (10,000 keys) drops stale
  counters and addresses first and never a username's counter that still has failures; only at a hard cap
  (100,000) do usernames go, those with the fewest failures first, so flooding it with made-up names or
  addresses can't reset the counter of a username being guessed.
- **`[web] trust_forwarded`** (the main listener believes `X-Forwarded-*`) is off by default. install.sh
  sets it only when the host runs Tailscale and `UI_BIND` is loopback (the host's `tailscale serve` in
  front of the UI), marked as its own line, and removes that line again when either stops being true. The
  server ignores it when the container publishes the UI beyond loopback (`MELISSA_UI_BIND`): every
  connection through the UI forward arrives as 127.0.0.1, so a LAN client could name any address and never
  fill the per-address limit. Local users on the host can still do that with the setting on (accepted:
  the per-username limit still holds).
- **Tailscale identity headers** are shown with the browser's name in Account → sessions and audited, never
  used to sign in.
- **Apps are never served over HTTPS on the UI hostname.** HSTS would turn their `http://<name>:<port>`
  links into HTTPS, so app links leave out the MagicDNS name while serve is on, and pages loaded through serve
  don't offer the Host they came in on. Apps stay plain HTTP on their ports (Q56).

## Migration

- **Host `tailscale serve` → 127.0.0.1:UI_PORT** keeps working after running install.sh again (it writes
  `[web] trust_forwarded = true` when the host runs Tailscale and `UI_BIND` is loopback). An image update
  alone doesn't run install.sh: until then, or on a Nix/host install, set it by hand (`[web]
  trust_forwarded = true` in server.toml; NixOS: `services.melissa.settings.web.trust_forwarded = true`).
  The main listener accepts `*.ts.net` names only when the proxy says HTTPS.
- **Plain-HTTP LAN access** (`UI_BIND` not loopback) now gets 421 for names Melissa doesn't know, and sign-in
  is refused over plain HTTP. Add the name to `[web] hosts` to browse; sign in through SSH, Tailscale serve
  or (later) phase 2. **Owner accepted (2026-11-28)** that signing in over plain HTTP from another device on
  the LAN is refused; LAN HTTPS (phase 2) is the fix (PLAN Q110 (i)).
- **The UI port moved to 7381** (phase 2, 2026-11-28). A new install publishes the UI on
  `127.0.0.1:7381`. A reinstall keeps the old port: install.sh keeps `UI_PORT` from `install.env`, and an
  `install.env` from before UI_PORT was recorded means 8080 (it says so). Move an existing install with
  `UI_PORT=7381 sudo ./install.sh` and update SSH tunnels and the host's `tailscale serve` to the new port.
  Inside the container the server still listens on 127.0.0.1:8080. The home network ports (7380, 7383)
  are new: free them on the host or set `LAN_HTTP_PORT`/`LAN_HTTPS_PORT` (the links then name those).
- **Settings → Tailscale** is now a page of Settings → Remote access; `/settings/tailscale` still works.

## Not done (security review 2026-11-28)

- The serve listener (`proxy_listen`) is bound at every start when Melissa runs Tailscale, not only while
  serve is on. It is loopback only; anything that reaches it (root, the `melissa` uid, an unsandboxed
  agent) can already do more. Binding it on demand needs the listener to follow the setting.
- The main listener with the host's own Tailscale accepts any `*.ts.net` name over HTTPS, not only the
  host's node name: the container can't read the host's tailscaled.

## Unverified (needs a real tailnet)

- The exact CLI output and waiting behaviour when HTTPS is off for the tailnet.
- That tailscaled intercepts :443 for serve before the container's nft `input` chain (which drops all but
  the app ports from `tailscale0`).
- That operator rights suffice for `serve` and `set --hostname`.
- That `tailscale serve` sends `X-Forwarded-Proto: https` and appends to `X-Forwarded-For` (Q87f).
- The certificate is fetched on the first visit; the first page load can take a few seconds.

## Phase 2: how it works (built 2026-11-28)

Owner decisions 2026-11-28 (DECISIONS "Home network HTTPS"); Penpot drafts "Home network HTTPS" and "App
links by name". Placeholders below: `melissa-box`, `192.0.2.10`.

**Ports (the LAN range, 7380–7383).** 7380: the plain-HTTP certificate page. 7381: the web UI on the host's
loopback (`UI_PORT`; was 8080, see Migration). 7382: kept free for pairing (Q105). 7383: HTTPS. Port 443 is
not used for the MVP. The Quadlet publishes 7380 and 7383 on `LAN_BIND` (0.0.0.0); the container's nft table
`melissa_home_network` decides who gets in.

**The name.** `<name>` is install.sh's `LAN_NAME`, by default the host's short hostname in lower case
(`LAN_NAME=none`: no home network HTTPS). It reaches the server as `MELISSA_LAN_NAME`. mDNS: the host's
avahi already answers for `<hostname>.local` on Fedora (checked: `avahi-resolve -n <hostname>.local`
answers, nsswitch has `mdns4_minimal`), so Melissa adds no daemon. Avahi does **not** answer for
`<app>.<name>.local`: app names by mDNS need a host-side publisher (an `/etc/avahi/hosts` entry per app, or
`avahi-publish -a`), not built; until then app names resolve only where something else answers them (a
router's DNS, a hosts file). Open: Q119.

**Root's unit `melissa-home-network.service`** (oneshot, `CAP_NET_ADMIN`, started by the server through a
polkit rule that allows only this unit and only `start`; also at boot before the server):

- reads the switch (`/etc/melissa/home-network.toml`, the `melissa` uid writes it), the name and the LAN
  address and its prefix the host helper reports (`/run/melissa-update/lan.json`: RFC 1918 only, on the
  default route's interface or another one, never a VPN, tunnel or container/VM bridge: `wg*`, `tun*`,
  `tailscale*`, `zt*`, `podman*`, `docker*`, `veth*`, ...);
- keeps the CA in `/var/lib/melissa-container/home-network-ca` (0700 root): ECDSA P-256, 10 years,
  `pathLen 0`, a **critical Name Constraints** extension: permitted DNS `<name>.local` (which covers its
  subdomains) and the subnet the device was on when the CA was made, its own prefix but never wider than
  a /24 (`192.0.2.0/24` for `192.0.2.10/16`; a /28 stays a /28); no IPv6 (all IPv6 names are refused).
  Made without a LAN address, it excludes every address. The melissa uid and agents can't read the key.
  A CA from before this rule (every private range) is made again;
- issues the leaf (`<name>.local`, `*.<name>.local`, the LAN address while the CA's subnet holds it; 397
  days, re-issued 30 days before expiry, when the name, the address or the CA changes) into
  `/var/lib/melissa-container/home-network-tls` (2750 root:melissa; `key.pem` 0640, `cert.pem` and `ca.der`
  0644);
- makes a new CA when the owner asks ("Make a new certificate": the setting's `ca_round` differs from the
  CA's);
- loads the nft table: TCP 7380 and 7383 from `lo` always, from private addresses not on `cni0` (pods) or
  `tailscale0` only while on, everything else dropped; reads it back to verify. **Fail closed**: if the
  certificate can't be made or the table can't be verified, the ports stay shut;
- writes `/run/melissa-home-network/status.json`.

rcgen (in-process, the rustls project's crate) makes the certificates rather than openssl: one code path
for root and the tests, no shell quoting of names, and the name constraints are tested against rustls'
verifier (forged leaves for `example.com`, `203.0.113.7`, `fd00::1`, and private addresses outside the
subnet are rejected; one inside the device's own /24 would verify: the limit of a subnet constraint).

**The LAN address changes** (a new router, DHCP): the host helper writes `lan.json` at start and daily and
on request (`lan-scan`); the server asks every 10 minutes while on and starts root's unit when the address
or expiry calls for a new leaf. Within the CA's subnet the CA stays, so devices keep trusting it. Outside
it the CA isn't widened: the leaf names only `<name>.local` (which keeps working where mDNS does), and
Settings → Remote access says "This device moved to another network" with **Make a new certificate**
(password again, audited): a new CA for the current subnet, which every device installs again.

**Copy.** The pages say what the certificate covers, plainly: "It only works for `<name>.local`, its apps
and this device's address on your home network." (Earlier "it can't be used for any other website" was
not true of a CA for every private range.)

**The server** (`melissa_web::home_network`) listens on 0.0.0.0:7383 (rustls, HTTP/1.1, 10 s handshake,
256 connections) and 0.0.0.0:7380 only while the switch is on and root reports the ports open with a
certificate in place; it closes both when turned off. The leaf is read again when root replaces it. The
front layer (`front.rs`, `Kind::HomeNetwork`): HTTPS without trusting any header; Host must be
`<name>.local`, the LAN address in the certificate (or the one the host reports), or `<app>.<name>.local`;
a Host that differs from the TLS server name is refused (421); no HSTS on `.local` (an app's plain links on
the same name must keep working). Session cookies are `__Host-` and `Secure` there; passwords are taken
over it. The plain listener answers only `GET /certificate`, `/certificate/ca.crt`, `/certificate/check.svg`,
the assets and `/` (a redirect): no sign-in, no state-changing route, no data beyond the CA's public
certificate and its fingerprint.

**Apps by name.** On the HTTPS listener `<app>.<name>.local` goes to that app's NodePort on 127.0.0.1
(the app's port minus `[apps] port_offset`), only while "Apps open to" is Home network in force (else 403);
only to a NodePort in the app range (30000–30079), never Melissa's or k3s's ports. WebSocket upgrades are
carried through; each tunnel keeps its connection's slot (256 per listener), and the listener closes all
of them when the switch goes off or "Apps open to" narrows (checked every 2 s). Chosen over the k3s
ingress: no new controller, and the app access rule is checked in the same place. Cookies: the proxy
takes Melissa's own (`melissa_*`, with any `__Host-`/`__Secure-` prefix) out of what an app gets and drops
the Domain attribute of every Set-Cookie an app sends, so cookies set through it stay on the app's own
name. Not covered: script in an app's page can set a cookie for `.<name>.local` itself, and
`*.<name>.local` are one site for SameSite; Melissa trusts only its `__Host-` session cookie over HTTPS,
which such a cookie can't replace. The Apps list shows the name to
visitors on the home network; an app's details get an Address card with one row per network (Home network
by name, Tailnet `http://100.64.0.x:<NodePort>`, This device `http://localhost:<port>`), and a "Set up
this device" notice where the page didn't come by the name.

**Devices** install the CA from the certificate page (a QR code in Settings → Remote access opens it by
LAN address), with steps for Android, iPhone, Windows, macOS and Linux and "Check it works" (an image from
the HTTPS address; the page's CSP allows that one origin). Android apps and some browsers refuse
user-installed CAs: the Android app (6b) pins the CA instead. Open: Q22, Q119.

Needs real devices: mDNS for `<name>.local` on Android and Windows; the CA install steps on Android and
iOS (the profile flow, "Certificate Trust Settings"); name-constraint handling on every OS and browser
(fail-closed: a client that can't read it rejects the certificate); NodePorts on 127.0.0.1 inside the
container (kube-proxy's `route_localnet`).

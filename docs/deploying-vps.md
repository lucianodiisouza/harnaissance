# Deploying harn on a VPS

How to run `harn serve` on a public VPS with authentication on, TLS in front, a firewall, and backups. For the comparison of tunnel providers (Tailscale, Cloudflare, ngrok) and why you might prefer one over a public host, see [remote-access.md](remote-access.md). This guide is the VPS how-to that its "VPS mode" section defers to.

The shape of the deployment:

```
browser ──HTTPS──▶ Caddy (:443, Let's Encrypt) ──HTTP──▶ harn serve (127.0.0.1:7778)
```

harn itself never speaks TLS and never listens on a public interface. Caddy terminates TLS and proxies to harn's loopback port.

## 1. Provision the server

Any small Linux VPS works. Costs and latency for Hetzner and DigitalOcean are in the "VPS mode" section of [remote-access.md](remote-access.md); they are not repeated here. You also need:

- a DNS name (for example `harn.example.com`) with an `A`/`AAAA` record pointing at the server, since Let's Encrypt needs it to issue a certificate;
- `git`, a Rust toolchain (harn builds itself on install and update), and the agent CLI you use (`claude`, logged in as the user that will run it);
- a non-root user to run harn (below, `harn`). Do not run harn as root.

## 2. Install harn and the service

As the `harn` user, clone the repository and build:

```sh
git clone <harnaissance repo> ~/harnaissance
cd ~/harnaissance
cargo build --release
./target/release/harn service install
```

`harn service install` (`crates/harn/src/service.rs`) installs the build as a versioned copy under `~/.harn/versions`, writes a **systemd user unit** (`~/.config/systemd/user/harn.service`) running `harn serve`, and enables it. Two VPS-specific notes:

- A user unit stops when the user logs out unless lingering is on. Run once as root: `loginctl enable-linger harn`.
- The unit runs `harn serve` with its default address, `127.0.0.1:7778`. Leave it that way. Logs go to the file the unit names (see `harn service install` output).

`harn rollback` and the in-app update both swap versions and restart the service, so you can keep the box current without ssh-ing in.

## 3. Turn authentication on

Auth settings live in `~/.harn/settings.json` (not in `harn.toml`, since one server serves every project). Create or edit it:

```json
{
  "auth": {
    "mode": "password",
    "requireTotp": true,
    "sessionHours": 168
  }
}
```

`mode` is `off` (the default), `password`, or `proxy` (trust an authenticating proxy; see [remote-access.md](remote-access.md)). Restart the service after editing (`systemctl --user restart harn`).

`harn serve` refuses to bind a non-loopback address while auth is `off` unless you pass `--insecure-no-auth`. That gate only inspects the address harn itself listens on. Behind Caddy, harn listens on `127.0.0.1`, so the gate does not protect you here: **with `mode: off` behind Caddy, the board is public and unauthenticated.** On a VPS, always set `mode: password` before opening the firewall.

## 4. TLS with Caddy

harn's HTTP server (`tiny_http`) has no TLS support, and building rustls plus ACME/Let's Encrypt (certificate storage, renewal, a second dependency tree) into a single-admin tool is not worth it. Use Caddy, which gets and renews certificates automatically.

Install Caddy from your distribution or [caddyserver.com](https://caddyserver.com/docs/install), then `/etc/caddy/Caddyfile`:

```caddyfile
harn.example.com {
	reverse_proxy 127.0.0.1:7778
}
```

`systemctl reload caddy`. Caddy obtains a certificate on first request (ports 80 and 443 must be reachable for the ACME challenge) and redirects HTTP to HTTPS.

Session cookies are `Secure`, so browsers only send them over HTTPS. Caddy's TLS termination satisfies that for the browser; the Caddy-to-harn hop is plain HTTP over loopback, which is fine because it never leaves the machine.

Do not combine this with `mode: proxy` unless you also set `[auth].proxy.trustedProxies` deliberately; for this guide harn handles the login itself.

## 5. First login: the setup-token flow

With `mode: password` and no admin account yet, `harn serve` writes a one-time token to `~/.harn/setup-token` (0600) at startup and prints it to its log once:

```
harn serve: no admin account yet; POST /api/auth/setup with this one-time token: <token>
```

Find it with `cat ~/.harn/setup-token` (or the service log), then create the admin:

```sh
curl -sS https://harn.example.com/api/auth/setup \
  -H 'Content-Type: application/json' \
  -d '{"token":"<token>","username":"admin","password":"<8+ chars>"}'
```

The token is consumed by this call and the file is deleted automatically; you do not need to remove it. A second call returns `409` because an admin already exists. Then open `https://harn.example.com` and log in. Repeated failed logins back off with `429`s.

Do this soon after the firewall opens: until the admin exists, whoever holds the setup token can claim the account, and only the box's own filesystem has it.

## 6. Enable TOTP

`"requireTotp": true` (step 3) blocks login until the admin has a confirmed TOTP factor. With it on, the first login after setup is forced into enrollment: the server returns a secret and an `otpauth://` URI (`POST /api/auth/totp/enroll`), you add it to an authenticator app, and confirm with a current code (`POST /api/auth/totp/confirm`). The confirm response returns **recovery codes exactly once**; store them in a password manager. After that, login is password then a TOTP code.

If you set `requireTotp` after the admin already exists without a factor, login will force the same enrollment.

## 7. API tokens for automation

Scripts and CI should use a bearer token, not the admin password. While logged in (a session cookie plus the `X-CSRF-Token` header the web app sends), create one:

```sh
curl -sS https://harn.example.com/api/auth/tokens \
  -H 'Content-Type: application/json' -H "X-CSRF-Token: $CSRF" -b 'harn_session=…' \
  -d '{"name":"ci"}'
# {"id":"…","name":"ci","token":"<shown once>"}
```

The raw token is returned once; only its hash is stored in `~/.harn/tokens.json`. Use it as `Authorization: Bearer <token>`. A valid bearer token is a full stand-in for a session (no cookie, no CSRF header), so treat it like the admin password. List tokens with `GET /api/auth/tokens` and revoke with `DELETE /api/auth/tokens/<id>`.

## 8. Firewall

Only 80 and 443 (and your ssh port) should be reachable from the internet. Port 80 is needed for Let's Encrypt and the HTTP-to-HTTPS redirect.

```sh
ufw default deny incoming
ufw default allow outgoing
ufw allow OpenSSH
ufw allow 80/tcp
ufw allow 443/tcp
ufw enable
```

`7778` is never opened. harn only listens on loopback, so it would not be reachable anyway; the firewall rule is a second layer in case someone later changes `--addr`. If you ever bind harn to a private interface instead of loopback, restrict it to that network and keep it out of the public zone. Many providers also offer a cloud firewall; apply the same three rules there. Restrict ssh to keys only.

## 9. Agents vs. secrets

`harn serve` spawns agent processes (`claude` and other CLIs, `crates/harn/src/agent.rs`) as the same OS user that owns `~/.harn`. Those agents read untrusted text: repository contents, issues, web pages. A prompt-injected agent with filesystem access could read `~/.harn/auth.json` (admin password hash and TOTP secret), `~/.harn/tokens.json` and `~/.harn/setup-token`, then mint its own session or API token and have full control of the board, including the ability to start more agent runs.

Those files are 0600, which stops other users, not processes running as the same user. Two mitigations:

1. **A separate OS user for agents.** Run `harn serve` and its state as one user and have agent processes run as another, with no read access to the harn home directory (`chmod 700` on `~/.harn`, and the agent user's home and worktrees elsewhere). This is the stronger boundary.
2. **The existing agent sandbox.** `[agent] sandbox = true` runs the agent's shell commands in Claude Code's sandbox (see `crates/harn/src/config.rs`). Check what the sandbox actually confines before relying on it for this purpose: it is primarily a write restriction, and whether it blocks reads of `~/.harn` depends on its configuration. Add `~/.harn` to its read-deny list if it does not already.

This guide only documents the constraint. Neither mitigation is implemented or enforced by harn itself yet; until one is in place, assume an agent that can read your home directory can read these files.

## Running cards in containers

With `[env]` in a project's `harn.toml`, each card's agent and checks run in a docker container (see "Isolated environments" in the [README](../README.md#isolated-environments)). That also answers the section above for most cases: the agent no longer sees `~/.harn`, since only the card's worktree is mounted.

1. **Install Docker Engine** on the server from [docs.docker.com/engine/install](https://docs.docker.com/engine/install/) (it includes the `docker compose` plugin that `[env] services` needs).
2. **Let the harn user use it.** `usermod -aG docker harn`, then log the user out and in (and restart the service: `systemctl --user restart harn`). Membership of the `docker` group is root-equivalent on that machine: anyone who can start containers can mount the host's filesystem. That is acceptable for a box that exists to run harn, but do not share it with users you do not trust.
3. **Check it** as the harn user: `docker version --format '{{.Server.Version}}'` prints a version.
4. **Build or pull the image** named in `[env] image` on this server; harn does not build it.
5. **Disk.** Images, per-card containers, service volumes and the shared `harn-cache-*` volumes all live in `/var/lib/docker`. Give the server at least 40 GB, and put `/var/lib/docker` on a disk with room if you run several cards at once. Card containers and service volumes are removed when a card finishes, lands or is discarded; images and cache volumes stay. Prune now and then: `docker image prune`, and `docker volume rm` on stale `harn-cache-*` volumes. Check use with `docker system df`.

**harn in Docker or on the host?** Prefer the host, as in this guide. Cards start containers through the `docker` CLI and mount the worktree at the same path on the host, so harn needs the host's docker and the worktree paths to mean the same thing to the daemon and to harn. If you run harn itself in the Compose setup of the README, it would have to talk to the host's daemon (by mounting `/var/run/docker.sock`, which hands the harn container root on the host) and every repository path would have to be identical inside the harn container and on the host. That works only with extra care and gives up the isolation you wanted. Run harn on the host with a systemd service, and use containers for the cards.

## 10. Backups

Back up `~/.harn` (or `$HARN_HOME`) regularly. It holds:

| Path | What | Secret? |
|---|---|---|
| `projects.json`, `settings.json` | registered projects, groups, server settings | no |
| `spend.jsonl`, error log | spend history and server errors | no |
| `versions/` | built binaries; rebuildable | no |
| `auth.json` | admin password hash, TOTP secret, recovery code hashes | **yes** |
| `tokens.json` | API token hashes | **yes** |

Boards (cards) and run logs are stored per project, under each registered repository's own `.harn/` directory (the same place `harn serve` reads them from), not in `~/.harn`. Back those repositories up too, or push them; run logs may contain code and prompts.

Treat `auth.json` and `tokens.json` with the same care as SSH keys: encrypt the backup (for example with `restic` or `age`), never put it in a repository, and restrict access to it. If a backup leaks, rotate: delete `auth.json` (this resets the admin and issues a new setup token on next start) and revoke all API tokens.

A simple nightly job:

```sh
restic -r <repo> backup ~/.harn --exclude ~/.harn/versions
```

To restore, stop the service, put the files back with the same 0600 permissions, and start it.

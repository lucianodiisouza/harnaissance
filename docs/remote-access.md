# Remote access for `harn serve`

`harn serve` binds to `127.0.0.1:7778` by default (`crates/harn/src/main.rs`, `Command::Serve`) and opens a plain `tiny_http::Server` with **no login, token, session or TLS** anywhere in `serve.rs::route`/`handle`. Every `/api/*` route — creating, editing, merging or discarding tasks, editing `harn.toml`, reading run logs, the project chat — is open to whoever can reach the socket. That means reaching the board from a phone or another computer is a security decision, not just a networking one: exposing the port (`0.0.0.0`, a tunnel, a VPS with a public IP) hands full read/write control of the board, and the ability to trigger agent runs that execute shell commands and write code, to anyone who can reach it.

This doc evaluates four options, recommends a default, and sketches how harn would make the choice pluggable. No provider is wired in by this card — see [ROADMAP.md](../ROADMAP.md) under "Conversation and mobile".

**Update**: `AuthMode::Proxy` (`crates/harn/src/projects.rs`) now exists for operators who already run `harn serve` behind an authenticating reverse proxy (Tailscale `serve`, Cloudflare Access): it trusts a configurable identity header (`[auth].proxy.header`, e.g. `Tailscale-User-Login`), but only from an IP/CIDR on `[auth].proxy.trustedProxies` — `serve.rs::route` checks this before anything else. For Cloudflare Access specifically, setting `cloudflareTeamDomain` and `cloudflareAudience` also verifies the `Cf-Access-Jwt-Assertion` header's JWT (signature against Cloudflare's published JWKS, audience, expiry) rather than trusting the header's claims unchecked, per Cloudflare's own guidance that the JWT is the real credential. Full per-provider setup instructions (which header name, how to find the team domain and audience) are a separate follow-up; this card only adds the mechanism.

## The common problem: harn has zero auth today

Every option below changes *who can reach the socket*. None of them, except Cloudflare Access, provide a login *inside the HTTP response* that harn's own API would see — Tailscale and ngrok (free plan) make reachability itself the access control, trusting the network layer completely. That means for any option that broadens reachability beyond "my own machine", harn needs **at minimum one of**:

1. A shared secret: a token in `harn.toml` (`[remote] token = "..."`) that `serve.rs::route` checks via a header, rejecting with 401 otherwise, with the web app sending it from `localStorage` after a one-time prompt.
2. Delegating auth entirely to the provider's edge (Cloudflare Access, Tailscale's identity-aware ACLs) and trusting that no request reaches `route()` unauthenticated.

Today's code has neither, so **any exposure beyond `localhost` is a regression until one of these lands.** This is called out again in the recommendation below.

## Comparison

### Tailscale (+ Serve/Funnel)

- **Who can reach it**: `tailscale serve` exposes the board only to devices on your own tailnet (your phone, your laptop, nothing else) — tightest scope of the four. `tailscale funnel` punches a hole to the public internet with a stable `*.ts.net` HTTPS URL; anyone with that link reaches the board (same exposure as a public server, so Funnel is not what you want for a board with no auth).
- **Auth provided**: Tailscale's own device identity (an account login — Google/GitHub/Microsoft/SAML — is required to join the tailnet) authenticates the *device*, not the HTTP request. With `serve` (tailnet-only), reaching the socket already implies the person authenticated into the tailnet, which is a reasonable proxy for "this is my device" — harn itself still adds nothing. With `funnel`, Tailscale provides no additional gate; harn's own auth is required.
- **Cost**: the Personal plan is free for up to 6 users with unlimited devices (the former 100-device cap was removed in 2026); paid tiers (Standard $8/user/mo, Premium $18/user/mo) only matter for teams/ACL features harn doesn't need. **Free tier is sufficient for a solo user or a small team.**
- **Latency**: when a direct (peer-to-peer) WireGuard path is established, overhead is negligible — benchmarks show ~0.8ms added RTT, and ~935 Mbps throughput between direct peers. When NAT traversal fails and traffic falls back to Tailscale's DERP relay, added latency jumps to roughly 18–110ms depending on relay load and geographic distance to the nearest DERP server (worst case: a relay several hops away turning a 15ms hop into 125ms+). For a board polling every few seconds (`usePoll` in `web/src/api.ts`) this is unnoticeable either way; for the live agent feed, DERP fallback would be the only scenario that feels less "live", and even that is sub-150ms, well under human-perceptible lag for a text feed.
- **Setup effort on a new machine**: one install (`brew install tailscale` / curl script), one `tailscale up` (opens a browser to log in), then `tailscale serve https / 7778` (or `tailscale funnel 7778` for public). Minutes, no code changes, no config file needed for the tunnel itself.

### Cloudflare Tunnel + Access

- **Who can reach it**: a Tunnel alone exposes a public hostname to anyone (same risk class as a plain port-forward, minus the open port). Layering **Cloudflare Access** in front restricts it to an allow-list of emails/identities authenticated through an identity provider (Google, GitHub, one-time email PIN, etc.) — this is the only option of the four that puts a real login *in front of* the HTTP request, not just the network path.
- **Auth provided**: Access issues its own session (a signed JWT cookie after SSO login) checked at Cloudflare's edge before the request ever reaches `harn serve`. This is real, request-level authentication — closer to what harn would otherwise have to build itself. Note it is bolted on *in front of* the app; `serve.rs` still sees no identity information unless it also validates the `Cf-Access-Jwt-Assertion` header, which is extra (if optional) work.
- **Cost**: the tunnel itself (`cloudflared`) is completely free, unmetered bandwidth, no cap on tunnel count. Cloudflare Zero Trust (which Access is part of) is free for up to 50 users; beyond that it's $7/user/month (pay-as-you-go) — far beyond anything a solo developer or small team needs. **Free tier covers this use case entirely.**
- **Latency**: highly dependent on geography because traffic always routes through Cloudflare's edge (never fully peer-to-peer like Tailscale's best case). Typical same-region overhead is 2–8ms (Cloudflare has PoPs in most major cities), but real-world reports range widely: ~50–100ms average RTT over a tunnel in one WebSocket benchmark, and as much as 250–260ms in bad-routing cases (traffic sent to a distant PoP instead of the nearest one — several Cloudflare community threads report exactly this misrouting). **Floor is near-Tailscale, ceiling is materially worse** if your ISP's routing to Cloudflare is suboptimal; worth a quick latency check before committing for a board that streams live feed lines.
- **Setup effort on a new machine**: install `cloudflared`, authenticate to a Cloudflare account/zone (you need a domain on Cloudflare — this is the one option that effectively requires owning a domain), create a tunnel + DNS record, then configure Access policies in the dashboard. More moving parts than Tailscale: a domain, a dashboard configuration step, and the Access policy setup. Documented as "12 steps, ~45 minutes" in third-party walkthroughs. Scriptable after the first setup, but the first time is meaningfully heavier than `tailscale up`.

### ngrok

- **Who can reach it**: anyone with the generated URL — ngrok's whole model is "give out a link", there's no concept of restricting to a device set the way Tailscale does, short of paid IP-allowlisting features.
- **Auth provided**: none by default (anyone with the link gets through, after clicking past an interstitial warning page on the free plan). Paid plans add OAuth/SSO gating in front of the tunnel (similar idea to Cloudflare Access) but that's a paid feature, not free-tier.
- **Cost**: free plan is $0 but thin — 1GB/month data transfer, 20,000 HTTP requests/month, 3 concurrent endpoints, one auto-assigned (non-customizable) dev domain that changes on restart unless you pay. A stable custom domain requires a paid plan ($8+/month "Personal" tier gets 2 custom domains; pay-as-you-go custom domains are billed per-hour, ~$0.01/hr ≈ $7/month continuous). **The free tier's rotating URL is a real problem for a board you want to bookmark on your phone** — every tunnel restart means a new link.
- **Latency**: one benchmark measured ~243ms round-trip on the free plan, about 48ms slower than Cloudflare Tunnel in the same test, putting it clearly behind Tailscale's direct-path case and roughly on par with or worse than Cloudflare's worse-case numbers. Free-plan request caps (20k/month) are also a real constraint for a board that polls every few seconds — a few devices polling continuously could burn through the monthly quota in days, not weeks.
- **Setup effort on a new machine**: install the `ngrok` binary, `ngrok config add-authtoken ...` (one-time account sign-up), then `ngrok http 7778`. Comparable simplicity to Tailscale for the happy path, but the account step and request quota make it a worse fit for an always-polling board.

### VPS mode (harn runs on a rented server, not your laptop)

> Step-by-step setup (Caddy TLS, auth, firewall, backups) is in [deploying-vps.md](deploying-vps.md).

This is a different shape of solution: instead of tunneling into a machine that sleeps when you close the lid, you run `harn serve` continuously on a small rented box with a public IP, and reach it directly (ideally behind a reverse proxy with TLS + its own auth) rather than through a tunnel to your own machine at all.

- **Who can reach it**: whatever you put in front of the public IP. Bare `harn serve` bound to `0.0.0.0` with no proxy = anyone on the internet (do not do this, given zero auth today). With a reverse proxy (Caddy/nginx) doing TLS + HTTP basic auth, or Cloudflare Access fronting the VPS's public hostname, this becomes as scoped as you make it — most flexible of the four, because you own the whole stack.
- **Auth provided**: none inherently — it's a general-purpose server, so *you* own the entire auth story (a reverse proxy with basic auth, or layering Cloudflare Access/Tailscale on top of the VPS itself, which many homelabbers do: run `tailscale serve` *on the VPS*, combining this with the Tailscale option above).
- **Cost**: Hetzner's CX22 (2 vCPU, 4GB RAM, 40GB NVMe) runs about €3.79/mo (~$3.29); DigitalOcean's cheapest comparable droplet is $6/mo, with better-documented tooling but roughly 2-3x the price for equivalent specs. Either is cheap in absolute terms but is the only option on this list with a recurring bill with no free tier — $3-6/month forever, plus you're now responsible for OS patching, disk space for run logs, and the box being up.
- **Latency**: this isn't really comparable to the other three, because there's no tunnel — it's a direct HTTPS connection to wherever you rent the box (pick a region close to you and it's a normal low-latency web request, typically single-digit to low-double-digit ms within the same continent). The tradeoff is architectural, not latency: the board/worker now runs independent of your laptop being open, which changes other things (agents run against the VPS's clone of your repos, not your laptop's working tree, unless you push changes back and forth).
- **Setup effort on a new machine**: this is the heaviest option — provision a VPS, install Rust/the harn binary, clone the repo(s) it manages, set up a reverse proxy + TLS (Let's Encrypt via Caddy is close to one config file) + some auth in front, and keep it updated. Not "a new machine" in the same sense as the other three (which assume you still run harn on your own laptop) — it's a standing service you maintain. `harn`'s own `update` module (`crates/harn/src/update.rs`) already supports self-updating a running server, which is exactly the kind of feature this mode needs and the others don't.

## Scorecard

| | Who can reach it | Auth today | Cost | Added latency | Setup effort |
|---|---|---|---|---|---|
| **Tailscale (serve)** | Just your tailnet devices | Device login via tailnet join; no app-level auth | Free (≤6 users) | ~1ms direct / 20-110ms DERP fallback | One install + `tailscale up` + `tailscale serve`; minutes |
| **Tailscale (funnel)** | Anyone with the link | None beyond the link | Free | Same as above | One more command than `serve` |
| **Cloudflare Tunnel + Access** | Allow-listed identities via SSO | Real request-level login (Access) | Free (≤50 users) | ~2-8ms best case, 50-260ms seen in the wild (routing-dependent) | Needs a domain on Cloudflare; dashboard config; ~30-45 min first time |
| **ngrok** | Anyone with the link (rotates on free plan) | None on free plan | Free but thin (1GB/mo, 20k req/mo, rotating URL) | ~243ms measured, worse than the others | Install + account + one command; quota risk for a polling board |
| **VPS mode** | Whatever you put in front (your choice) | None inherent — you build the whole stack | $3-6/mo forever, no free tier | Direct connection, region-dependent, not tunnel overhead | Heaviest: provision, install, proxy, TLS, ongoing maintenance |

## Recommendation

**Default: Tailscale**, used in `serve` mode (tailnet-only), not `funnel`.

- It's the only option that is free, has genuinely negligible latency in the common case, needs a single command, and scopes access to "my own devices" without harn writing any auth code — joining the tailnet *is* the login.
- It fits harn's actual use case (the board's audience is one person checking their phone), not "share this with the public" (which is what Cloudflare Access and VPS mode are built for).
- Reaching for `tailscale funnel` or a bare public port defeats the purpose; don't recommend it as a default.

**Split for an always-on VPS**: if/when ROADMAP's "run as a service" item lands and `harn serve` runs continuously on a rented box rather than a laptop, run **Tailscale on the VPS too** (`tailscale serve` from the box) rather than switching providers — it's the same setup, same tightly-scoped access, and avoids the VPS needing its own public-facing auth story. Reach for **Cloudflare Access** only if the goal shifts to "a few other people (not just me) need web-based SSO login without installing a client" — that's the one scenario where Cloudflare's edge-level login earns its extra setup cost over Tailscale's device-based model.

**ngrok is not recommended** as a default for this project: the rotating free-plan URL is actively bad for a board people bookmark, the request quota is a real risk given the board's few-second polling interval, and its measured latency was the worst of the three tunnel options tested.

**Blocker to flag explicitly**: regardless of provider, **harn has no request-level authentication today**, and Tailscale's `serve` mode is the only option here where that gap is covered by the network layer itself (reaching the socket already implies tailnet membership). Every other option — `funnel`, ngrok, Cloudflare Tunnel without Access, and VPS mode without a proxy — exposes every `/api/*` route (including editing `harn.toml` and merging tasks) to anyone who can reach the URL, with zero login. **Do not wire up any option beyond Tailscale `serve` without first adding at least a shared-token check in `serve.rs::route`.** This is the single most important finding of this research.

## Shape of "pluggable"

Sketch only — not implemented by this card.

- **Config surface**: a `[remote]` table in `harn.toml`, mirroring the existing `[autopilot]` pattern:
  ```toml
  [remote]
  provider = "tailscale"   # "tailscale" | "cloudflare" | "ngrok" | "none" (default)
  mode = "serve"           # "serve" | "funnel", provider-specific; ignored where N/A
  ```
  This sits at the project level like the rest of `harn.toml`, since remote access is really a `harn serve`-level (all-projects) concern — it may actually belong in `~/.harn/settings.json` (`projects::Settings`) instead, alongside `max_parallel`/`daily_budget_usd`, since one `harn serve` process serves every project from one socket. Worth deciding before implementation, not assumed here.
- **What harn does with it**: harn does **not** vendor each provider's SDK. On `harn serve` startup, if `[remote].provider` is set to something other than `"none"`, harn shells out to the already-installed CLI (`tailscale serve https / <port>`, `cloudflared tunnel run <name>`) as a child process it supervises (same pattern as `agent.rs` shelling out to `claude`), and prints the resulting URL plus a reachability note to the terminal. If the CLI isn't installed, harn prints the one-line install instruction and exits (or starts anyway, bound to localhost, with a warning) rather than trying to install it itself.
  - `ngrok`/`cloudflared`/`tailscale` all expose a local JSON/HTTP control API in addition to their CLIs; a future version could poll that instead of parsing CLI stdout, but starting with "shell out and print the URL" keeps this additive and avoids a new dependency per provider.
- **What harn does NOT do**: provision accounts, manage DNS, or implement a provider's auth flow. The one thing harn **must** do before this feature matters in practice is add the shared-token check described above — that's the actual prerequisite work, independent of which provider's CLI gets shelled out to.
- **CLI surface**: `--remote <provider>` as a `harn serve` flag could override `harn.toml` for a one-off run, matching the existing `--base`/--agent` override pattern in `main.rs`, but the `[remote]`/`[settings]` config entry should be the source of truth since this is meant to be "set once per machine," not typed every launch.

## Sources

- [Tailscale Pricing 2026: Free, Standard and Premium Plans](https://cyberpresso.com/blog/tailscale-pricing)
- [Is Tailscale free? Personal plan limits and the 14 day trial](https://tailscale-app.bitbucket.io/free-plan.html)
- [Cloudflare Tunnel Is Now Fully Free — What Zero-Open-Ports Ingress Means](https://bex.co/blog/2026/07/28/cloudflare-tunnel-free-zero-open-ports-ingress)
- [Cloudflare Tunnel free tier & limits — SaaS Puppy](https://saaspuppy.com/tools/cloudflare-tunnel)
- [Pricing and Limits - ngrok documentation](https://ngrok.com/docs/pricing-limits)
- [ngrok free plan limits 2026 — webhooks.sh](https://webhooks.sh/guides/ngrok-free-plan-limits)
- [Cheapest Cloud VPS in 2026: Hetzner vs DigitalOcean vs Vultr vs Linode](https://cloudmart.dev/blog/cheapest-vps-2026)
- [Connection types · Tailscale Docs](https://tailscale.com/kb/1257/connection-types)
- [Why Tailscale is slow: relay vs direct · SSD Nodes](https://www.ssdnodes.com/learn/tailscale-slow-direct-vs-relayed)
- [Cloudflare Tunnel added ~260ms vs direct connection — Cloudflare Community](https://community.cloudflare.com/t/cloudflare-tunnel-added-260ms-vs-direct-connection-even-with-argo-routing/477208)
- [Cloudflare Tunnels - WebSocket latency using Rust server and client](https://dmelo.eu/blog/cloudflare_tunnels_test_websockets/)
- [ngrok vs Cloudflare Tunnel Speed: 100 MB Download Test (2026) — LocalCan](https://www.localcan.com/blog/ngrok-vs-cloudflare-tunnel-vs-localcan-speed-test-2025)
- [Reintroducing Serve and Funnel: even simpler sharing with your tailnet (or the world!)](https://tailscale.com/blog/reintroducing-serve-funnel)
- [Cloudflare Tunnel Setup: 0 Open Ports, 12 Steps [2026]](https://tech-insider.org/ie/cloudflare-tunnel-setup-2026/)

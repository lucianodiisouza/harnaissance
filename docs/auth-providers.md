# Login providers for `harn serve`

Setup for each way of signing in. Background on why you need one is in [remote-access.md](remote-access.md); running on a VPS is in [deploying-vps.md](deploying-vps.md).

## Where the settings live

Auth is **server** configuration, not per-project: it goes in `settings.json` under harn's home (`$HARN_HOME`, default `~/.harn/`), in an `auth` object with camelCase keys, not in a repository's `harn.toml`. Secrets (client secrets, client ids) never go in that file: each provider reads them from an environment variable or a `0600` file. Restart `harn serve` after editing.

`auth.mode` picks the login method:

| `mode` | Who logs in | Login page |
|---|---|---|
| `off` (default) | nobody; loopback only | none |
| `password` | the admin account, optionally plus GitHub | password, and GitHub if configured |
| `oidc` | people your OIDC provider vouches for, plus the admin password as break-glass | password and "Sign in with SSO" |
| `proxy` | whoever your authenticating proxy lets through | none: the proxy has already authenticated the request |

The login page asks `GET /api/auth/providers` (public, returns only booleans: `mode`, `password`, `github`, `oidc`) and shows a button only for a provider that is configured, so there are no dead buttons.

## Password (always available)

```json
{ "auth": { "mode": "password", "requireTotp": false, "sessionHours": 168 } }
```

On first start with no admin, harn prints a one-time setup token; `POST /api/auth/setup` with `{token, username, password}` (8+ characters) creates the account. Set `requireTotp: true` to block login until an authenticator is enrolled. API clients can use bearer tokens (`/api/auth/tokens`).

## GitHub

Mode must be `password`; GitHub is added on top of it.

1. On GitHub: Settings → Developer settings → OAuth Apps → New. Homepage: your server's URL. Callback URL: `<baseUrl>/api/auth/github/callback`.
2. Give harn the credentials, either as environment variables `HARN_GITHUB_CLIENT_ID` and `HARN_GITHUB_CLIENT_SECRET`, or as files `github_client_id` and `github_client_secret` in harn's home (`chmod 600`).
3. Settings:

```json
{
  "auth": {
    "mode": "password",
    "github": {
      "baseUrl": "https://harn.example.com",
      "allowedUsers": ["alice"],
      "allowedOrg": "my-org",
      "allowedTeam": "maintainers"
    }
  }
}
```

`baseUrl` is required (the button is hidden without it, or without both credentials). `allowedUsers` are let in regardless of org; otherwise the user must be in `allowedOrg`, and in `allowedTeam` (a team slug) too if set.

## Google (generic OIDC)

1. Google Cloud console → APIs & Services → Credentials → OAuth client ID (Web application). Authorized redirect URI: `https://harn.example.com/api/auth/oidc/callback`.
2. Put the client secret in an environment variable (e.g. `HARN_OIDC_SECRET`) or a `0600` file.
3. Settings:

```json
{
  "auth": {
    "mode": "oidc",
    "oidc": {
      "issuer": "https://accounts.google.com",
      "clientId": "1234.apps.googleusercontent.com",
      "clientSecretEnv": "HARN_OIDC_SECRET",
      "redirectUrl": "https://harn.example.com/api/auth/oidc/callback",
      "allowedEmails": ["alice@gmail.com"],
      "allowedDomains": ["example.com"]
    }
  }
}
```

Use `"clientSecretFile": "/etc/harn/oidc-secret"` instead of `clientSecretEnv` for a file (it must not be readable by group or others). An email must match `allowedEmails` or `allowedDomains`; with both empty, nobody gets in.

## Authentik (generic OIDC)

1. In Authentik create an OAuth2/OpenID Provider (confidential) with redirect URI `https://harn.example.com/api/auth/oidc/callback` and an Application using it.
2. Same settings as Google, with `issuer` set to the provider's issuer URL: `https://authentik.example.com/application/o/<application-slug>/` (the page that serves `.well-known/openid-configuration` under it), plus its client id and secret. Make sure the `email` scope is released.

Keycloak and other OIDC providers work the same way.

## Tailscale (proxy mode)

Run `tailscale serve --bg 7778` so Tailscale proxies to `harn serve` on loopback; it adds `Tailscale-User-Login` to requests it forwards.

```json
{
  "auth": {
    "mode": "proxy",
    "proxy": {
      "header": "Tailscale-User-Login",
      "trustedProxies": ["127.0.0.1"]
    }
  }
}
```

`trustedProxies` lists the IPs or CIDRs allowed to set the header (here the local `tailscaled`). A request from any other address, or with the header missing, is a 401. Do not use `tailscale funnel` with this: it makes the board public. No environment variable or file is needed.

## Cloudflare Access (proxy mode + JWT)

1. Create a Cloudflare Tunnel to `http://localhost:7778` and an Access application in front of its hostname, with a policy for the identities you allow.
2. From the Access application's overview page copy the **Application Audience (AUD) tag**. Your team domain is `<team>.cloudflareaccess.com` (Zero Trust → Settings).
3. Settings:

```json
{
  "auth": {
    "mode": "proxy",
    "proxy": {
      "trustedProxies": ["127.0.0.1"],
      "cloudflareTeamDomain": "myteam.cloudflareaccess.com",
      "cloudflareAudience": "<AUD tag>"
    }
  }
}
```

With both `cloudflareTeamDomain` and `cloudflareAudience` set, harn verifies the `Cf-Access-Jwt-Assertion` header (signature against Cloudflare's published keys, audience, expiry) instead of trusting a plain header. `cloudflared` connects from loopback, hence `127.0.0.1` as the trusted proxy. No secret is needed.

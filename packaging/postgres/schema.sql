-- harn VPS mode: the cross-project registry (projects, settings, spend) in
-- Postgres, selected by setting DATABASE_URL. Per-project task/chat storage
-- (harn.toml, .harn/board/, .harn/chat/) stays on the filesystem next to
-- each repository; this schema only replaces what a local `harn serve`
-- keeps in ~/.harn/{projects,settings}.json and spend.jsonl.
--
-- Apply by hand with:
--   psql "$DATABASE_URL" -f packaging/postgres/schema.sql
--
-- harn also runs these same statements itself on every connection
-- (CREATE TABLE IF NOT EXISTS), so applying this file first is optional,
-- not required, before pointing harn at a fresh database.

-- A product that spans several separate git repos (not a monorepo):
-- a name, an optional non-git parent folder, and the shared context files
-- (JSON array of file names) agents working on member projects should read.
CREATE TABLE IF NOT EXISTS groups (
    id            TEXT PRIMARY KEY,
    name          TEXT NOT NULL,
    root          TEXT,
    context_files TEXT NOT NULL DEFAULT '[]'
);

CREATE TABLE IF NOT EXISTS projects (
    id       TEXT PRIMARY KEY,
    name     TEXT NOT NULL,
    path     TEXT NOT NULL,
    group_id TEXT REFERENCES groups (id) ON DELETE SET NULL
);

-- A project registered before groups existed has no group_id column yet.
ALTER TABLE projects ADD COLUMN IF NOT EXISTS group_id TEXT REFERENCES groups (id) ON DELETE SET NULL;

-- A single row (id = 1): server-wide settings, same shape as settings.json.
CREATE TABLE IF NOT EXISTS settings (
    id                   SMALLINT PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    max_parallel         INTEGER NOT NULL DEFAULT 2,
    daily_budget_usd     DOUBLE PRECISION NOT NULL DEFAULT 0,
    auth_mode            TEXT NOT NULL DEFAULT 'off',
    require_totp         BOOLEAN NOT NULL DEFAULT FALSE,
    session_hours        BIGINT NOT NULL DEFAULT 168,
    -- `ProxySettings` (header, trusted_proxies, Cloudflare team domain and
    -- audience), serialized as JSON; only meaningful when auth_mode='proxy'.
    proxy_settings       TEXT NOT NULL DEFAULT '{}',
    -- `OidcSettings` (issuer, client id, secret env/file, allowlists), as
    -- JSON; only meaningful when auth_mode='oidc'.
    oidc_settings        TEXT NOT NULL DEFAULT '{}',
    github_allowed_users TEXT[] NOT NULL DEFAULT '{}',
    github_allowed_org   TEXT NOT NULL DEFAULT '',
    github_allowed_team  TEXT NOT NULL DEFAULT '',
    github_base_url      TEXT NOT NULL DEFAULT ''
);

-- `CREATE TABLE IF NOT EXISTS` above is a no-op on a `settings` table that
-- already exists, so columns added later need their own migration.
ALTER TABLE settings ADD COLUMN IF NOT EXISTS proxy_settings TEXT NOT NULL DEFAULT '{}';
ALTER TABLE settings ADD COLUMN IF NOT EXISTS oidc_settings TEXT NOT NULL DEFAULT '{}';
ALTER TABLE settings ADD COLUMN IF NOT EXISTS notifications_enabled BOOLEAN NOT NULL DEFAULT TRUE;

-- The daily digest push: whether it is on, and the local hour (0-23) it goes out.
ALTER TABLE settings ADD COLUMN IF NOT EXISTS digest_enabled BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE settings ADD COLUMN IF NOT EXISTS digest_hour SMALLINT NOT NULL DEFAULT 8;
ALTER TABLE settings ADD COLUMN IF NOT EXISTS github_allowed_users TEXT[] NOT NULL DEFAULT '{}';
ALTER TABLE settings ADD COLUMN IF NOT EXISTS github_allowed_org TEXT NOT NULL DEFAULT '';
ALTER TABLE settings ADD COLUMN IF NOT EXISTS github_allowed_team TEXT NOT NULL DEFAULT '';
ALTER TABLE settings ADD COLUMN IF NOT EXISTS github_base_url TEXT NOT NULL DEFAULT '';

CREATE TABLE IF NOT EXISTS spend (
    id      BIGSERIAL PRIMARY KEY,
    ts      BIGINT NOT NULL,
    project TEXT NOT NULL,
    what    TEXT NOT NULL,
    usd     DOUBLE PRECISION NOT NULL
);

CREATE INDEX IF NOT EXISTS spend_ts_idx ON spend (ts);

-- Server-wide API keys for AI providers (openrouter, anthropic, openai,
-- google). `set_at` is milliseconds since the epoch.
CREATE TABLE IF NOT EXISTS provider_keys (
    id     TEXT PRIMARY KEY,
    key    TEXT NOT NULL,
    set_at BIGINT NOT NULL
);

-- Per-project environment secrets (staging, production, ...). Values are only
-- read for the deploy and verify commands; listings carry names and set_at.
CREATE TABLE IF NOT EXISTS project_secrets (
    project_id TEXT NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    env        TEXT NOT NULL,
    name       TEXT NOT NULL,
    value      TEXT NOT NULL,
    set_at     BIGINT NOT NULL,
    PRIMARY KEY (project_id, env, name)
);

-- Free disk (GB) the projects' disk must keep before a card starts; 0 turns it off.
ALTER TABLE settings ADD COLUMN IF NOT EXISTS min_free_gb DOUBLE PRECISION NOT NULL DEFAULT 10;

-- Whether card runs must be isolated ('required') or may fall back to the host ('best-effort').
ALTER TABLE settings ADD COLUMN IF NOT EXISTS isolation TEXT NOT NULL DEFAULT 'best-effort';

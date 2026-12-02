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

-- A folder holding several repos registered as one product ("Add as
-- group"); a project's group_id points back here.
CREATE TABLE IF NOT EXISTS groups (
    id   TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    root TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS projects (
    id       TEXT PRIMARY KEY,
    name     TEXT NOT NULL,
    path     TEXT NOT NULL,
    group_id TEXT REFERENCES groups(id)
);

-- `CREATE TABLE IF NOT EXISTS` above is a no-op on a `projects` table that
-- already exists (every VPS-mode deployment from before groups), so the
-- column needs its own migration too.
ALTER TABLE projects ADD COLUMN IF NOT EXISTS group_id TEXT REFERENCES groups(id);

-- A single row (id = 1): server-wide settings, same shape as settings.json.
CREATE TABLE IF NOT EXISTS settings (
    id               SMALLINT PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    max_parallel     INTEGER NOT NULL DEFAULT 2,
    daily_budget_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    auth_mode        TEXT NOT NULL DEFAULT 'off',
    require_totp     BOOLEAN NOT NULL DEFAULT FALSE,
    session_hours    BIGINT NOT NULL DEFAULT 168,
    -- `ProxySettings` (header, trusted_proxies, Cloudflare team domain and
    -- audience), serialized as JSON; only meaningful when auth_mode='proxy'.
    proxy_settings   TEXT NOT NULL DEFAULT '{}'
);

-- `CREATE TABLE IF NOT EXISTS` above is a no-op on a `settings` table that
-- already exists (every VPS-mode deployment from before this column was
-- added), so the column needs its own migration too.
ALTER TABLE settings ADD COLUMN IF NOT EXISTS proxy_settings TEXT NOT NULL DEFAULT '{}';

CREATE TABLE IF NOT EXISTS spend (
    id      BIGSERIAL PRIMARY KEY,
    ts      BIGINT NOT NULL,
    project TEXT NOT NULL,
    what    TEXT NOT NULL,
    usd     DOUBLE PRECISION NOT NULL
);

CREATE INDEX IF NOT EXISTS spend_ts_idx ON spend (ts);

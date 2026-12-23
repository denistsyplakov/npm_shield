CREATE TABLE settings (
    id INTEGER PRIMARY KEY NOT NULL CHECK (id = 1),
    min_age_days INTEGER NOT NULL DEFAULT 14,
    cache_limit_gb INTEGER NOT NULL DEFAULT 200,
    downloads_filter_enabled INTEGER NOT NULL DEFAULT 0,
    min_downloads INTEGER NOT NULL DEFAULT 100
);
INSERT INTO settings (id) VALUES (1);

CREATE TABLE approvals (
    package TEXT NOT NULL,
    version TEXT NOT NULL,
    published_at INTEGER,
    approved_at INTEGER NOT NULL,
    PRIMARY KEY (package, version)
);

CREATE TABLE audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    at INTEGER NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('approve', 'revoke')),
    package TEXT NOT NULL,
    version TEXT NOT NULL,
    username TEXT NOT NULL
);

CREATE TABLE hidden_versions (
    package TEXT NOT NULL,
    version TEXT NOT NULL,
    published_at INTEGER,
    last_requested_at INTEGER NOT NULL,
    PRIMARY KEY (package, version)
);
CREATE INDEX hidden_versions_last_requested_at ON hidden_versions (last_requested_at);

CREATE TABLE download_counts (
    package TEXT PRIMARY KEY NOT NULL,
    count INTEGER NOT NULL,
    fetched_at INTEGER NOT NULL
);

CREATE TABLE cache_entries (
    kind TEXT NOT NULL CHECK (kind IN ('packument', 'tarball')),
    key TEXT NOT NULL,
    file TEXT NOT NULL,
    size INTEGER NOT NULL,
    last_access_at INTEGER NOT NULL,
    etag TEXT,
    validated_at INTEGER,
    PRIMARY KEY (kind, key)
);
CREATE INDEX cache_entries_last_access_at ON cache_entries (last_access_at);

CREATE TABLE stats_daily (
    day TEXT PRIMARY KEY NOT NULL,
    served_count INTEGER NOT NULL DEFAULT 0,
    served_bytes INTEGER NOT NULL DEFAULT 0,
    cache_hit_count INTEGER NOT NULL DEFAULT 0,
    fetched_count INTEGER NOT NULL DEFAULT 0,
    fetched_bytes INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE stats_blocked_daily (
    day TEXT NOT NULL,
    package TEXT NOT NULL,
    count INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (day, package)
);

CREATE TABLE stats_hidden (
    package TEXT NOT NULL,
    version TEXT NOT NULL,
    last_day TEXT NOT NULL,
    PRIMARY KEY (package, version)
);
CREATE INDEX stats_hidden_last_day ON stats_hidden (last_day);

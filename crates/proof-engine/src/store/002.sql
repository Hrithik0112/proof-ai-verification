CREATE TABLE planner_approvals (
    kind TEXT NOT NULL CHECK (kind IN ('requirements', 'plan')),
    digest TEXT NOT NULL,
    fetch_dependencies INTEGER NOT NULL CHECK (fetch_dependencies IN (0, 1)),
    approved_at_ms INTEGER NOT NULL,
    PRIMARY KEY (kind, digest, fetch_dependencies)
) STRICT;

PRAGMA user_version = 2;

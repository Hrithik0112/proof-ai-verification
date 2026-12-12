CREATE TABLE projects (
    id INTEGER PRIMARY KEY,
    identity TEXT NOT NULL UNIQUE
) STRICT;

CREATE TABLE tasks (
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES projects(id),
    kind TEXT NOT NULL,
    plan_sha256 TEXT NOT NULL,
    UNIQUE (project_id, kind, plan_sha256)
) STRICT;

CREATE TABLE requirements (
    id INTEGER PRIMARY KEY,
    task_id INTEGER NOT NULL REFERENCES tasks(id),
    position INTEGER NOT NULL,
    check_key TEXT NOT NULL,
    required INTEGER NOT NULL CHECK (required IN (0, 1)),
    UNIQUE (task_id, position)
) STRICT;

CREATE TABLE runs (
    id INTEGER PRIMARY KEY,
    task_id INTEGER NOT NULL REFERENCES tasks(id),
    rerun_of INTEGER REFERENCES runs(id),
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER,
    verdict TEXT NOT NULL DEFAULT 'inconclusive',
    exit_code INTEGER,
    plan_json TEXT,
    replayable INTEGER NOT NULL DEFAULT 0,
    runtime_identity TEXT NOT NULL,
    source_sha256 TEXT,
    metadata_json TEXT NOT NULL,
    report_json TEXT,
    evidence_count INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE checks (
    id INTEGER PRIMARY KEY,
    run_id INTEGER NOT NULL REFERENCES runs(id),
    requirement_id INTEGER REFERENCES requirements(id),
    position INTEGER NOT NULL,
    check_key TEXT NOT NULL,
    required INTEGER NOT NULL CHECK (required IN (0, 1)),
    verdict TEXT NOT NULL,
    result_json TEXT NOT NULL,
    UNIQUE (run_id, position)
) STRICT;

CREATE TABLE evidence (
    id INTEGER PRIMARY KEY,
    run_id INTEGER NOT NULL REFERENCES runs(id),
    check_id INTEGER REFERENCES checks(id),
    kind TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    bytes INTEGER NOT NULL CHECK (bytes >= 0)
) STRICT;

CREATE INDEX evidence_by_run ON evidence(run_id, id);

CREATE TABLE events (
    run_id INTEGER NOT NULL REFERENCES runs(id),
    sequence INTEGER NOT NULL,
    recorded_at_ms INTEGER NOT NULL,
    event_json TEXT NOT NULL,
    PRIMARY KEY (run_id, sequence)
) STRICT;

PRAGMA user_version = 1;

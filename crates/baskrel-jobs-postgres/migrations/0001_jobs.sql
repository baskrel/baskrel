CREATE SCHEMA baskrel_jobs;

-- Monotonic across schedule delete/recreate so retained `runs` rows never collide on lease_token.
CREATE SEQUENCE baskrel_jobs.lease_token_seq AS bigint START WITH 1 MINVALUE 1;

CREATE TABLE baskrel_jobs.schedules (
    schedule_id bigserial NOT NULL UNIQUE,
    store bigint NOT NULL CHECK (store > 0),
    job_key text COLLATE "C" NOT NULL CHECK (
        octet_length(job_key) BETWEEN 1 AND 128
        AND job_key ~ '^[a-z0-9][a-z0-9._:-]*$'
    ),
    handler_key text COLLATE "C" NOT NULL CHECK (
        octet_length(handler_key) BETWEEN 1 AND 80
        AND handler_key ~ '^[a-z0-9][a-z0-9._-]*$'
    ),
    target_key text COLLATE "C" NULL CHECK (
        target_key IS NULL
        OR (
            octet_length(target_key) BETWEEN 1 AND 128
            AND target_key ~ '^[A-Za-z0-9._:-]+$'
        )
    ),
    schedule_kind text NOT NULL CHECK (schedule_kind IN ('interval', 'daily', 'weekly', 'once')),
    every_ms bigint NULL CHECK (every_ms IS NULL OR every_ms BETWEEN 1000 AND 31536000000),
    weekday smallint NULL CHECK (weekday IS NULL OR weekday BETWEEN 1 AND 7),
    hour smallint NULL CHECK (hour IS NULL OR hour BETWEEN 0 AND 23),
    minute smallint NULL CHECK (minute IS NULL OR minute BETWEEN 0 AND 59),
    zone text NULL CHECK (
        zone IS NULL
        OR (octet_length(zone) BETWEEN 1 AND 128 AND btrim(zone) = zone AND zone !~ '[[:space:][:cntrl:]]')
    ),
    once_at_ms bigint NULL CHECK (once_at_ms IS NULL OR once_at_ms >= 0),
    max_attempts integer NOT NULL CHECK (max_attempts BETWEEN 1 AND 100),
    base_delay_ms bigint NOT NULL CHECK (base_delay_ms >= 1000),
    max_delay_ms bigint NOT NULL CHECK (max_delay_ms >= base_delay_ms AND max_delay_ms <= 86400000),
    lease_duration_ms bigint NOT NULL CHECK (lease_duration_ms BETWEEN 1000 AND 86400000),
    status text NOT NULL CHECK (status IN ('active', 'paused', 'dead_letter', 'completed')),
    next_run_at_ms bigint NULL CHECK (next_run_at_ms IS NULL OR next_run_at_ms >= 0),
    consecutive_failures integer NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
    lease_token bigint NOT NULL DEFAULT 0 CHECK (lease_token >= 0),
    lease_worker_id text NULL CHECK (
        lease_worker_id IS NULL
        OR (octet_length(lease_worker_id) BETWEEN 1 AND 128 AND btrim(lease_worker_id) = lease_worker_id AND lease_worker_id !~ '[[:cntrl:]]')
    ),
    lease_expires_at_ms bigint NULL CHECK (lease_expires_at_ms IS NULL OR lease_expires_at_ms >= 0),
    last_run_id bigint NULL CHECK (last_run_id IS NULL OR last_run_id > 0),
    last_run_status text NULL CHECK (
        last_run_status IS NULL
        OR last_run_status IN ('running', 'succeeded', 'attention_needed', 'failed', 'lease_expired')
    ),
    last_run_at_ms bigint NULL CHECK (last_run_at_ms IS NULL OR last_run_at_ms >= 0),
    last_success_at_ms bigint NULL CHECK (last_success_at_ms IS NULL OR last_success_at_ms >= 0),
    last_error_code text NULL CHECK (
        last_error_code IS NULL
        OR (octet_length(last_error_code) BETWEEN 1 AND 64 AND last_error_code ~ '^[a-z0-9][a-z0-9._-]*$')
    ),
    last_attention_count bigint NOT NULL DEFAULT 0 CHECK (last_attention_count >= 0),
    last_attention_code text NULL CHECK (
        last_attention_code IS NULL
        OR (octet_length(last_attention_code) BETWEEN 1 AND 64 AND last_attention_code ~ '^[a-z0-9][a-z0-9._-]*$')
    ),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    created_at_ms bigint NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms >= 0),
    PRIMARY KEY (store, job_key),
    CHECK (
        (schedule_kind = 'interval' AND every_ms IS NOT NULL AND weekday IS NULL AND hour IS NULL AND minute IS NULL AND zone IS NULL AND once_at_ms IS NULL)
        OR (schedule_kind = 'daily' AND every_ms IS NULL AND weekday IS NULL AND hour IS NOT NULL AND minute IS NOT NULL AND zone IS NOT NULL AND once_at_ms IS NULL)
        OR (schedule_kind = 'weekly' AND every_ms IS NULL AND weekday IS NOT NULL AND hour IS NOT NULL AND minute IS NOT NULL AND zone IS NOT NULL AND once_at_ms IS NULL)
        OR (schedule_kind = 'once' AND every_ms IS NULL AND weekday IS NULL AND hour IS NULL AND minute IS NULL AND zone IS NULL AND once_at_ms IS NOT NULL)
    ),
    CHECK ((lease_worker_id IS NULL) = (lease_expires_at_ms IS NULL)),
    CHECK (status <> 'active' OR next_run_at_ms IS NOT NULL),
    CHECK (status <> 'completed' OR (schedule_kind = 'once' AND next_run_at_ms IS NULL AND lease_expires_at_ms IS NULL)),
    CHECK (status <> 'dead_letter' OR (next_run_at_ms IS NULL AND lease_expires_at_ms IS NULL)),
    CHECK ((last_attention_count = 0) = (last_attention_code IS NULL))
);

CREATE INDEX schedules_due_idx
    ON baskrel_jobs.schedules (store, next_run_at_ms, job_key)
    WHERE status = 'active' AND lease_expires_at_ms IS NULL;

CREATE INDEX schedules_store_status_idx
    ON baskrel_jobs.schedules (store, status, job_key);

CREATE INDEX schedules_leased_idx
    ON baskrel_jobs.schedules (store, lease_expires_at_ms, job_key)
    WHERE lease_expires_at_ms IS NOT NULL;

CREATE INDEX schedules_completed_once_purge_idx
    ON baskrel_jobs.schedules (store, updated_at_ms ASC, job_key ASC)
    WHERE schedule_kind = 'once' AND status = 'completed';

CREATE TABLE baskrel_jobs.runs (
    id bigserial PRIMARY KEY,
    store bigint NOT NULL CHECK (store > 0),
    job_key text COLLATE "C" NOT NULL CHECK (
        octet_length(job_key) BETWEEN 1 AND 128
        AND job_key ~ '^[a-z0-9][a-z0-9._:-]*$'
    ),
    handler_key text COLLATE "C" NOT NULL CHECK (
        octet_length(handler_key) BETWEEN 1 AND 80
        AND handler_key ~ '^[a-z0-9][a-z0-9._-]*$'
    ),
    target_key text COLLATE "C" NULL CHECK (
        target_key IS NULL
        OR (octet_length(target_key) BETWEEN 1 AND 128 AND target_key ~ '^[A-Za-z0-9._:-]+$')
    ),
    attempt integer NOT NULL CHECK (attempt > 0),
    lease_token bigint NOT NULL CHECK (lease_token > 0),
    worker_id text NOT NULL CHECK (
        octet_length(worker_id) BETWEEN 1 AND 128
        AND btrim(worker_id) = worker_id
        AND worker_id !~ '[[:cntrl:]]'
    ),
    scheduled_at_ms bigint NOT NULL CHECK (scheduled_at_ms >= 0),
    started_at_ms bigint NOT NULL CHECK (started_at_ms >= 0),
    finished_at_ms bigint NULL CHECK (finished_at_ms IS NULL OR finished_at_ms >= started_at_ms),
    status text NOT NULL CHECK (
        status IN ('running', 'succeeded', 'attention_needed', 'failed', 'lease_expired')
    ),
    processed_count bigint NOT NULL DEFAULT 0 CHECK (processed_count >= 0),
    skipped_count bigint NOT NULL DEFAULT 0 CHECK (skipped_count >= 0),
    attention_count bigint NOT NULL DEFAULT 0 CHECK (attention_count >= 0),
    diagnostic_code text NULL CHECK (
        diagnostic_code IS NULL
        OR (octet_length(diagnostic_code) BETWEEN 1 AND 64 AND diagnostic_code ~ '^[a-z0-9][a-z0-9._-]*$')
    ),
    UNIQUE (store, job_key, lease_token),
    CHECK ((status = 'running') = (finished_at_ms IS NULL)),
    CHECK (status <> 'attention_needed' OR (attention_count > 0 AND diagnostic_code IS NOT NULL)),
    CHECK (status NOT IN ('failed', 'lease_expired') OR diagnostic_code IS NOT NULL)
);

CREATE INDEX runs_store_started_idx
    ON baskrel_jobs.runs (store, started_at_ms DESC, id DESC);

CREATE INDEX runs_store_job_started_idx
    ON baskrel_jobs.runs (store, job_key, started_at_ms DESC, id DESC);

CREATE INDEX runs_store_failures_idx
    ON baskrel_jobs.runs (store, started_at_ms DESC, id DESC)
    WHERE status IN ('failed', 'lease_expired', 'attention_needed');

CREATE INDEX runs_store_purge_idx
    ON baskrel_jobs.runs (store, finished_at_ms ASC, id ASC)
    WHERE status <> 'running' AND finished_at_ms IS NOT NULL;

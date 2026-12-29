CREATE TABLE baskrel_reports.digest_schedules (
    store bigint NOT NULL CHECK (store > 0),
    digest_key text COLLATE "C" NOT NULL CHECK (length(digest_key) BETWEEN 1 AND 80),
    cadence text NOT NULL CHECK (cadence IN ('daily', 'weekly', 'monthly')),
    zone text NOT NULL CHECK (length(trim(zone)) > 0 AND length(zone) <= 128),
    from_email text NOT NULL CHECK (length(from_email) BETWEEN 1 AND 254),
    recipients text[] NOT NULL CHECK (cardinality(recipients) BETWEEN 1 AND 100),
    include_csv boolean NOT NULL DEFAULT false,
    enabled boolean NOT NULL DEFAULT true,
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms >= 0),
    PRIMARY KEY (store, digest_key)
);

CREATE TABLE baskrel_reports.digest_runs (
    store bigint NOT NULL CHECK (store > 0),
    digest_key text COLLATE "C" NOT NULL CHECK (length(digest_key) BETWEEN 1 AND 80),
    period_key text COLLATE "C" NOT NULL CHECK (length(period_key) BETWEEN 1 AND 64),
    cadence text NOT NULL CHECK (cadence IN ('daily', 'weekly', 'monthly')),
    zone text NOT NULL CHECK (length(trim(zone)) > 0 AND length(zone) <= 128),
    start_ms bigint NOT NULL,
    end_ms bigint NOT NULL CHECK (end_ms > start_ms),
    from_email text NOT NULL CHECK (length(from_email) BETWEEN 1 AND 254),
    content_sha256 bytea NOT NULL CHECK (octet_length(content_sha256) = 32),
    recipients text[] NOT NULL CHECK (cardinality(recipients) BETWEEN 1 AND 100),
    recipient_count integer NOT NULL CHECK (recipient_count = cardinality(recipients)),
    outbox_ids bigint[] NOT NULL DEFAULT '{}',
    recorded_at_ms bigint NOT NULL CHECK (recorded_at_ms >= 0),
    PRIMARY KEY (store, digest_key, period_key),
    FOREIGN KEY (store, digest_key) REFERENCES baskrel_reports.digest_schedules(store, digest_key),
    CHECK (cardinality(outbox_ids) = 0 OR cardinality(outbox_ids) = recipient_count)
);

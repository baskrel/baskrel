CREATE SCHEMA baskrel_forms;

CREATE TABLE baskrel_forms.submissions (
    id bigserial PRIMARY KEY,
    store bigint NOT NULL CHECK (store > 0),
    idempotency_key text NOT NULL CHECK (octet_length(idempotency_key) BETWEEN 1 AND 155),
    kind text NOT NULL CHECK (kind IN ('contact', 'event', 'b2b_inquiry')),
    status text NOT NULL CHECK (status IN ('new', 'in_progress', 'closed')),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision >= 1),
    client_key_digest bytea NOT NULL CHECK (octet_length(client_key_digest) = 32),
    payload_sha256 bytea NOT NULL CHECK (octet_length(payload_sha256) = 32),
    payload_json jsonb NOT NULL CHECK (jsonb_typeof(payload_json) = 'object'),
    assigned_to bigint NULL CHECK (assigned_to IS NULL OR assigned_to > 0),
    mail_outbox_id bigint NULL CHECK (mail_outbox_id IS NULL OR mail_outbox_id > 0),
    created_at_ms bigint NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms >= 0),
    UNIQUE (store, id),
    UNIQUE (store, idempotency_key)
);

CREATE INDEX submissions_store_status_id_idx
    ON baskrel_forms.submissions (store, status, id);

CREATE INDEX submissions_store_kind_id_idx
    ON baskrel_forms.submissions (store, kind, id);

CREATE TABLE baskrel_forms.triage_events (
    id bigserial PRIMARY KEY,
    store bigint NOT NULL CHECK (store > 0),
    submission_id bigint NOT NULL,
    from_status text NOT NULL CHECK (from_status IN ('new', 'in_progress', 'closed')),
    to_status text NOT NULL CHECK (to_status IN ('new', 'in_progress', 'closed')),
    revision bigint NOT NULL CHECK (revision >= 1),
    assigned_to bigint NULL CHECK (assigned_to IS NULL OR assigned_to > 0),
    note_code text NULL CHECK (
        note_code IS NULL
        OR (octet_length(note_code) BETWEEN 1 AND 64 AND note_code ~ '^[A-Za-z0-9][A-Za-z0-9._-]*$')
    ),
    actor bigint NOT NULL CHECK (actor > 0),
    occurred_at_ms bigint NOT NULL CHECK (occurred_at_ms >= 0),
    UNIQUE (submission_id, revision),
    FOREIGN KEY (store, submission_id) REFERENCES baskrel_forms.submissions (store, id)
);

CREATE INDEX triage_events_store_submission_idx
    ON baskrel_forms.triage_events (store, submission_id, id);

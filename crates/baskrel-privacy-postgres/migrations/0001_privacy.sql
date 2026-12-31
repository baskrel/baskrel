CREATE SCHEMA baskrel_privacy;

CREATE TABLE baskrel_privacy.retention_policies (
    store bigint PRIMARY KEY CHECK (store > 0),
    inactive_account_days integer NULL CHECK (
        inactive_account_days IS NULL OR inactive_account_days BETWEEN 1 AND 36500
    ),
    order_pii_retention_days integer NOT NULL CHECK (
        order_pii_retention_days BETWEEN 1 AND 36500
    ),
    forms_retention_days integer NULL CHECK (
        forms_retention_days IS NULL OR forms_retention_days BETWEEN 1 AND 36500
    ),
    mail_retention_days integer NULL CHECK (
        mail_retention_days IS NULL OR mail_retention_days BETWEEN 1 AND 36500
    ),
    marketing_retention_days integer NULL CHECK (
        marketing_retention_days IS NULL OR marketing_retention_days BETWEEN 1 AND 36500
    ),
    revision bigint NOT NULL CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0)
);

CREATE TABLE baskrel_privacy.erasure_audit (
    id bigserial PRIMARY KEY,
    store bigint NOT NULL CHECK (store > 0),
    request_key text NOT NULL CHECK (
        octet_length(request_key) BETWEEN 1 AND 128
        AND btrim(request_key) = request_key
        AND request_key !~ '[[:cntrl:]]'
    ),
    subject_digest bytea NOT NULL CHECK (octet_length(subject_digest) = 32),
    actor bigint NOT NULL CHECK (actor > 0),
    at_ms bigint NOT NULL CHECK (at_ms > 0),
    summary_json jsonb NOT NULL CHECK (jsonb_typeof(summary_json) = 'object'),
    UNIQUE (store, request_key)
);

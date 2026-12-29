CREATE SCHEMA baskrel_mail;

CREATE TABLE baskrel_mail.outbox (
    id bigserial PRIMARY KEY,
    store bigint NOT NULL CHECK (store > 0),
    idempotency_key text NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 160),
    event_key text NOT NULL CHECK (length(event_key) BETWEEN 1 AND 128),
    category text NOT NULL CHECK (category IN ('transactional', 'marketing')),
    sensitivity text NOT NULL CHECK (sensitivity IN ('standard', 'redacted_audit')),
    from_email text NOT NULL CHECK (length(from_email) BETWEEN 1 AND 254),
    to_email text NOT NULL CHECK (length(to_email) BETWEEN 1 AND 254),
    reply_to text NULL CHECK (reply_to IS NULL OR length(reply_to) BETWEEN 1 AND 254),
    consent_subject text NULL CHECK (
        consent_subject IS NULL
        OR (length(trim(consent_subject)) > 0 AND length(consent_subject) <= 160)
    ),
    subject text NOT NULL CHECK (length(trim(subject)) > 0 AND length(subject) <= 512),
    text_body text NULL CHECK (
        text_body IS NULL
        OR (length(trim(text_body)) > 0 AND length(text_body) <= 262144)
    ),
    html_body text NULL CHECK (
        html_body IS NULL
        OR (length(trim(html_body)) > 0 AND length(html_body) <= 524288)
    ),
    unsubscribe_url text NULL CHECK (
        unsubscribe_url IS NULL
        OR (length(trim(unsubscribe_url)) > 0 AND length(unsubscribe_url) <= 4096)
    ),
    subject_sha256 bytea NOT NULL CHECK (octet_length(subject_sha256) = 32),
    body_sha256 bytea NOT NULL CHECK (octet_length(body_sha256) = 32),
    payload_fingerprint bytea NOT NULL CHECK (octet_length(payload_fingerprint) = 32),
    status text NOT NULL CHECK (status IN ('pending', 'in_flight', 'sent', 'suppressed', 'dead_letter')),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    lease_token bigint NOT NULL DEFAULT 0 CHECK (lease_token >= 0),
    lease_expires_at_ms bigint NULL,
    available_at_ms bigint NOT NULL,
    provider_message_id text NULL,
    last_error_code text NULL,
    scrubbed_at_ms bigint NULL,
    created_at_ms bigint NOT NULL,
    updated_at_ms bigint NOT NULL,
    UNIQUE (store, idempotency_key),
    CHECK (
        category <> 'marketing'
        OR (consent_subject IS NOT NULL AND length(trim(consent_subject)) > 0)
    ),
    CHECK (
        (status = 'in_flight' AND lease_expires_at_ms IS NOT NULL)
        OR (status <> 'in_flight' AND lease_expires_at_ms IS NULL)
    ),
    CHECK (text_body IS NOT NULL OR scrubbed_at_ms IS NOT NULL),
    CHECK (
        scrubbed_at_ms IS NULL
        OR (
            (sensitivity = 'redacted_audit' OR status = 'dead_letter')
            AND status IN ('sent', 'suppressed', 'dead_letter')
            AND subject = '[redacted]'
            AND text_body IS NULL
            AND html_body IS NULL
            AND unsubscribe_url IS NULL
        )
    ),
    CHECK (
        sensitivity <> 'redacted_audit'
        OR status NOT IN ('sent', 'suppressed', 'dead_letter')
        OR (
            scrubbed_at_ms IS NOT NULL
            AND subject = '[redacted]'
            AND text_body IS NULL
            AND html_body IS NULL
            AND unsubscribe_url IS NULL
        )
    )
);

CREATE INDEX outbox_status_available_idx
    ON baskrel_mail.outbox (status, available_at_ms, id);

CREATE INDEX outbox_status_lease_expires_idx
    ON baskrel_mail.outbox (status, lease_expires_at_ms, id);

CREATE TABLE baskrel_mail.attachments (
    id bigserial PRIMARY KEY,
    outbox_id bigint NOT NULL REFERENCES baskrel_mail.outbox(id),
    position integer NOT NULL CHECK (position >= 0),
    filename text NOT NULL CHECK (length(trim(filename)) > 0 AND length(filename) <= 255),
    content_type text NOT NULL CHECK (length(trim(content_type)) > 0 AND length(content_type) <= 128),
    size_bytes bigint NOT NULL CHECK (size_bytes > 0 AND size_bytes <= 10485760),
    sha256 bytea NOT NULL CHECK (octet_length(sha256) = 32),
    content bytea NULL,
    scrubbed_at_ms bigint NULL,
    UNIQUE (outbox_id, position),
    CHECK (
        (scrubbed_at_ms IS NULL AND content IS NOT NULL)
        OR (
            scrubbed_at_ms IS NOT NULL
            AND content IS NULL
            AND filename = ('redacted-attachment-' || position::text)
        )
    )
);

CREATE TABLE baskrel_mail.delivery_audit (
    id bigserial PRIMARY KEY,
    store bigint NOT NULL CHECK (store > 0),
    outbox_id bigint NOT NULL REFERENCES baskrel_mail.outbox(id),
    attempt integer NOT NULL CHECK (attempt >= 0),
    event_key text NOT NULL CHECK (length(event_key) BETWEEN 1 AND 128),
    category text NOT NULL CHECK (category IN ('transactional', 'marketing')),
    sensitivity text NOT NULL CHECK (sensitivity IN ('standard', 'redacted_audit')),
    outcome text NOT NULL CHECK (
        outcome IN (
            'enqueued',
            'sent',
            'retried',
            'suppressed',
            'dead_letter',
            'integrity_failed',
            'lease_lost'
        )
    ),
    recipient text NOT NULL CHECK (length(recipient) BETWEEN 1 AND 254),
    subject_sha256 bytea NOT NULL CHECK (octet_length(subject_sha256) = 32),
    body_sha256 bytea NOT NULL CHECK (octet_length(body_sha256) = 32),
    subject_preview text NULL CHECK (subject_preview IS NULL OR length(subject_preview) <= 120),
    attachment_count integer NOT NULL CHECK (attachment_count >= 0),
    attachment_sha256s jsonb NOT NULL CHECK (jsonb_typeof(attachment_sha256s) = 'array'),
    provider_message_id text NULL,
    error_code text NULL,
    occurred_at_ms bigint NOT NULL,
    CHECK (sensitivity <> 'redacted_audit' OR subject_preview IS NULL)
);

CREATE INDEX delivery_audit_store_outbox_idx
    ON baskrel_mail.delivery_audit (store, outbox_id, id);

CREATE TABLE baskrel_mail.triggers (
    store bigint PRIMARY KEY CHECK (store > 0),
    policy jsonb NOT NULL CHECK (jsonb_typeof(policy) = 'object'),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL
);

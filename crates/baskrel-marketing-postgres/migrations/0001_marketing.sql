CREATE SCHEMA baskrel_marketing;

CREATE TABLE baskrel_marketing.consents (
    store bigint NOT NULL CHECK (store > 0),
    consent_subject text NOT NULL CHECK (
        octet_length(consent_subject) BETWEEN 1 AND 128
        AND btrim(consent_subject) = consent_subject
        AND consent_subject !~ '[[:space:][:cntrl:]]'
    ),
    email text NULL,
    status text NOT NULL CHECK (status IN ('opted_in', 'unsubscribed')),
    revision bigint NOT NULL CHECK (revision >= 1),
    source text NOT NULL CHECK (
        octet_length(source) BETWEEN 1 AND 64
        AND btrim(source) = source
        AND source !~ '[[:cntrl:]]'
    ),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms >= 0),
    PRIMARY KEY (store, consent_subject),
    CHECK (
        (
            status = 'opted_in'
            AND email IS NOT NULL
            AND octet_length(email) BETWEEN 3 AND 254
            AND btrim(email) = email
            AND email !~ '[[:space:][:cntrl:]]'
        )
        OR (
            status = 'unsubscribed'
            AND (
                email IS NULL
                OR (
                    octet_length(email) BETWEEN 3 AND 254
                    AND btrim(email) = email
                    AND email !~ '[[:space:][:cntrl:]]'
                )
            )
        )
    )
);

CREATE TABLE baskrel_marketing.consent_events (
    id bigserial PRIMARY KEY,
    store bigint NOT NULL CHECK (store > 0),
    consent_subject text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('opt_in', 'unsubscribe')),
    email text NULL,
    revision bigint NOT NULL CHECK (revision >= 1),
    source text NOT NULL CHECK (
        octet_length(source) BETWEEN 1 AND 64
        AND btrim(source) = source
        AND source !~ '[[:cntrl:]]'
    ),
    occurred_at_ms bigint NOT NULL CHECK (occurred_at_ms >= 0),
    UNIQUE (store, consent_subject, revision),
    FOREIGN KEY (store, consent_subject)
        REFERENCES baskrel_marketing.consents (store, consent_subject),
    CHECK (
        (
            kind = 'opt_in'
            AND email IS NOT NULL
            AND octet_length(email) BETWEEN 3 AND 254
            AND btrim(email) = email
            AND email !~ '[[:space:][:cntrl:]]'
        )
        OR (
            kind = 'unsubscribe'
            AND (
                email IS NULL
                OR (
                    octet_length(email) BETWEEN 3 AND 254
                    AND btrim(email) = email
                    AND email !~ '[[:space:][:cntrl:]]'
                )
            )
        )
    )
);

CREATE TABLE baskrel_marketing.triggers (
    id bigserial PRIMARY KEY,
    store bigint NOT NULL CHECK (store > 0),
    trigger_key text NOT NULL CHECK (
        octet_length(trigger_key) BETWEEN 1 AND 192
        AND btrim(trigger_key) = trigger_key
        AND trigger_key !~ '[[:space:][:cntrl:]]'
    ),
    kind text NOT NULL CHECK (kind IN ('abandoned_cart', 'winback', 'anniversary')),
    consent_subject text NOT NULL,
    email text NOT NULL CHECK (
        octet_length(email) BETWEEN 3 AND 254
        AND btrim(email) = email
        AND email !~ '[[:space:][:cntrl:]]'
    ),
    status text NOT NULL CHECK (
        status IN ('enqueued', 'dispatched', 'suppressed', 'failed', 'converted', 'cleaned_up')
    ),
    request_fingerprint bytea NOT NULL CHECK (octet_length(request_fingerprint) = 32),
    cart_id bigint NULL CHECK (cart_id IS NULL OR cart_id > 0),
    converted_order_id bigint NULL CHECK (converted_order_id IS NULL OR converted_order_id > 0),
    converted_at_ms bigint NULL CHECK (converted_at_ms IS NULL OR converted_at_ms >= 0),
    target_year integer NULL,
    coupon_id bigint NULL CHECK (coupon_id IS NULL OR coupon_id > 0),
    coupon_instance_id bigint NULL CHECK (coupon_instance_id IS NULL OR coupon_instance_id > 0),
    coupon_actor bigint NULL CHECK (coupon_actor IS NULL OR coupon_actor > 0),
    coupon_code text NULL CHECK (
        coupon_code IS NULL
        OR (
            octet_length(coupon_code) BETWEEN 1 AND 64
            AND btrim(coupon_code) = coupon_code
            AND coupon_code !~ '[[:cntrl:]]'
        )
    ),
    coupon_expires_at bigint NULL,
    mail_outbox_id bigint NULL CHECK (mail_outbox_id IS NULL OR mail_outbox_id > 0),
    dispatched_at_ms bigint NULL CHECK (dispatched_at_ms IS NULL OR dispatched_at_ms >= 0),
    sent_at_ms bigint NOT NULL CHECK (sent_at_ms >= 0),
    created_at_ms bigint NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms >= 0),
    UNIQUE (store, id),
    UNIQUE (store, trigger_key),
    FOREIGN KEY (store, consent_subject)
        REFERENCES baskrel_marketing.consents (store, consent_subject),
    CHECK (
        (kind = 'abandoned_cart' AND cart_id IS NOT NULL)
        OR (kind <> 'abandoned_cart' AND cart_id IS NULL)
    ),
    CHECK ((converted_order_id IS NULL) = (converted_at_ms IS NULL)),
    CHECK (status <> 'converted' OR (kind = 'abandoned_cart' AND converted_order_id IS NOT NULL)),
    CHECK (
        (kind = 'anniversary' AND target_year IS NOT NULL)
        OR (kind <> 'anniversary' AND target_year IS NULL)
    ),
    CHECK ((coupon_id IS NULL) = (coupon_code IS NULL)),
    CHECK ((coupon_id IS NULL) = (coupon_expires_at IS NULL)),
    CHECK ((coupon_id IS NULL) = (coupon_instance_id IS NULL)),
    CHECK ((coupon_id IS NULL) = (coupon_actor IS NULL)),
    CHECK (
        (status = 'dispatched' AND mail_outbox_id IS NOT NULL AND dispatched_at_ms IS NOT NULL)
        OR (status = 'converted' AND (mail_outbox_id IS NOT NULL) = (dispatched_at_ms IS NOT NULL))
        OR (status IN ('enqueued', 'suppressed', 'failed') AND dispatched_at_ms IS NULL)
        OR (status = 'cleaned_up')
    )
);

CREATE INDEX triggers_store_kind_subject_sent_idx
    ON baskrel_marketing.triggers (store, kind, consent_subject, sent_at_ms DESC);

CREATE UNIQUE INDEX triggers_store_cart_id_idx
    ON baskrel_marketing.triggers (store, cart_id)
    WHERE cart_id IS NOT NULL;

CREATE INDEX triggers_store_coupon_id_idx
    ON baskrel_marketing.triggers (store, coupon_id)
    WHERE coupon_id IS NOT NULL;

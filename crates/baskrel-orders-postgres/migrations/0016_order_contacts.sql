-- Scrubbable per-order contact details, billing/shipping address snapshots,
-- and revisioned edit history. Accounting tables remain untouched.

CREATE TABLE baskrel_orders.order_contacts (
    order_id bigint PRIMARY KEY REFERENCES baskrel_orders.orders (order_id),
    store_id bigint NOT NULL CHECK (store_id > 0),
    email text NULL,
    email_lower text NULL,
    name text NULL,
    phone text NULL,
    billing_json jsonb NULL CHECK (billing_json IS NULL OR jsonb_typeof(billing_json) = 'object'),
    shipping_json jsonb NULL CHECK (shipping_json IS NULL OR jsonb_typeof(shipping_json) = 'object'),
    revision bigint NOT NULL CHECK (revision >= 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms >= 0),
    scrubbed_at_ms bigint NULL CHECK (scrubbed_at_ms IS NULL OR scrubbed_at_ms >= 0),
    CONSTRAINT order_contacts_scrub_check CHECK (
        (
            scrubbed_at_ms IS NULL
            AND email IS NOT NULL
            AND email_lower IS NOT NULL
            AND btrim(email) = email
            AND email_lower = lower(email)
            AND octet_length(email) BETWEEN 5 AND 254
        )
        OR (
            scrubbed_at_ms IS NOT NULL
            AND email IS NULL
            AND email_lower IS NULL
            AND name IS NULL
            AND phone IS NULL
            AND billing_json IS NULL
            AND shipping_json IS NULL
        )
    )
);

CREATE INDEX order_contacts_store_email_idx
    ON baskrel_orders.order_contacts (store_id, email_lower, order_id)
    WHERE email_lower IS NOT NULL;

CREATE TABLE baskrel_orders.order_contact_revisions (
    order_id bigint NOT NULL REFERENCES baskrel_orders.order_contacts (order_id),
    revision bigint NOT NULL CHECK (revision >= 0),
    command_id bigint NOT NULL CHECK (command_id > 0),
    actor bigint NOT NULL CHECK (actor > 0),
    recorded_ms bigint NOT NULL CHECK (recorded_ms >= 0),
    reason text NULL CHECK (
        reason IS NULL
        OR (
            btrim(reason) = reason
            AND octet_length(reason) BETWEEN 1 AND 64
            AND reason !~ '[[:cntrl:]]'
        )
    ),
    email text NULL,
    name text NULL,
    phone text NULL,
    billing_json jsonb NULL CHECK (billing_json IS NULL OR jsonb_typeof(billing_json) = 'object'),
    shipping_json jsonb NULL CHECK (shipping_json IS NULL OR jsonb_typeof(shipping_json) = 'object'),
    scrubbed_at_ms bigint NULL CHECK (scrubbed_at_ms IS NULL OR scrubbed_at_ms >= 0),
    CONSTRAINT order_contact_revisions_scrub_check CHECK (
        (
            scrubbed_at_ms IS NULL
            AND email IS NOT NULL
            AND btrim(email) = email
            AND octet_length(email) BETWEEN 5 AND 254
        )
        OR (
            scrubbed_at_ms IS NOT NULL
            AND email IS NULL
            AND name IS NULL
            AND phone IS NULL
            AND billing_json IS NULL
            AND shipping_json IS NULL
        )
    ),
    PRIMARY KEY (order_id, revision),
    UNIQUE (order_id, command_id)
);

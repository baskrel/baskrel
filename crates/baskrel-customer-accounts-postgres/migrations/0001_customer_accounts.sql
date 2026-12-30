CREATE SCHEMA baskrel_customer_accounts;

CREATE TABLE baskrel_customer_accounts.tier_defs (
    store bigint NOT NULL CHECK (store > 0),
    tier_key text NOT NULL CHECK (tier_key ~ '^[a-z0-9][a-z0-9._-]{0,63}$'),
    approval_required boolean NOT NULL,
    active boolean NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (store, tier_key)
);

CREATE TABLE baskrel_customer_accounts.profile_field_defs (
    store bigint NOT NULL CHECK (store > 0),
    field_key text NOT NULL CHECK (field_key ~ '^[a-z0-9][a-z0-9._-]{0,63}$'),
    required boolean NOT NULL,
    max_len integer NOT NULL CHECK (max_len BETWEEN 1 AND 16384),
    active boolean NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (store, field_key)
);

CREATE TABLE baskrel_customer_accounts.accounts (
    store bigint NOT NULL CHECK (store > 0),
    account_id bigint NOT NULL CHECK (account_id > 0),
    customer_id bigint NOT NULL CHECK (customer_id > 0),
    request_key text NOT NULL CHECK (
        octet_length(request_key) BETWEEN 1 AND 128
        AND btrim(request_key) = request_key
        AND request_key !~ '[[:cntrl:]]'
    ),
    request_fingerprint bytea NOT NULL CHECK (octet_length(request_fingerprint) = 32),
    tier_key text NOT NULL CHECK (tier_key ~ '^[a-z0-9][a-z0-9._-]{0,63}$'),
    approval_status text NOT NULL CHECK (
        approval_status IN ('exempt', 'pending', 'approved', 'disapproved', 'unknown')
    ),
    blocked boolean NOT NULL,
    blocked_reason_code text CHECK (
        blocked_reason_code IS NULL OR blocked_reason_code ~ '^[a-z0-9][a-z0-9._-]{0,63}$'
    ),
    revision bigint NOT NULL CHECK (revision > 0),
    profile_json jsonb NOT NULL CHECK (jsonb_typeof(profile_json) = 'object'),
    created_at_ms bigint NOT NULL CHECK (created_at_ms > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    PRIMARY KEY (store, account_id),
    UNIQUE (store, customer_id),
    UNIQUE (store, request_key),
    FOREIGN KEY (store, tier_key) REFERENCES baskrel_customer_accounts.tier_defs (store, tier_key),
    CHECK (blocked OR blocked_reason_code IS NULL),
    CHECK (updated_at_ms >= created_at_ms)
);

CREATE INDEX customer_accounts_directory
    ON baskrel_customer_accounts.accounts (store, approval_status, blocked, account_id);

CREATE INDEX customer_accounts_blocked
    ON baskrel_customer_accounts.accounts (store, account_id)
    WHERE blocked;

CREATE TABLE baskrel_customer_accounts.account_events (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    store bigint NOT NULL CHECK (store > 0),
    account_id bigint NOT NULL CHECK (account_id > 0),
    revision bigint NOT NULL CHECK (revision > 0),
    kind text NOT NULL CHECK (
        kind IN (
            'registered',
            'approval_changed',
            'tier_changed',
            'profile_updated',
            'blocked',
            'unblocked'
        )
    ),
    from_status text CHECK (
        from_status IS NULL
        OR from_status IN ('exempt', 'pending', 'approved', 'disapproved', 'unknown')
    ),
    to_status text CHECK (
        to_status IS NULL
        OR to_status IN ('exempt', 'pending', 'approved', 'disapproved', 'unknown')
    ),
    from_tier text CHECK (from_tier IS NULL OR from_tier ~ '^[a-z0-9][a-z0-9._-]{0,63}$'),
    to_tier text CHECK (to_tier IS NULL OR to_tier ~ '^[a-z0-9][a-z0-9._-]{0,63}$'),
    reason_code text CHECK (reason_code IS NULL OR reason_code ~ '^[a-z0-9][a-z0-9._-]{0,63}$'),
    actor bigint NOT NULL CHECK (actor > 0),
    at_ms bigint NOT NULL CHECK (at_ms > 0),
    UNIQUE (store, account_id, revision),
    FOREIGN KEY (store, account_id) REFERENCES baskrel_customer_accounts.accounts (store, account_id)
);

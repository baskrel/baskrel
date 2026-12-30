CREATE SCHEMA baskrel_coupons;

CREATE TABLE baskrel_coupons.rules (
    store bigint NOT NULL CHECK (store > 0),
    coupon_id bigint NOT NULL CHECK (coupon_id > 0),
    instance_id bigint GENERATED ALWAYS AS IDENTITY NOT NULL UNIQUE,
    code text NOT NULL CHECK (
        code ~ '[^[:space:]]'
        AND octet_length(code) BETWEEN 1 AND 64
        AND btrim(code) = code
        AND code !~ '[[:cntrl:]]'
        AND code !~ '[a-z]'
    ),
    currency bytea NOT NULL CHECK (octet_length(currency) = 3),
    benefit_kind text NOT NULL CHECK (
        benefit_kind IN ('percent', 'fixed_cart', 'fixed_product', 'store_credit')
    ),
    usage_limit bigint CHECK (usage_limit IS NULL OR usage_limit > 0),
    per_customer_limit bigint CHECK (per_customer_limit IS NULL OR per_customer_limit > 0),
    expires_at bigint,
    single_use boolean NOT NULL,
    active boolean NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    rule_json jsonb NOT NULL CHECK (jsonb_typeof(rule_json) = 'object'),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (store, coupon_id),
    UNIQUE (store, code),
    CHECK (single_use = (usage_limit IS NOT DISTINCT FROM 1))
);

CREATE INDEX coupons_rules_expired_single_use
    ON baskrel_coupons.rules (store, expires_at, coupon_id)
    WHERE single_use AND expires_at IS NOT NULL;

CREATE TABLE baskrel_coupons.usage_reservations (
    store bigint NOT NULL CHECK (store > 0),
    order_id bigint NOT NULL CHECK (order_id > 0),
    coupon_id bigint NOT NULL CHECK (coupon_id > 0),
    customer_id bigint CHECK (customer_id IS NULL OR customer_id > 0),
    expected_rule_revision bigint CHECK (
        expected_rule_revision IS NULL OR expected_rule_revision > 0
    ),
    state text NOT NULL CHECK (state IN ('reserved', 'committed', 'released')),
    reserve_request_key text NOT NULL CHECK (
        octet_length(reserve_request_key) BETWEEN 1 AND 128
        AND btrim(reserve_request_key) = reserve_request_key
        AND reserve_request_key !~ '[[:cntrl:]]'
    ),
    reserved_at_ms bigint NOT NULL CHECK (reserved_at_ms > 0),
    commit_request_key text CHECK (
        commit_request_key IS NULL OR (
            octet_length(commit_request_key) BETWEEN 1 AND 128
            AND btrim(commit_request_key) = commit_request_key
            AND commit_request_key !~ '[[:cntrl:]]'
        )
    ),
    committed_at_ms bigint CHECK (committed_at_ms IS NULL OR committed_at_ms > 0),
    release_request_key text CHECK (
        release_request_key IS NULL OR (
            octet_length(release_request_key) BETWEEN 1 AND 128
            AND btrim(release_request_key) = release_request_key
            AND release_request_key !~ '[[:cntrl:]]'
        )
    ),
    released_at_ms bigint CHECK (released_at_ms IS NULL OR released_at_ms > 0),
    PRIMARY KEY (store, order_id),
    FOREIGN KEY (store, coupon_id) REFERENCES baskrel_coupons.rules (store, coupon_id),
    UNIQUE (store, reserve_request_key),
    CHECK (
        (state = 'reserved'
            AND commit_request_key IS NULL AND committed_at_ms IS NULL
            AND release_request_key IS NULL AND released_at_ms IS NULL)
        OR (state = 'committed'
            AND commit_request_key IS NOT NULL AND committed_at_ms IS NOT NULL
            AND release_request_key IS NULL AND released_at_ms IS NULL)
        OR (state = 'released'
            AND commit_request_key IS NULL AND committed_at_ms IS NULL
            AND release_request_key IS NOT NULL AND released_at_ms IS NOT NULL)
    )
);

CREATE UNIQUE INDEX coupons_usage_commit_key
    ON baskrel_coupons.usage_reservations (store, commit_request_key)
    WHERE commit_request_key IS NOT NULL;

CREATE UNIQUE INDEX coupons_usage_release_key
    ON baskrel_coupons.usage_reservations (store, release_request_key)
    WHERE release_request_key IS NOT NULL;

CREATE INDEX coupons_usage_active_by_coupon
    ON baskrel_coupons.usage_reservations (store, coupon_id, customer_id)
    WHERE state IN ('reserved', 'committed');

CREATE INDEX coupons_usage_by_coupon
    ON baskrel_coupons.usage_reservations (store, coupon_id);

CREATE TABLE baskrel_coupons.tier_schedules (
    store bigint NOT NULL CHECK (store > 0),
    schedule_id bigint NOT NULL CHECK (schedule_id > 0),
    company_id bigint NOT NULL CHECK (company_id > 0),
    currency bytea NOT NULL CHECK (octet_length(currency) = 3),
    priority integer NOT NULL,
    exclude_sale_items boolean NOT NULL,
    tiers_json jsonb NOT NULL CHECK (jsonb_typeof(tiers_json) = 'array'),
    active boolean NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (store, schedule_id)
);

CREATE INDEX coupons_tier_schedules_by_company
    ON baskrel_coupons.tier_schedules (store, company_id, schedule_id)
    WHERE active;

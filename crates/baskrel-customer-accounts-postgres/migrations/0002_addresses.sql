CREATE TABLE baskrel_customer_accounts.addresses (
    store bigint NOT NULL CHECK (store > 0),
    address_id bigint NOT NULL CHECK (address_id > 0),
    account_id bigint NOT NULL CHECK (account_id > 0),
    kind text NOT NULL CHECK (kind IN ('billing', 'shipping')),
    label text CHECK (
        label IS NULL OR (
            octet_length(label) BETWEEN 1 AND 64
            AND btrim(label) = label
            AND label !~ '[[:cntrl:]]'
        )
    ),
    is_default boolean NOT NULL DEFAULT false,
    recipient_name text CHECK (
        recipient_name IS NULL OR (
            octet_length(recipient_name) BETWEEN 1 AND 120
            AND btrim(recipient_name) = recipient_name
            AND recipient_name !~ '[[:cntrl:]]'
        )
    ),
    company text CHECK (
        company IS NULL OR (
            octet_length(company) BETWEEN 1 AND 120
            AND btrim(company) = company
            AND company !~ '[[:cntrl:]]'
        )
    ),
    line1 text NOT NULL CHECK (
        octet_length(line1) BETWEEN 1 AND 200
        AND btrim(line1) = line1
        AND line1 !~ '[[:cntrl:]]'
    ),
    line2 text CHECK (
        line2 IS NULL OR (
            octet_length(line2) BETWEEN 1 AND 200
            AND btrim(line2) = line2
            AND line2 !~ '[[:cntrl:]]'
        )
    ),
    city text NOT NULL CHECK (
        octet_length(city) BETWEEN 1 AND 120
        AND btrim(city) = city
        AND city !~ '[[:cntrl:]]'
    ),
    region text CHECK (
        region IS NULL OR (
            octet_length(region) BETWEEN 1 AND 120
            AND btrim(region) = region
            AND region !~ '[[:cntrl:]]'
        )
    ),
    postal_code text CHECK (
        postal_code IS NULL OR (
            octet_length(postal_code) BETWEEN 1 AND 32
            AND btrim(postal_code) = postal_code
            AND postal_code !~ '[[:cntrl:]]'
        )
    ),
    country text NOT NULL CHECK (country ~ '^[A-Z]{2}$'),
    phone text CHECK (
        phone IS NULL OR (
            octet_length(phone) BETWEEN 1 AND 40
            AND btrim(phone) = phone
            AND phone !~ '[[:cntrl:]]'
        )
    ),
    revision bigint NOT NULL CHECK (revision > 0),
    created_at_ms bigint NOT NULL CHECK (created_at_ms > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms >= created_at_ms),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    PRIMARY KEY (store, address_id),
    FOREIGN KEY (store, account_id) REFERENCES baskrel_customer_accounts.accounts (store, account_id)
);

CREATE UNIQUE INDEX addresses_store_account_kind_default
    ON baskrel_customer_accounts.addresses (store, account_id, kind)
    WHERE is_default;

CREATE INDEX addresses_store_account_idx
    ON baskrel_customer_accounts.addresses (store, account_id, kind, address_id);

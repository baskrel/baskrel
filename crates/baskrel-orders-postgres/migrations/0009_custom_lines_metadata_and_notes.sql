-- Additive schema for custom merchandise lines, per-line discounts,
-- line-level metadata, multi-component stock links, and append-only order notes.

ALTER TABLE baskrel_orders.quotes
    ADD COLUMN per_line_scaled numeric(30,0) CHECK (per_line_scaled >= 0),
    ADD COLUMN per_line_settled bigint CHECK (per_line_settled >= 0),
    ADD CONSTRAINT quotes_per_line_settled_requires_scaled_check
        CHECK (per_line_settled IS NULL OR per_line_scaled IS NOT NULL);

ALTER TABLE baskrel_orders.quotes
    DROP CONSTRAINT quotes_check3;

ALTER TABLE baskrel_orders.quotes
    ADD CONSTRAINT quotes_promotion_exclusive_check
    CHECK (
        (coupon IS NOT NULL)::int
        + (tier_minimum IS NOT NULL)::int
        + (per_line_scaled IS NOT NULL)::int <= 1
    );

ALTER TABLE baskrel_orders.quote_lines
    ADD COLUMN returnable boolean;

ALTER TABLE baskrel_orders.quote_lines
    DROP CONSTRAINT quote_lines_kind_check;

ALTER TABLE baskrel_orders.quote_lines
    ADD CONSTRAINT quote_lines_kind_check
    CHECK (kind IN ('product', 'custom', 'shipping', 'fee'));

ALTER TABLE baskrel_orders.quote_lines
    DROP CONSTRAINT quote_lines_check1;

ALTER TABLE baskrel_orders.quote_lines
    ADD CONSTRAINT quote_lines_kind_columns_check
    CHECK (
        (kind = 'product' AND num_nonnulls(unit, thousandths, eligible) = 3 AND returnable IS NULL)
        OR (kind = 'custom' AND num_nonnulls(unit, thousandths, eligible, returnable) = 4)
        OR (kind IN ('shipping', 'fee') AND num_nonnulls(unit, thousandths, eligible, returnable) = 0)
    );

CREATE TABLE baskrel_orders.line_metadata (
    order_id bigint NOT NULL,
    revision bigint NOT NULL,
    line_id numeric(20,0) NOT NULL CHECK (line_id BETWEEN 0 AND 18446744073709551615),
    description text NOT NULL CHECK (btrim(description) <> ''),
    sku text,
    label text,
    PRIMARY KEY (order_id, revision, line_id),
    FOREIGN KEY (order_id, revision, line_id)
        REFERENCES baskrel_orders.quote_lines (order_id, revision, line_id)
);

-- Stock component bindings do not require the inventory schema for orders-only stores.
CREATE TABLE baskrel_orders.line_stock_components (
    order_id bigint NOT NULL,
    revision bigint NOT NULL,
    line_id numeric(20,0) NOT NULL CHECK (line_id BETWEEN 0 AND 18446744073709551615),
    location_id bigint NOT NULL CHECK (location_id > 0),
    variant_id bigint NOT NULL CHECK (variant_id > 0),
    quantity_thousandths bigint NOT NULL CHECK (quantity_thousandths > 0),
    PRIMARY KEY (order_id, revision, line_id, location_id, variant_id),
    FOREIGN KEY (order_id, revision, line_id)
        REFERENCES baskrel_orders.quote_lines (order_id, revision, line_id)
);

CREATE TABLE baskrel_orders.notes (
    order_id bigint NOT NULL REFERENCES baskrel_orders.orders (order_id),
    note_id numeric(20,0) NOT NULL CHECK (note_id BETWEEN 1 AND 18446744073709551615),
    visibility text NOT NULL CHECK (visibility IN ('internal', 'customer_visible')),
    actor bigint NOT NULL CHECK (actor > 0),
    recorded_ms bigint NOT NULL CHECK (recorded_ms >= 0),
    body text NOT NULL CHECK (btrim(body) <> ''),
    PRIMARY KEY (order_id, note_id)
);

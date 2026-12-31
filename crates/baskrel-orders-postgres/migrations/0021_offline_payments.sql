CREATE TABLE baskrel_orders.offline_methods (
    order_id bigint PRIMARY KEY REFERENCES baskrel_orders.orders,
    method text NOT NULL CHECK (method ~ '^[a-z0-9_-]{1,32}$'),
    actor bigint NOT NULL CHECK (actor > 0),
    chosen_ms bigint NOT NULL CHECK (chosen_ms >= 0)
);

CREATE TABLE baskrel_orders.payment_references (
    payment_id numeric(20,0) PRIMARY KEY CHECK (payment_id BETWEEN 1 AND 18446744073709551615),
    order_id bigint NOT NULL REFERENCES baskrel_orders.orders,
    reference text NOT NULL CHECK (btrim(reference) <> ''),
    scrubbed_at_ms bigint CHECK (scrubbed_at_ms >= 0),
    CONSTRAINT payment_references_scrubbed_check
        CHECK (scrubbed_at_ms IS NULL OR reference = '[redacted]')
);
CREATE INDEX payment_references_by_order ON baskrel_orders.payment_references(order_id);
CREATE INDEX payment_references_by_reference ON baskrel_orders.payment_references(reference);

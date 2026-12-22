CREATE SCHEMA baskrel_payments;

-- The reference space is the full positive u64 range. Amounts use minor units.
CREATE TABLE baskrel_payments.events (
    payment_id numeric(20,0) PRIMARY KEY CHECK (payment_id BETWEEN 1 AND 18446744073709551615),
    order_id bigint NOT NULL CHECK (order_id > 0),
    revision bigint NOT NULL CHECK (revision > 0),
    currency text NOT NULL CHECK (currency ~ '[^[:space:]]'),
    amount_minor bigint NOT NULL CHECK (amount_minor > 0),
    capture_id numeric(20,0) REFERENCES baskrel_payments.events(payment_id),
    refunded_minor bigint NOT NULL DEFAULT 0 CHECK (refunded_minor BETWEEN 0 AND amount_minor),
    CHECK (capture_id IS NULL OR refunded_minor = 0),
    UNIQUE (order_id,revision)
);

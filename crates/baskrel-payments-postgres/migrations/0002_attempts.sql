-- Reserve the existing store-wide payment ID space before dispatch.
CREATE TABLE baskrel_payments.identities (
    payment_id numeric(20,0) PRIMARY KEY CHECK (payment_id BETWEEN 1 AND 18446744073709551615)
);
INSERT INTO baskrel_payments.identities SELECT payment_id FROM baskrel_payments.events;
ALTER TABLE baskrel_payments.events ADD FOREIGN KEY (payment_id)
    REFERENCES baskrel_payments.identities;

CREATE TABLE baskrel_payments.attempts (
    payment_id numeric(20,0) PRIMARY KEY REFERENCES baskrel_payments.identities,
    order_id bigint NOT NULL CHECK(order_id > 0),
    requested_revision bigint NOT NULL CHECK(requested_revision > 0),
    account text NOT NULL,
    currency text NOT NULL,
    amount_minor bigint NOT NULL CHECK(amount_minor > 0),
    resolved_revision bigint CHECK(resolved_revision > requested_revision),
    occurred_ms bigint CHECK(occurred_ms >= 0),
    capture_reference text,
    UNIQUE(order_id, requested_revision),
    UNIQUE(order_id, resolved_revision),
    UNIQUE(account, capture_reference),
    CHECK ((resolved_revision IS NULL) = (occurred_ms IS NULL)),
    CHECK (capture_reference IS NULL OR resolved_revision IS NOT NULL)
);
CREATE UNIQUE INDEX one_pending_capture ON baskrel_payments.attempts(order_id)
    WHERE resolved_revision IS NULL;
CREATE INDEX unresolved_by_account ON baskrel_payments.attempts(account,payment_id)
    WHERE resolved_revision IS NULL;
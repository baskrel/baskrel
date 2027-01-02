-- Only a completed checkout links an order to its web:<order_id> reservation.
-- Keep checkout independently installable; order and stock own their evidence.
CREATE TABLE baskrel_checkout.grouped_receipts (
    order_id bigint PRIMARY KEY CHECK (order_id > 0),
    expires_ms bigint NOT NULL,
    terms_revision bigint NOT NULL CHECK (terms_revision > 0)
);

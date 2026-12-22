-- Before this migration all captures were permanent, so their relative order
-- is immaterial. Future captures may spend restored funds and require ordering.
ALTER TABLE baskrel_gift_cards.completions
    ADD COLUMN card_revision bigint NOT NULL DEFAULT 0 CHECK (card_revision >= 0);

CREATE TABLE baskrel_gift_cards.refunds (
    store bigint NOT NULL,
    refund_id numeric(20,0) NOT NULL CHECK (refund_id BETWEEN 1 AND 18446744073709551615),
    order_id bigint NOT NULL,
    amount bigint NOT NULL CHECK (amount > 0),
    card_revision bigint NOT NULL CHECK (card_revision > 0),
    refunded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (store, refund_id),
    FOREIGN KEY (store, order_id) REFERENCES baskrel_gift_cards.completions
);
CREATE INDEX ON baskrel_gift_cards.refunds (store, order_id);

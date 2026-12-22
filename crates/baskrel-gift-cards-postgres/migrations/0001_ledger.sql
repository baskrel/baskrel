CREATE SCHEMA baskrel_gift_cards;
CREATE TABLE baskrel_gift_cards.cards (
    store bigint NOT NULL CHECK (store > 0),
    id bigint GENERATED ALWAYS AS IDENTITY,
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    currency bytea NOT NULL CHECK (octet_length(currency) = 3),
    paid_reference text NOT NULL,
    issued bigint NOT NULL CHECK (issued > 0),
    issued_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    revision bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (store, id),
    UNIQUE (store, digest),
    UNIQUE (store, paid_reference)
);
CREATE TABLE baskrel_gift_cards.reservations (
    store bigint NOT NULL,
    order_id bigint NOT NULL CHECK (order_id > 0),
    card_id bigint NOT NULL,
    amount bigint NOT NULL CHECK (amount > 0),
    held_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (store, order_id),
    FOREIGN KEY (store, card_id) REFERENCES baskrel_gift_cards.cards
);
CREATE INDEX ON baskrel_gift_cards.reservations (store, card_id);
CREATE TABLE baskrel_gift_cards.completions (
    store bigint NOT NULL,
    order_id bigint NOT NULL,
    captured boolean NOT NULL,
    finished_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (store, order_id),
    FOREIGN KEY (store, order_id) REFERENCES baskrel_gift_cards.reservations
);

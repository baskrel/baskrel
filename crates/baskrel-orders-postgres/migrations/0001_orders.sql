CREATE SCHEMA baskrel_orders;
CREATE TABLE baskrel_orders.orders (
    order_id bigint PRIMARY KEY CHECK (order_id > 0),
    currency text NOT NULL CHECK (btrim(currency) <> ''),
    actor bigint NOT NULL CHECK (actor > 0),
    accepted_ms bigint NOT NULL CHECK (accepted_ms >= 0)
);

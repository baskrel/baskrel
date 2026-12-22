-- Pair an independently priced addition with its inventory revision.
-- Orders-only databases do not need to install the inventory schema.
CREATE TABLE baskrel_orders.increases (
    order_id bigint,
    revision bigint,
    request_key text NOT NULL,
    stock_revision bigint NOT NULL CHECK(stock_revision > 0),
    PRIMARY KEY(order_id,revision),
    FOREIGN KEY(order_id,revision) REFERENCES baskrel_orders.revisions,
    UNIQUE(request_key,stock_revision)
);

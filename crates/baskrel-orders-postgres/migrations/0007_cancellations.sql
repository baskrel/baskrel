-- Stores resolve the reservation from trusted allocations. Keep the original
-- receipt even if a later payment changes the order's current revision.
CREATE TABLE baskrel_orders.cancellations (
    order_id bigint PRIMARY KEY,
    revision bigint NOT NULL,
    request_key text NOT NULL UNIQUE,
    stock_revision bigint NOT NULL CHECK(stock_revision >= 0),
    expired boolean NOT NULL,
    FOREIGN KEY(order_id,revision) REFERENCES baskrel_orders.revisions
);

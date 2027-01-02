CREATE TABLE baskrel_orders.tax_places (
    order_id bigint,
    revision bigint,
    place text NOT NULL CHECK (place ~ '^[A-Za-z0-9._:-]{1,64}$'),
    PRIMARY KEY (order_id, revision),
    FOREIGN KEY (order_id, revision) REFERENCES baskrel_orders.quotes (order_id, revision)
);

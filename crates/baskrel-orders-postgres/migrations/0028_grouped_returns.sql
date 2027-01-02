-- One original basket target per return. Financial shares are derived from
-- immutable version-1 settlement; stock commands live in return_components.
CREATE TABLE baskrel_orders.grouped_returns (
    order_id bigint REFERENCES baskrel_orders.grouped_sales,
    revision bigint NOT NULL,
    target text NOT NULL,
    PRIMARY KEY (order_id, revision),
    FOREIGN KEY (order_id, revision) REFERENCES baskrel_orders.returns
);

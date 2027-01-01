-- JSON text preserves exact integer tokens, including scaled i128 amounts.
CREATE TABLE baskrel_orders.grouped_sales (
    order_id bigint PRIMARY KEY,
    revision bigint NOT NULL DEFAULT 0 CHECK (revision = 0),
    format integer NOT NULL CHECK (format = 1),
    inputs text NOT NULL,
    settlement text NOT NULL,
    FOREIGN KEY (order_id, revision) REFERENCES baskrel_orders.quotes
);

-- The first lines of the quote are contributions in basket order followed
-- by explicitly shared parents. Loose products have no entry here.
CREATE TABLE baskrel_orders.grouped_lines (
    order_id bigint REFERENCES baskrel_orders.grouped_sales,
    revision bigint NOT NULL DEFAULT 0 CHECK (revision = 0),
    line_id numeric(20,0) NOT NULL,
    PRIMARY KEY (order_id,line_id),
    FOREIGN KEY (order_id, revision, line_id) REFERENCES baskrel_orders.quote_lines(order_id, revision, line_id)
);

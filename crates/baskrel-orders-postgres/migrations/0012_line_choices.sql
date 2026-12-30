CREATE TABLE baskrel_orders.line_choices (
    order_id bigint,
    revision bigint,
    line_id numeric(20,0),
    purchase jsonb NOT NULL CHECK (jsonb_typeof(purchase) = 'object'),
    PRIMARY KEY (order_id, revision, line_id),
    FOREIGN KEY (order_id, revision, line_id)
        REFERENCES baskrel_orders.quote_lines (order_id, revision, line_id)
);

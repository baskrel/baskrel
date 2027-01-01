-- Only trusted, buyer-facing catalogue text captured with its introducing quote.
CREATE TABLE baskrel_orders.purchase_labels (
    order_id bigint,
    revision bigint,
    line_id numeric(20,0),
    name text NOT NULL CHECK (btrim(name) <> ''),
    variant text CHECK (btrim(variant) <> ''),
    PRIMARY KEY (order_id, revision, line_id),
    FOREIGN KEY (order_id, revision, line_id)
        REFERENCES baskrel_orders.quote_lines (order_id, revision, line_id)
);

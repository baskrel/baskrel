-- Only the transaction introducing a quote may attach catalogue evidence.
-- Set the default separately so legacy rows remain unknown.
ALTER TABLE baskrel_orders.quotes ADD COLUMN introduced_in xid8;
ALTER TABLE baskrel_orders.quotes ALTER COLUMN introduced_in SET DEFAULT pg_current_xact_id();

CREATE TABLE baskrel_orders.line_classifications (
    order_id bigint,
    revision bigint,
    line_id numeric(20,0),
    product_id bigint NOT NULL CHECK (product_id > 0),
    variant_id bigint NOT NULL CHECK (variant_id > 0),
    name text NOT NULL,
    sku text NOT NULL,
    primary_term bigint,
    categories jsonb NOT NULL CHECK (jsonb_typeof(categories) = 'array'),
    PRIMARY KEY (order_id, revision, line_id),
    FOREIGN KEY (order_id, revision, line_id)
        REFERENCES baskrel_orders.quote_lines (order_id, revision, line_id)
);

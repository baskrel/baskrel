-- Per-component durable receipts for atomic whole-bundle multi-component returns.
-- Orders-only databases do not need to install the inventory schema.
CREATE TABLE baskrel_orders.return_components (
    order_id bigint NOT NULL,
    revision bigint NOT NULL,
    request_key text NOT NULL,
    location_id bigint NOT NULL CHECK (location_id > 0),
    variant_id bigint NOT NULL CHECK (variant_id > 0),
    stock_revision bigint NOT NULL CHECK (stock_revision > 0),
    command_id bigint NOT NULL CHECK (command_id > 0),
    quantity_thousandths bigint NOT NULL CHECK (quantity_thousandths > 0),
    disposition text NOT NULL CHECK (disposition IN ('restock', 'discard', 'quarantine')),
    PRIMARY KEY (order_id, revision, location_id, variant_id),
    FOREIGN KEY (order_id, revision) REFERENCES baskrel_orders.returns (order_id, revision),
    UNIQUE (request_key, stock_revision),
    UNIQUE (request_key, command_id)
);

-- Marks quote lines that must always be returned through the whole-bundle path,
-- even when expanded to a single stock component (e.g. repeated slots).
CREATE TABLE baskrel_orders.line_bundles (
    order_id bigint NOT NULL,
    revision bigint NOT NULL,
    line_id numeric(20,0) NOT NULL CHECK (line_id BETWEEN 0 AND 18446744073709551615),
    PRIMARY KEY (order_id, revision, line_id),
    FOREIGN KEY (order_id, revision, line_id)
        REFERENCES baskrel_orders.quote_lines (order_id, revision, line_id)
);

-- Records an immutable bundle-classification declaration per quote revision,
-- including empty declarations for standalone-only quotes.
CREATE TABLE baskrel_orders.line_bundle_declarations (
    order_id bigint NOT NULL,
    revision bigint NOT NULL,
    PRIMARY KEY (order_id, revision),
    FOREIGN KEY (order_id, revision) REFERENCES baskrel_orders.quotes (order_id, revision)
);

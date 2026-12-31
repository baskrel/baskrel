-- Entirely deferred orders still own their claim, without an inventory hold.
CREATE TABLE baskrel_orders.promise_claims (
    order_id bigint PRIMARY KEY REFERENCES baskrel_orders.orders,
    request_key text NOT NULL UNIQUE CHECK (request_key ~ '[^[:space:]]'),
    channel text NOT NULL CHECK (channel ~ '[^[:space:]]'),
    expires_ms bigint NOT NULL CHECK (expires_ms > 0)
);

CREATE TABLE baskrel_orders.line_promises (
    order_id bigint REFERENCES baskrel_orders.promise_claims,
    revision bigint NOT NULL DEFAULT 0 CHECK (revision = 0),
    line_id numeric(20,0),
    location_id bigint NOT NULL,
    variant_id bigint NOT NULL,
    immediate bigint NOT NULL CHECK (immediate >= 0),
    deferred bigint NOT NULL CHECK (deferred >= 0),
    obligation text UNIQUE CHECK (obligation ~ '[^[:space:]]'),
    PRIMARY KEY (order_id, line_id),
    FOREIGN KEY (order_id, revision, line_id, location_id, variant_id)
        REFERENCES baskrel_orders.line_stock_components,
    CHECK (immediate > 0 OR deferred > 0),
    CHECK ((deferred > 0) = (obligation IS NOT NULL))
);

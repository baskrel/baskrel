-- Additive schema for channel-scoped backorder obligations and audited counter shortfalls.

CREATE TABLE baskrel_inventory.backorder_channels (
    location_id bigint,
    variant_id bigint,
    channel text CHECK (channel ~ '[^[:space:]]'),
    PRIMARY KEY (location_id, variant_id, channel),
    FOREIGN KEY (location_id, variant_id) REFERENCES baskrel_inventory.balances
);

CREATE TABLE baskrel_inventory.obligations (
    seq bigserial NOT NULL,
    request_key text CHECK (request_key ~ '[^[:space:]]'),
    location_id bigint,
    variant_id bigint,
    channel text NOT NULL CHECK (channel ~ '[^[:space:]]'),
    requested bigint NOT NULL CHECK (requested > 0),
    fulfilled bigint NOT NULL DEFAULT 0 CHECK (fulfilled >= 0),
    captured bigint NOT NULL DEFAULT 0 CHECK (captured >= 0 AND captured <= fulfilled),
    cancelled bigint NOT NULL DEFAULT 0 CHECK (cancelled >= 0),
    created_ms bigint NOT NULL CHECK (created_ms >= 0),
    PRIMARY KEY (request_key, location_id, variant_id),
    FOREIGN KEY (location_id, variant_id) REFERENCES baskrel_inventory.balances,
    CHECK (fulfilled + cancelled <= requested)
);

CREATE INDEX inventory_obligations_open_fifo
    ON baskrel_inventory.obligations (location_id, variant_id, seq)
    WHERE fulfilled + cancelled < requested;

CREATE INDEX inventory_obligations_uncaptured
    ON baskrel_inventory.obligations (location_id, variant_id)
    WHERE fulfilled > captured;

CREATE TABLE baskrel_inventory.restock_allocations (
    request_key text CHECK (request_key ~ '[^[:space:]]'),
    location_id bigint,
    variant_id bigint,
    restock bigint NOT NULL CHECK (restock > 0),
    recorded_ms bigint NOT NULL CHECK (recorded_ms >= 0),
    PRIMARY KEY (request_key, location_id, variant_id),
    FOREIGN KEY (location_id, variant_id) REFERENCES baskrel_inventory.balances
);

CREATE TABLE baskrel_inventory.obligation_events (
    event_key text CHECK (event_key ~ '[^[:space:]]'),
    location_id bigint,
    variant_id bigint,
    obligation_request_key text,
    kind text NOT NULL CHECK (kind IN ('allocate', 'cancel', 'capture')),
    quantity bigint NOT NULL CHECK (quantity > 0),
    recorded_ms bigint NOT NULL CHECK (recorded_ms >= 0),
    PRIMARY KEY (kind, event_key, location_id, variant_id, obligation_request_key),
    FOREIGN KEY (obligation_request_key, location_id, variant_id)
        REFERENCES baskrel_inventory.obligations (request_key, location_id, variant_id)
);

CREATE TABLE baskrel_inventory.counter_shortfalls (
    request_key text PRIMARY KEY REFERENCES baskrel_inventory.reservations,
    location_id bigint NOT NULL,
    variant_id bigint NOT NULL,
    reason text NOT NULL CHECK (reason ~ '[^[:space:]]'),
    found_delta bigint NOT NULL CHECK (found_delta >= 0),
    FOREIGN KEY (request_key, location_id, variant_id) REFERENCES baskrel_inventory.lines
);

CREATE TABLE baskrel_inventory.shortfall_counts (
    location_id bigint,
    variant_id bigint,
    request_key text CHECK (request_key ~ '[^[:space:]]'),
    expected bigint NOT NULL CHECK (expected >= 0),
    on_hand bigint NOT NULL CHECK (on_hand >= 0),
    reason text NOT NULL CHECK (reason ~ '[^[:space:]]'),
    recorded_ms bigint NOT NULL CHECK (recorded_ms >= 0),
    PRIMARY KEY (location_id, variant_id, request_key),
    FOREIGN KEY (location_id, variant_id) REFERENCES baskrel_inventory.balances,
    CHECK (on_hand >= expected)
);

CREATE OR REPLACE VIEW baskrel_inventory.stock_history AS
SELECT request_key,location_id,variant_id,kind,delta,NULL::bigint AS command
FROM baskrel_inventory.movements
UNION ALL
SELECT request_key,location_id,variant_id,kind,restock_delta AS delta,command
FROM baskrel_inventory.adjustments
WHERE restock_delta <> 0
UNION ALL
SELECT request_key,location_id,variant_id,kind,on_hand-expected AS delta,NULL::bigint AS command
FROM baskrel_inventory.counts
UNION ALL
SELECT request_key,location_id,variant_id,'shortfall_found'::text AS kind,on_hand-expected AS delta,NULL::bigint AS command
FROM baskrel_inventory.shortfall_counts
UNION ALL
SELECT obligation_request_key AS request_key,location_id,variant_id,'capture'::text AS kind,-quantity AS delta,NULL::bigint AS command
FROM baskrel_inventory.obligation_events
WHERE kind = 'capture';

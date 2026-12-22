-- Quantities and movement deltas use exact thousandths.
CREATE SCHEMA baskrel_inventory;

CREATE TABLE baskrel_inventory.balances (
    location_id bigint CHECK (location_id > 0),
    variant_id bigint CHECK (variant_id > 0),
    on_hand bigint NOT NULL CHECK (on_hand >= 0),
    blocked_channels text[] NOT NULL DEFAULT '{}' CHECK (array_position(blocked_channels, NULL) IS NULL),
    PRIMARY KEY (location_id, variant_id)
);

-- Milliseconds since the Unix epoch. A reservation expires at its deadline.
CREATE TABLE baskrel_inventory.reservations (
    request_key text PRIMARY KEY CHECK (request_key ~ '[^[:space:]]'),
    channel text NOT NULL CHECK (channel ~ '[^[:space:]]'),
    state text NOT NULL CHECK (state IN ('held','captured','released','expired','restocked')),
    expires_ms bigint NOT NULL,
    created_ms bigint NOT NULL CHECK (created_ms >= 0),
    CHECK (expires_ms > created_ms)
);

CREATE TABLE baskrel_inventory.lines (
    request_key text REFERENCES baskrel_inventory.reservations,
    location_id bigint,
    variant_id bigint,
    quantity bigint NOT NULL CHECK (quantity > 0),
    PRIMARY KEY (request_key, location_id, variant_id),
    FOREIGN KEY (location_id, variant_id) REFERENCES baskrel_inventory.balances
);

CREATE INDEX inventory_lines_by_balance
    ON baskrel_inventory.lines (location_id, variant_id, request_key);

CREATE TABLE baskrel_inventory.movements (
    request_key text,
    location_id bigint,
    variant_id bigint,
    kind text,
    delta bigint NOT NULL,
    PRIMARY KEY (request_key, location_id, variant_id, kind),
    FOREIGN KEY (request_key, location_id, variant_id) REFERENCES baskrel_inventory.lines,
    CHECK ((kind = 'capture' AND delta < 0) OR (kind = 'restock' AND delta > 0))
);


-- The initial lines stay immutable for request replay. All amounts are thousandths.
CREATE TABLE baskrel_inventory.adjustments (
    request_key text,
    revision bigint CHECK (revision > 0),
    command bigint NOT NULL CHECK (command > 0),
    location_id bigint NOT NULL,
    variant_id bigint NOT NULL,
    prior_state text NOT NULL,
    kind text NOT NULL,
    quantity bigint NOT NULL CHECK (quantity > 0),
    recorded_ms bigint NOT NULL CHECK (recorded_ms >= 0),
    -- Effects are determined by Rust when accepting the command.
    remaining_after bigint NOT NULL CHECK (remaining_after >= 0),
    quarantined bigint NOT NULL CHECK (quarantined BETWEEN 0 AND quantity),
    restock_delta bigint NOT NULL CHECK (restock_delta BETWEEN 0 AND quantity),
    blocks_reversal boolean NOT NULL,
    PRIMARY KEY (request_key, revision),
    UNIQUE (request_key, command),
    FOREIGN KEY (request_key, location_id, variant_id) REFERENCES baskrel_inventory.lines,
    CHECK (prior_state IN ('held','captured')),
    CHECK (kind IN ('release','missing','return'))
);

CREATE INDEX inventory_adjustments_by_line
    ON baskrel_inventory.adjustments (request_key,location_id,variant_id,revision DESC);
CREATE INDEX inventory_quarantines_by_balance
    ON baskrel_inventory.adjustments (location_id,variant_id) WHERE quarantined > 0;

CREATE VIEW baskrel_inventory.claim_lines AS
SELECT l.request_key,l.location_id,l.variant_id,l.quantity,
       COALESCE((SELECT remaining_after FROM baskrel_inventory.adjustments a
                 WHERE (a.request_key,a.location_id,a.variant_id)=(l.request_key,l.location_id,l.variant_id)
                 ORDER BY revision DESC LIMIT 1),l.quantity) AS remaining,
       COALESCE((SELECT sum(quarantined) FROM baskrel_inventory.adjustments a
                 WHERE (a.request_key,a.location_id,a.variant_id)=(l.request_key,l.location_id,l.variant_id)),0)::bigint AS quarantined
FROM baskrel_inventory.lines l;

CREATE VIEW baskrel_inventory.stock_history AS
SELECT request_key,location_id,variant_id,kind,delta,NULL::bigint AS command
FROM baskrel_inventory.movements
UNION ALL
SELECT request_key,location_id,variant_id,kind,restock_delta AS delta,command
FROM baskrel_inventory.adjustments
WHERE restock_delta <> 0;

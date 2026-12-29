-- Append-only. Opening loads and physical corrections, one row per stock key
-- and request. Balances created before this migration have no opening row.
CREATE TABLE baskrel_inventory.counts (
    location_id bigint,
    variant_id bigint,
    request_key text CHECK (request_key ~ '[^[:space:]]'),
    kind text NOT NULL,
    expected bigint NOT NULL CHECK (expected >= 0),
    on_hand bigint NOT NULL CHECK (on_hand >= 0),
    reason text,
    recorded_ms bigint NOT NULL CHECK (recorded_ms >= 0),
    PRIMARY KEY (location_id, variant_id, request_key),
    FOREIGN KEY (location_id, variant_id) REFERENCES baskrel_inventory.balances,
    CHECK ((kind = 'opening' AND expected = 0 AND reason IS NULL)
        OR (kind = 'correction' AND reason IS NOT NULL AND reason ~ '[^[:space:]]'))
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
FROM baskrel_inventory.counts;

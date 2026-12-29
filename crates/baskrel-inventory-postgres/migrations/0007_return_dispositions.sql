-- Optional return disposition on adjustments; NULL preserves legacy return rows.
ALTER TABLE baskrel_inventory.adjustments
    ADD COLUMN disposition text
    CHECK (disposition IS NULL OR disposition IN ('restock', 'discard', 'quarantine'));

ALTER TABLE baskrel_inventory.adjustments
    ADD CONSTRAINT adjustments_disposition_kind_check
    CHECK (disposition IS NULL OR kind = 'return');

CREATE OR REPLACE VIEW baskrel_inventory.stock_history AS
SELECT request_key,location_id,variant_id,kind,delta,NULL::bigint AS command
FROM baskrel_inventory.movements
UNION ALL
SELECT request_key,location_id,variant_id,
       CASE WHEN kind = 'return' AND disposition = 'quarantine'
            THEN 'return_quarantine'
            ELSE kind
       END AS kind,
       restock_delta AS delta,command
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

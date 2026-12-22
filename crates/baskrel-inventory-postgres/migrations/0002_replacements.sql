-- Quantity denotes the original request. A later stock key starts at zero.
ALTER TABLE baskrel_inventory.lines DROP CONSTRAINT lines_quantity_check;
ALTER TABLE baskrel_inventory.lines ADD CONSTRAINT lines_quantity_check CHECK(quantity >= 0);

-- The source is an ordinary missing or release adjustment. Both sides share
-- one command and revision. Rust supplies both resulting quantities.
CREATE TABLE baskrel_inventory.replacements (
    request_key text,
    revision bigint,
    location_id bigint NOT NULL,
    variant_id bigint NOT NULL,
    quantity bigint NOT NULL CHECK (quantity > 0),
    remaining_after bigint NOT NULL CHECK (remaining_after >= quantity),
    PRIMARY KEY (request_key, revision),
    FOREIGN KEY (request_key, revision) REFERENCES baskrel_inventory.adjustments,
    FOREIGN KEY (request_key, location_id, variant_id) REFERENCES baskrel_inventory.lines
);
CREATE INDEX replacements_by_line
    ON baskrel_inventory.replacements (request_key,location_id,variant_id,revision DESC);

CREATE OR REPLACE VIEW baskrel_inventory.claim_lines AS
SELECT l.request_key,l.location_id,l.variant_id,l.quantity,
       COALESCE((SELECT remaining_after FROM (
                    SELECT request_key,location_id,variant_id,revision,remaining_after
                    FROM baskrel_inventory.adjustments
                    UNION ALL
                    SELECT request_key,location_id,variant_id,revision,remaining_after
                    FROM baskrel_inventory.replacements
                 ) a WHERE (a.request_key,a.location_id,a.variant_id)=(l.request_key,l.location_id,l.variant_id)
                 ORDER BY revision DESC LIMIT 1),l.quantity) AS remaining,
       COALESCE((SELECT sum(quarantined) FROM baskrel_inventory.adjustments a
                 WHERE (a.request_key,a.location_id,a.variant_id)=(l.request_key,l.location_id,l.variant_id)),0)::bigint AS quarantined
FROM baskrel_inventory.lines l;

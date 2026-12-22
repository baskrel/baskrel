-- Batch projections can skip closed holds and elapsed deadlines.
CREATE INDEX inventory_reservations_by_deadline
    ON baskrel_inventory.reservations (state,expires_ms);

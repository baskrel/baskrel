-- A positive delta is one revision on one key. It has no replacement row.
ALTER TABLE baskrel_inventory.adjustments
    DROP CONSTRAINT adjustments_kind_check,
    ADD CONSTRAINT adjustments_kind_check
        CHECK (kind IN ('release','missing','return','increase'));

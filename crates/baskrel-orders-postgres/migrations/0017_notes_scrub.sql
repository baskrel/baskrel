ALTER TABLE baskrel_orders.notes
    ADD COLUMN scrubbed_at_ms bigint NULL
    CHECK (scrubbed_at_ms IS NULL OR scrubbed_at_ms >= 0);

ALTER TABLE baskrel_orders.notes
    ADD CONSTRAINT notes_scrubbed_body_check
    CHECK (scrubbed_at_ms IS NULL OR body = '[redacted]');

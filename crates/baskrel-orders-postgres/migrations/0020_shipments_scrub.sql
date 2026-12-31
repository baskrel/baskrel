ALTER TABLE baskrel_orders.shipments
    ADD COLUMN scrubbed_at_ms bigint NULL
    CHECK (scrubbed_at_ms IS NULL OR scrubbed_at_ms >= 0);

ALTER TABLE baskrel_orders.shipments
    ADD CONSTRAINT shipments_scrubbed_tracking_check
    CHECK (scrubbed_at_ms IS NULL OR tracking_number = '[redacted]');

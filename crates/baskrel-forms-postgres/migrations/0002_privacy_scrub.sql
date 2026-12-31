ALTER TABLE baskrel_forms.submissions
    ADD COLUMN scrubbed_at_ms bigint NULL
    CHECK (scrubbed_at_ms IS NULL OR scrubbed_at_ms >= 0);

ALTER TABLE baskrel_forms.submissions
    ADD CONSTRAINT submissions_scrubbed_payload_check
    CHECK (scrubbed_at_ms IS NULL OR payload_json = '{}'::jsonb);

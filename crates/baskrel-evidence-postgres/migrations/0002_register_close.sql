ALTER TABLE baskrel_evidence.records
    DROP CONSTRAINT records_kind_check,
    DROP CONSTRAINT records_event_key_check,
    ADD CONSTRAINT records_kind_check
        CHECK (kind IN ('close', 'credit', 'register_close', 'register_variance')),
    ADD CONSTRAINT records_event_key_check
        CHECK (octet_length(event_key) BETWEEN 1 AND 64);

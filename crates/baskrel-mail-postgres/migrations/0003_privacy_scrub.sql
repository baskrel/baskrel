ALTER TABLE baskrel_mail.outbox
    DROP CONSTRAINT outbox_check3;

ALTER TABLE baskrel_mail.outbox
    ADD CONSTRAINT outbox_scrubbed_check
    CHECK (
        scrubbed_at_ms IS NULL
        OR (
            status IN ('sent', 'suppressed', 'dead_letter')
            AND subject = '[redacted]'
            AND text_body IS NULL
            AND html_body IS NULL
            AND unsubscribe_url IS NULL
        )
    );

ALTER TABLE baskrel_mail.delivery_audit
    ADD COLUMN scrubbed_at_ms bigint NULL
    CHECK (scrubbed_at_ms IS NULL OR scrubbed_at_ms >= 0);

ALTER TABLE baskrel_mail.delivery_audit
    ADD CONSTRAINT delivery_audit_scrubbed_check
    CHECK (
        scrubbed_at_ms IS NULL
        OR (recipient = '[redacted]' AND subject_preview IS NULL)
    );

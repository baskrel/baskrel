ALTER TABLE baskrel_mail.outbox
    ADD COLUMN provider_accepted_at_ms bigint
    CHECK (provider_accepted_at_ms IS NULL OR provider_accepted_at_ms >= 0);

ALTER TABLE baskrel_mail.outbox
    ADD CONSTRAINT outbox_provider_accepted_at_status_check
    CHECK (status = 'sent' OR provider_accepted_at_ms IS NULL);

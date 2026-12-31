ALTER TABLE baskrel_marketing.consents
    ADD COLUMN scrubbed_at_ms bigint NULL
    CHECK (scrubbed_at_ms IS NULL OR scrubbed_at_ms >= 0);

ALTER TABLE baskrel_marketing.consents
    ADD CONSTRAINT consents_scrubbed_check
    CHECK (scrubbed_at_ms IS NULL OR (status = 'unsubscribed' AND email IS NULL));

ALTER TABLE baskrel_marketing.consent_events
    ADD COLUMN scrubbed_at_ms bigint NULL
    CHECK (scrubbed_at_ms IS NULL OR scrubbed_at_ms >= 0);

ALTER TABLE baskrel_marketing.consent_events
    DROP CONSTRAINT consent_events_check;

ALTER TABLE baskrel_marketing.consent_events
    ADD CONSTRAINT consent_events_email_scrubbed_check
    CHECK (
        (
            scrubbed_at_ms IS NOT NULL
            AND email IS NULL
        )
        OR (
            scrubbed_at_ms IS NULL
            AND (
                (
                    kind = 'opt_in'
                    AND email IS NOT NULL
                    AND octet_length(email) BETWEEN 3 AND 254
                    AND btrim(email) = email
                    AND email !~ '[[:space:][:cntrl:]]'
                )
                OR (
                    kind = 'unsubscribe'
                    AND (
                        email IS NULL
                        OR (
                            octet_length(email) BETWEEN 3 AND 254
                            AND btrim(email) = email
                            AND email !~ '[[:space:][:cntrl:]]'
                        )
                    )
                )
            )
        )
    );

ALTER TABLE baskrel_marketing.triggers
    ADD COLUMN scrubbed_at_ms bigint NULL
    CHECK (scrubbed_at_ms IS NULL OR scrubbed_at_ms >= 0);

ALTER TABLE baskrel_marketing.triggers
    ALTER COLUMN email DROP NOT NULL;

ALTER TABLE baskrel_marketing.triggers
    DROP CONSTRAINT triggers_email_check;

ALTER TABLE baskrel_marketing.triggers
    ADD CONSTRAINT triggers_email_scrubbed_check
    CHECK (
        (
            scrubbed_at_ms IS NULL
            AND email IS NOT NULL
            AND octet_length(email) BETWEEN 3 AND 254
            AND btrim(email) = email
            AND email !~ '[[:space:][:cntrl:]]'
        )
        OR (
            scrubbed_at_ms IS NOT NULL
            AND email IS NULL
        )
    );

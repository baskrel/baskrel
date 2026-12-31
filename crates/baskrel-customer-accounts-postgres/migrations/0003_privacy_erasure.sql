ALTER TABLE baskrel_customer_accounts.accounts
    ADD COLUMN erased_at_ms bigint NULL
    CHECK (erased_at_ms IS NULL OR erased_at_ms > 0);

ALTER TABLE baskrel_customer_accounts.accounts
    ADD CONSTRAINT accounts_erased_check
    CHECK (erased_at_ms IS NULL OR (blocked AND profile_json = '{}'::jsonb));

ALTER TABLE baskrel_customer_accounts.account_events
    DROP CONSTRAINT account_events_kind_check;

ALTER TABLE baskrel_customer_accounts.account_events
    ADD CONSTRAINT account_events_kind_check
    CHECK (
        kind IN (
            'registered',
            'approval_changed',
            'tier_changed',
            'profile_updated',
            'blocked',
            'unblocked',
            'personal_data_erased'
        )
    );

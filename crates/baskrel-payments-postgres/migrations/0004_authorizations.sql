-- Durable card authorizations, pending authorize/void operations, and capture links.

CREATE TABLE baskrel_payments.authorizations (
    authorization_id numeric(20,0) PRIMARY KEY REFERENCES baskrel_payments.identities(payment_id),
    order_id bigint NOT NULL CHECK (order_id > 0),
    account text NOT NULL CHECK (account ~ '[^[:space:]]'),
    currency text NOT NULL CHECK (currency ~ '[^[:space:]]'),
    authorized_minor bigint NOT NULL CHECK (authorized_minor > 0),
    order_gross_minor bigint NOT NULL CHECK (order_gross_minor >= 0),
    order_revision bigint NOT NULL CHECK (order_revision >= 0),
    provider_order_id text NOT NULL CHECK (
        provider_order_id <> ''
        AND lower(provider_order_id) <> 'null'
        AND position(':' IN provider_order_id) = 0
        AND provider_order_id !~ '[[:space:]]'
    ),
    provider_txn_number text NOT NULL CHECK (
        provider_txn_number <> ''
        AND lower(provider_txn_number) <> 'null'
        AND position(':' IN provider_txn_number) = 0
        AND provider_txn_number !~ '[[:space:]]'
    ),
    authorized_ms bigint NOT NULL CHECK (authorized_ms >= 0),
    expires_ms bigint NOT NULL CHECK (expires_ms > authorized_ms),
    status text NOT NULL CHECK (status IN ('open', 'captured', 'voided', 'expired')),
    captured_payment_id numeric(20,0) UNIQUE REFERENCES baskrel_payments.events(payment_id),
    captured_minor bigint CHECK (captured_minor IS NULL OR captured_minor > 0),
    voided_ms bigint CHECK (voided_ms IS NULL OR voided_ms >= 0),
    void_provider_txn_number text CHECK (
        void_provider_txn_number IS NULL
        OR (
            void_provider_txn_number <> ''
            AND lower(void_provider_txn_number) <> 'null'
            AND position(':' IN void_provider_txn_number) = 0
            AND void_provider_txn_number !~ '[[:space:]]'
        )
    ),
    UNIQUE (account, provider_order_id, provider_txn_number),
    CHECK ((status = 'captured') = (captured_payment_id IS NOT NULL)),
    CHECK ((status = 'captured') = (captured_minor IS NOT NULL)),
    CHECK ((status = 'voided') = (voided_ms IS NOT NULL)),
    CHECK (void_provider_txn_number IS NULL OR status = 'voided'),
    CHECK (void_provider_txn_number IS NULL OR void_provider_txn_number <> provider_txn_number)
);

CREATE INDEX open_authorizations_by_account_expiry
    ON baskrel_payments.authorizations(account, expires_ms, authorization_id)
    WHERE status = 'open';

CREATE TABLE baskrel_payments.authorization_captures (
    payment_id numeric(20,0) PRIMARY KEY REFERENCES baskrel_payments.attempts(payment_id),
    authorization_id numeric(20,0) NOT NULL REFERENCES baskrel_payments.authorizations(authorization_id)
);

CREATE INDEX authorization_captures_by_auth
    ON baskrel_payments.authorization_captures(authorization_id);

CREATE TABLE baskrel_payments.authorization_operations (
    operation_id numeric(20,0) PRIMARY KEY REFERENCES baskrel_payments.identities(payment_id),
    kind text NOT NULL CHECK (kind IN ('authorize', 'void')),
    order_id bigint NOT NULL CHECK (order_id > 0),
    authorization_id numeric(20,0) REFERENCES baskrel_payments.authorizations(authorization_id),
    account text NOT NULL CHECK (account ~ '[^[:space:]]'),
    currency text NOT NULL CHECK (currency ~ '[^[:space:]]'),
    amount_minor bigint NOT NULL CHECK (amount_minor > 0),
    order_gross_minor bigint CHECK (order_gross_minor IS NULL OR order_gross_minor >= 0),
    order_revision bigint CHECK (order_revision IS NULL OR order_revision >= 0),
    provider_order_id text NOT NULL CHECK (
        provider_order_id <> ''
        AND lower(provider_order_id) <> 'null'
        AND position(':' IN provider_order_id) = 0
        AND provider_order_id !~ '[[:space:]]'
    ),
    requested_ms bigint NOT NULL CHECK (requested_ms >= 0),
    expires_ms bigint,
    status text NOT NULL CHECK (status IN ('pending', 'approved', 'declined')),
    occurred_ms bigint CHECK (occurred_ms IS NULL OR occurred_ms >= 0),
    decline_code text,
    provider_txn_number text CHECK (
        provider_txn_number IS NULL
        OR (
            provider_txn_number <> ''
            AND lower(provider_txn_number) <> 'null'
            AND position(':' IN provider_txn_number) = 0
            AND provider_txn_number !~ '[[:space:]]'
        )
    ),
    inquiry_attempts integer NOT NULL DEFAULT 0 CHECK (inquiry_attempts >= 0),
    last_inquired_ms bigint CHECK (last_inquired_ms IS NULL OR last_inquired_ms >= 0),
    CHECK ((kind = 'void') = (authorization_id IS NOT NULL)),
    CHECK ((kind = 'authorize') = (expires_ms IS NOT NULL)),
    CHECK ((kind = 'authorize') = (order_gross_minor IS NOT NULL)),
    CHECK ((kind = 'authorize') = (order_revision IS NOT NULL)),
    CHECK (expires_ms IS NULL OR expires_ms > requested_ms),
    CHECK ((status = 'pending') = (occurred_ms IS NULL)),
    CHECK (decline_code IS NULL OR status = 'declined'),
    CHECK ((status = 'approved') = (provider_txn_number IS NOT NULL))
);

CREATE TABLE baskrel_payments.attempt_inquiries (
    payment_id numeric(20,0) PRIMARY KEY REFERENCES baskrel_payments.attempts(payment_id),
    requested_ms bigint NOT NULL CHECK (requested_ms >= 0),
    inquiry_attempts integer NOT NULL DEFAULT 0 CHECK (inquiry_attempts >= 0),
    last_inquired_ms bigint CHECK (last_inquired_ms IS NULL OR last_inquired_ms >= 0)
);

CREATE UNIQUE INDEX one_pending_void_per_auth
    ON baskrel_payments.authorization_operations(authorization_id)
    WHERE kind = 'void' AND status = 'pending';

CREATE UNIQUE INDEX one_pending_authorize_per_order_account
    ON baskrel_payments.authorization_operations(order_id, account)
    WHERE kind = 'authorize' AND status = 'pending';

CREATE INDEX pending_auth_ops_by_account
    ON baskrel_payments.authorization_operations(account, operation_id)
    WHERE status = 'pending';

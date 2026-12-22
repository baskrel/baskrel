CREATE TABLE baskrel_customer.handoffs (
    key_hash bytea PRIMARY KEY CHECK (octet_length(key_hash) = 32),
    grant_id bigint NOT NULL REFERENCES baskrel_customer.grants(id) ON DELETE CASCADE,
    scope text NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    issued_ms bigint NOT NULL,
    expires_ms bigint NOT NULL CHECK (expires_ms > issued_ms)
);
CREATE INDEX handoffs_by_grant ON baskrel_customer.handoffs(grant_id);
CREATE INDEX handoffs_expiration ON baskrel_customer.handoffs(expires_ms);

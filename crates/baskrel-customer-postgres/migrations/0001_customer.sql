CREATE SCHEMA baskrel_customer;
CREATE TABLE baskrel_customer.grants (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    store bigint NOT NULL CHECK (store > 0),
    account bigint NOT NULL CHECK (account > 0),
    customer bigint NOT NULL CHECK (customer > 0),
    revision bigint NOT NULL CHECK (revision > 0),
    company bigint CHECK (company > 0),
    membership bigint CHECK (membership > 0),
    CHECK ((company IS NULL) = (membership IS NULL)),
    client bigint NOT NULL CHECK (client > 0),
    registration bytea NOT NULL CHECK (octet_length(registration)=32),
    scope text NOT NULL,
    proof bigint NOT NULL CHECK (proof > 0),
    UNIQUE(store,proof),
    request_hash bytea NOT NULL,
    code_hash bytea NOT NULL UNIQUE,
    challenge bytea NOT NULL,
    issued_ms bigint NOT NULL,
    code_until_ms bigint NOT NULL,
    expires_ms bigint NOT NULL,
    token_hash bytea UNIQUE,
    redeemed_ms bigint,
    revoked_ms bigint
);
CREATE INDEX customer_consent ON baskrel_customer.grants(store,account,customer) WHERE revoked_ms IS NULL;

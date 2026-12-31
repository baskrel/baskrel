-- Keep activation on the authority so a missing policy cannot select legacy rules.
ALTER TABLE baskrel_access.authorities ADD COLUMN policy_digest bytea
    CHECK (octet_length(policy_digest) = 32);
CREATE TABLE baskrel_access.policies (
    store bigint PRIMARY KEY REFERENCES baskrel_access.authorities,
    revision bigint NOT NULL CHECK (revision > 0),
    owner bigint NOT NULL CHECK (owner >= 0),
    ask bigint[] NOT NULL,
    passkey bigint[] NOT NULL
);

-- Routine commands have no challenge. Existing receipts keep their exact terms.
ALTER TABLE baskrel_access.receipts
    ALTER COLUMN challenge DROP NOT NULL,
    ADD COLUMN independent boolean NOT NULL DEFAULT true;
ALTER TABLE baskrel_access.receipts ALTER COLUMN independent SET DEFAULT false;
CREATE TABLE baskrel_access.requests (
    store bigint REFERENCES baskrel_access.authorities,
    key_digest bytea CHECK (octet_length(key_digest) = 32),
    session bigint NOT NULL,
    person bigint NOT NULL,
    profile bigint NOT NULL,
    client bigint NOT NULL,
    revision bigint NOT NULL,
    fingerprint bytea NOT NULL CHECK (octet_length(fingerprint) = 32),
    command numeric(20,0) NOT NULL,
    expires_ms bigint NOT NULL,
    terms_digest bytea CHECK (octet_length(terms_digest) = 32),
    rpc_digests bytea[] NOT NULL DEFAULT '{}' CHECK (cardinality(rpc_digests) <= 64),
    state text NOT NULL CHECK (state IN ('pending','completed','closed')),
    PRIMARY KEY (store,key_digest),
    UNIQUE (store,command)
);
CREATE INDEX pending_requests ON baskrel_access.requests (store) WHERE state='pending';

CREATE TABLE baskrel_access.policy_audit (
    store bigint REFERENCES baskrel_access.authorities,
    revision bigint,
    person bigint NOT NULL,
    client bigint NOT NULL,
    at_ms bigint NOT NULL,
    action bigint NOT NULL,
    old_tier text NOT NULL,
    new_tier text NOT NULL,
    PRIMARY KEY (store,revision)
);

-- Authority proposals become visible when run saves its snapshot. Bind to
-- their exact terms, and resolve approved results from receipts after consumption.
CREATE TABLE baskrel_access.reviews (
    store bigint REFERENCES baskrel_access.authorities,
    challenge bigint,
    session bigint NOT NULL,
    revision bigint NOT NULL,
    expires_ms bigint NOT NULL,
    name text NOT NULL,
    fingerprint bytea NOT NULL,
    rpc_digest bytea NOT NULL,
    reference text NOT NULL,
    reviewer text,
    is_write boolean NOT NULL,
    terms_digest bytea NOT NULL,
    mutation numeric(20,0),
    staged bytea,
    approved boolean NOT NULL DEFAULT false,
    PRIMARY KEY (store,challenge),
    UNIQUE (store,reference),
    UNIQUE (store,reviewer),
    UNIQUE (store,mutation),
    CHECK (reference <> reviewer),
    CHECK ((mutation IS NULL) = (staged IS NULL)),
    FOREIGN KEY (store,mutation) REFERENCES baskrel_access.requests(store,command)
);

CREATE SCHEMA baskrel_passkeys;
CREATE TABLE baskrel_passkeys.ceremony_clocks (
    store bigint PRIMARY KEY,
    last_ms bigint NOT NULL
);
CREATE TABLE baskrel_passkeys.ceremonies (
    digest bytea PRIMARY KEY CHECK (octet_length(digest) = 32),
    store bigint NOT NULL REFERENCES baskrel_passkeys.ceremony_clocks,
    person bigint NOT NULL,
    expires_ms bigint NOT NULL,
    state bytea NOT NULL CHECK (octet_length(state) BETWEEN 1 AND 131072)
);
CREATE INDEX ceremony_expiry ON baskrel_passkeys.ceremonies(store, expires_ms);
CREATE TABLE baskrel_passkeys.issuance_counts (
    store bigint REFERENCES baskrel_passkeys.ceremony_clocks,
    person bigint,
    minute bigint NOT NULL,
    issued integer NOT NULL CHECK (issued > 0),
    PRIMARY KEY (store, person)
);

CREATE TABLE baskrel_passkeys.accounts (
    store bigint,
    person bigint,
    state bytea NOT NULL,
    PRIMARY KEY (store, person)
);

-- Preserve opaque tombstones after revocation, including full account reset.
CREATE TABLE baskrel_passkeys.issued (
    rp text,
    digest bytea CHECK (octet_length(digest) = 32),
    PRIMARY KEY (rp, digest)
);

CREATE SCHEMA baskrel_previews;

CREATE TABLE baskrel_previews.documents (
    digest bytea PRIMARY KEY CHECK (octet_length(digest) = 32),
    store bigint NOT NULL,
    epoch bytea NOT NULL CHECK (octet_length(epoch) = 16),
    session_id bigint NOT NULL,
    permissions bigint[] NOT NULL CHECK (cardinality(permissions) BETWEEN 1 AND 64),
    issued_ms bigint NOT NULL,
    expires_ms bigint NOT NULL CHECK (expires_ms > issued_ms),
    kind text NOT NULL,
    body bytea NOT NULL
);

CREATE INDEX documents_by_store ON baskrel_previews.documents (store, expires_ms);
CREATE INDEX documents_by_expiry ON baskrel_previews.documents (expires_ms);

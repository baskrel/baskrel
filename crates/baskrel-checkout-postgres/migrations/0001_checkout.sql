CREATE SCHEMA baskrel_checkout;
CREATE SEQUENCE baskrel_checkout.revisions AS bigint;
CREATE TABLE baskrel_checkout.sessions (
    digest bytea PRIMARY KEY CHECK (octet_length(digest) = 32),
    namespace bytea NOT NULL CHECK (octet_length(namespace) = 32),
    revision bigint NOT NULL DEFAULT nextval('baskrel_checkout.revisions') CHECK (revision > 0),
    payload bytea NOT NULL CHECK (octet_length(payload) BETWEEN 1 AND 1048576),
    expires_at timestamptz NOT NULL
);
CREATE INDEX sessions_expiry ON baskrel_checkout.sessions(expires_at);
CREATE INDEX sessions_namespace ON baskrel_checkout.sessions(namespace,expires_at);

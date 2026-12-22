CREATE SCHEMA baskrel_oauth;
-- Session rows may be created later in the same authority transaction.
CREATE TABLE baskrel_oauth.families (
    code bytea PRIMARY KEY,
    store bigint NOT NULL,
    epoch bytea NOT NULL,
    session_id bigint NOT NULL,
    person bigint NOT NULL,
    profile bigint,
    client bigint NOT NULL,
    issuer text NOT NULL,
    resource text NOT NULL,
    redirect bytea NOT NULL,
    pkce bytea NOT NULL,
    expires_ms bigint NOT NULL,
    bearer bytea UNIQUE,
    access_end bigint,
    refresh bytea UNIQUE,
    UNIQUE (store,epoch,session_id)
);
CREATE INDEX family_expiry ON baskrel_oauth.families(store,expires_ms);
CREATE TABLE baskrel_oauth.spent (
    digest bytea PRIMARY KEY,
    code bytea NOT NULL REFERENCES baskrel_oauth.families
);
CREATE INDEX family_history ON baskrel_oauth.spent(code);

-- A random correlation key independent of credentials, their digests and staff identity.
ALTER TABLE baskrel_oauth.families
    ADD COLUMN family_ref uuid NOT NULL DEFAULT gen_random_uuid() UNIQUE;

CREATE TABLE baskrel_oauth.revocations (
    family_ref uuid PRIMARY KEY,
    store bigint NOT NULL,
    client bigint NOT NULL,
    at_ms bigint NOT NULL,
    reason text NOT NULL
);
CREATE INDEX revocations_by_store ON baskrel_oauth.revocations(store,at_ms);
REVOKE ALL ON baskrel_oauth.revocations FROM PUBLIC;

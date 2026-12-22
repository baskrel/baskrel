CREATE SCHEMA baskrel_access;
-- The authority row serializes all staff decisions in this store.
CREATE TABLE baskrel_access.authorities (
    store bigint PRIMARY KEY,
    epoch bytea UNIQUE NOT NULL CHECK (octet_length(epoch) = 16),
    serial bigint NOT NULL,
    last_ms bigint NOT NULL,
    audit_capacity bigint NOT NULL,
    attempts_per_minute bigint NOT NULL,
    sessions_per_store bigint NOT NULL,
    sessions_per_person bigint NOT NULL,
    pending_per_store bigint NOT NULL,
    pending_per_person bigint NOT NULL
);
CREATE TABLE baskrel_access.profiles (
    store bigint REFERENCES baskrel_access.authorities,
    profile bigint,
    grants bigint[] NOT NULL,
    PRIMARY KEY (store, profile)
);
CREATE TABLE baskrel_access.assignments (
    store bigint,
    person bigint,
    profile bigint,
    PRIMARY KEY (store, person, profile),
    FOREIGN KEY (store,profile) REFERENCES baskrel_access.profiles
);
CREATE TABLE baskrel_access.sessions (
    store bigint,
    serial bigint,
    person bigint NOT NULL,
    profile bigint NOT NULL,
    client bigint NOT NULL,
    expires_ms bigint NOT NULL,
    PRIMARY KEY (store,serial),
    FOREIGN KEY (store,person,profile) REFERENCES baskrel_access.assignments
);
CREATE TABLE baskrel_access.pending (
    store bigint,
    serial bigint,
    session bigint NOT NULL,
    expires_ms bigint NOT NULL,
    kind text NOT NULL,
    profile bigint,
    person bigint,
    grants bigint[],
    terms bytea,
    PRIMARY KEY (store,serial),
    FOREIGN KEY (store,session) REFERENCES baskrel_access.sessions
);
CREATE TABLE baskrel_access.attempts (
    store bigint REFERENCES baskrel_access.authorities,
    person bigint,
    attempts bigint NOT NULL,
    PRIMARY KEY (store,person)
);
-- Historical evidence survives session cleanup. Never store proof material.
CREATE TABLE baskrel_access.receipts (
    store bigint REFERENCES baskrel_access.authorities,
    command numeric(20,0),
    challenge bigint NOT NULL,
    session bigint NOT NULL,
    at_ms bigint NOT NULL,
    terms bytea NOT NULL,
    PRIMARY KEY (store,command),
    UNIQUE (store,challenge)
);
CREATE TABLE baskrel_access.audit (
    event bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    store bigint NOT NULL REFERENCES baskrel_access.authorities,
    person numeric(20,0) NOT NULL,
    profile numeric(20,0) NOT NULL,
    client numeric(20,0) NOT NULL,
    at_ms bigint NOT NULL,
    stage text NOT NULL,
    operation text NOT NULL,
    target numeric(20,0),
    target_profile numeric(20,0),
    challenge numeric(20,0),
    outcome text NOT NULL
);

CREATE SCHEMA baskrel_evidence;

CREATE TABLE baskrel_evidence.records (
    store_id bigint NOT NULL CHECK (store_id > 0),
    kind text COLLATE "C" NOT NULL CHECK (kind IN ('close', 'credit')),
    subject text COLLATE "C" NOT NULL CHECK (octet_length(subject) BETWEEN 1 AND 128),
    event_key text COLLATE "C" NOT NULL CHECK (octet_length(event_key) BETWEEN 1 AND 19),
    actor bigint NOT NULL CHECK (actor > 0),
    at_ms bigint NOT NULL CHECK (at_ms > 0),
    facts bytea NOT NULL CHECK (octet_length(facts) BETWEEN 1 AND 16777216),
    document bytea NOT NULL CHECK (octet_length(document) BETWEEN 1 AND 16777216),
    checksum bytea NOT NULL CHECK (octet_length(checksum) = 32),
    PRIMARY KEY (store_id,kind,subject,event_key)
);

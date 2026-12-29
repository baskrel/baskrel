CREATE SCHEMA baskrel_sequences;

CREATE TABLE baskrel_sequences.counters (
    store_id bigint NOT NULL CHECK (store_id > 0),
    sequence_name text COLLATE "C" NOT NULL CHECK (octet_length(sequence_name) BETWEEN 1 AND 128),
    prefix text COLLATE "C" NOT NULL CHECK (octet_length(prefix) <= 64),
    min_width smallint NOT NULL CHECK (min_width BETWEEN 0 AND 18),
    start_at bigint NOT NULL CHECK (start_at > 0 AND start_at < 9223372036854775807),
    next_value bigint NOT NULL CHECK (next_value >= start_at),
    PRIMARY KEY (store_id, sequence_name)
);

CREATE TABLE baskrel_sequences.allocations (
    store_id bigint NOT NULL CHECK (store_id > 0),
    sequence_name text COLLATE "C" NOT NULL CHECK (octet_length(sequence_name) BETWEEN 1 AND 128),
    request_key text COLLATE "C" NOT NULL CHECK (octet_length(request_key) BETWEEN 1 AND 256),
    allocated_value bigint NOT NULL CHECK (allocated_value > 0),
    formatted text COLLATE "C" NOT NULL CHECK (octet_length(formatted) BETWEEN 1 AND 128),
    PRIMARY KEY (store_id, sequence_name, request_key),
    UNIQUE (store_id, sequence_name, allocated_value),
    FOREIGN KEY (store_id, sequence_name)
        REFERENCES baskrel_sequences.counters (store_id, sequence_name)
);

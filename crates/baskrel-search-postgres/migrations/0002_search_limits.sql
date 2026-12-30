CREATE TABLE baskrel_search.search_limits (
    singleton boolean PRIMARY KEY CHECK (singleton),
    max_concurrent integer NOT NULL CHECK (max_concurrent > 0),
    statement_timeout_ms integer NOT NULL CHECK (statement_timeout_ms > 0),
    revision bigint NOT NULL CHECK (revision > 0)
);

INSERT INTO baskrel_search.search_limits (singleton, max_concurrent, statement_timeout_ms, revision)
VALUES (true, 2, 250, 1);

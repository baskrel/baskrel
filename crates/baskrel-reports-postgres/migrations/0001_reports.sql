CREATE SCHEMA baskrel_reports;

CREATE TABLE baskrel_reports.revisions (
    store bigint NOT NULL CHECK (store > 0),
    report_key text COLLATE "C" NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    actor bigint NOT NULL CHECK (actor > 0),
    at_ms bigint NOT NULL,
    definition json NOT NULL,
    PRIMARY KEY (store, report_key, revision)
);

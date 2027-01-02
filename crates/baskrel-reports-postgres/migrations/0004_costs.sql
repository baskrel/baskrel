-- Each stream names a variant standard or a particular quote line.
CREATE TABLE baskrel_reports.cost_edits (
    store bigint NOT NULL CHECK (store > 0),
    stream text NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    request bigint NOT NULL CHECK (request > 0),
    actor bigint NOT NULL CHECK (actor > 0),
    amount bigint NOT NULL CHECK (amount >= 0),
    currency text NOT NULL,
    unit text NOT NULL,
    reason text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    PRIMARY KEY (store, stream, revision),
    UNIQUE (store, stream, request)
);

-- Keep the reports adapter installable without the optional order schema.
CREATE TABLE baskrel_reports.sale_costs (
    store bigint NOT NULL,
    order_id bigint NOT NULL,
    revision bigint NOT NULL,
    line_id numeric(20,0) NOT NULL,
    variant bigint NOT NULL,
    currency text NOT NULL,
    unit text NOT NULL,
    standard_revision bigint,
    amount bigint CHECK (amount >= 0),
    CHECK ((standard_revision IS NULL) = (amount IS NULL)),
    PRIMARY KEY (store, order_id, revision, line_id)
);

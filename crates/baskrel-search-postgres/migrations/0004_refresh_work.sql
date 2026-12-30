CREATE TABLE baskrel_search.refresh_work (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    store bigint NOT NULL CHECK (store > 0),
    channel text NOT NULL CHECK (octet_length(channel) BETWEEN 1 AND 128),
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    product bigint NOT NULL CHECK (product > 0),
    withdrawal boolean NOT NULL,
    variant bigint CHECK (variant IS NULL OR (variant > 0 AND NOT withdrawal)),
    created_at_ms bigint NOT NULL DEFAULT floor(extract(epoch FROM clock_timestamp()) * 1000)
);

CREATE INDEX pending_withdrawals ON baskrel_search.refresh_work
    (store, channel, currency, product) WHERE withdrawal;

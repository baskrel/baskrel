-- No registration yet means the original build 1.
CREATE TABLE baskrel_search.search_builds (
    store bigint NOT NULL CHECK (store > 0),
    channel text NOT NULL CHECK (octet_length(channel) BETWEEN 1 AND 128),
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    live bigint NOT NULL DEFAULT 1 CHECK (live > 0),
    staging bigint CHECK (staging > live),
    scan_complete boolean NOT NULL DEFAULT false CHECK (NOT scan_complete OR staging IS NOT NULL),
    PRIMARY KEY (store, channel, currency)
);

-- A scan of current source records may omit old withdrawals entirely.
CREATE TABLE baskrel_search.product_generations (
    store bigint NOT NULL CHECK (store > 0),
    channel text NOT NULL CHECK (octet_length(channel) BETWEEN 1 AND 128),
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    product bigint NOT NULL CHECK (product > 0),
    generation bigint NOT NULL CHECK (generation > 0),
    withdrawn boolean NOT NULL,
    PRIMARY KEY (store, channel, currency, product)
);

INSERT INTO baskrel_search.product_generations (store, channel, currency, product, generation, withdrawn)
SELECT store, channel, currency, product, generation, deleted
FROM baskrel_search.product_revisions WHERE build = 1;

CREATE INDEX refresh_by_context ON baskrel_search.refresh_work (store, channel, currency, created_at_ms);

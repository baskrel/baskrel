-- Keep the generation even when there is no live product.
CREATE TABLE baskrel_search.product_revisions (
    store bigint NOT NULL CHECK (store > 0),
    channel text NOT NULL CHECK (octet_length(channel) BETWEEN 1 AND 128),
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    build bigint NOT NULL CHECK (build > 0),
    product bigint NOT NULL CHECK (product > 0),
    generation bigint NOT NULL CHECK (generation > 0),
    deleted boolean NOT NULL,
    PRIMARY KEY (store, channel, currency, build, product)
);

CREATE TABLE baskrel_search.products (
    store bigint NOT NULL,
    channel text NOT NULL,
    currency text NOT NULL,
    build bigint NOT NULL,
    product bigint NOT NULL,
    generation bigint NOT NULL CHECK (generation > 0),
    title text NOT NULL,
    representative_variant bigint CHECK (representative_variant > 0),
    sku text,
    price_cents bigint CHECK (price_cents >= 0),
    availability text CHECK (availability IN ('in_stock','out_of_stock','backorder')),
    availability_buckets text[] NOT NULL DEFAULT '{}',
    attributes jsonb NOT NULL DEFAULT '{}',
    categories text[] NOT NULL,
    tags text[] NOT NULL,
    updated_at_ms bigint NOT NULL,
    dictionary text NOT NULL,
    normalized_text text NOT NULL,
    trigrams text[] NOT NULL,
    search_vector tsvector NOT NULL,
    PRIMARY KEY (store, channel, currency, build, product),
    FOREIGN KEY (store, channel, currency, build, product)
        REFERENCES baskrel_search.product_revisions
);

CREATE INDEX products_categories ON baskrel_search.products USING gin (categories);
CREATE INDEX products_tags ON baskrel_search.products USING gin (tags);
CREATE INDEX products_vector ON baskrel_search.products USING gin (search_vector);
CREATE INDEX products_trigrams ON baskrel_search.products USING gin (trigrams);

CREATE TABLE baskrel_search.offers (
    store bigint NOT NULL,
    channel text NOT NULL,
    currency text NOT NULL,
    build bigint NOT NULL,
    product bigint NOT NULL,
    variant bigint NOT NULL CHECK (variant > 0),
    sku text,
    title text NOT NULL,
    price_cents bigint CHECK (price_cents >= 0),
    availability text NOT NULL CHECK (availability IN ('in_stock','out_of_stock','backorder')),
    updated_at_ms bigint NOT NULL,
    attributes jsonb NOT NULL,
    choice_text jsonb NOT NULL DEFAULT '{}',
    ordinary_text text NOT NULL,
    ordinary_vector tsvector NOT NULL,
    normalized_text text NOT NULL,
    trigrams text[] NOT NULL,
    search_vector tsvector NOT NULL,
    PRIMARY KEY (store, channel, currency, build, product, variant),
    UNIQUE (store, channel, currency, build, variant),
    FOREIGN KEY (store, channel, currency, build, product)
        REFERENCES baskrel_search.products ON DELETE CASCADE
);

CREATE INDEX offers_vector ON baskrel_search.offers USING gin (search_vector);
CREATE INDEX offers_trigrams ON baskrel_search.offers USING gin (trigrams);
CREATE INDEX offers_attributes ON baskrel_search.offers USING gin (attributes jsonb_path_ops);

CREATE TABLE baskrel_search.offer_groups (
    store bigint NOT NULL,
    channel text NOT NULL,
    currency text NOT NULL,
    build bigint NOT NULL,
    product bigint NOT NULL,
    variant bigint NOT NULL,
    ordinal integer NOT NULL CHECK (ordinal > 0),
    attributes jsonb NOT NULL,
    PRIMARY KEY (store, channel, currency, build, product, variant, ordinal),
    FOREIGN KEY (store, channel, currency, build, product, variant)
        REFERENCES baskrel_search.offers ON DELETE CASCADE
);

CREATE INDEX offer_groups_attributes ON baskrel_search.offer_groups USING gin (attributes jsonb_path_ops);

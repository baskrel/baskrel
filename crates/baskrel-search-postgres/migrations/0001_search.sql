CREATE SCHEMA baskrel_search;

CREATE TABLE baskrel_search.documents (
    store bigint NOT NULL CHECK (store > 0),
    doc_id bigint NOT NULL CHECK (doc_id > 0),
    revision bigint NOT NULL CHECK (revision > 0),
    sku text NULL CHECK (sku IS NULL OR octet_length(sku) BETWEEN 1 AND 128),
    title text NOT NULL CHECK (octet_length(title) BETWEEN 1 AND 512),
    body text NOT NULL CHECK (octet_length(body) <= 32768),
    visibility text NOT NULL CHECK (visibility IN ('public', 'hidden', 'archived')),
    availability text NOT NULL CHECK (availability IN ('in_stock', 'out_of_stock', 'backorder')),
    price_cents bigint NULL CHECK (price_cents IS NULL OR price_cents >= 0),
    currency text NULL CHECK (currency IS NULL OR (octet_length(currency) = 3 AND currency ~ '^[A-Z]{3}$')),
    categories text[] NOT NULL DEFAULT '{}'::text[],
    tags text[] NOT NULL DEFAULT '{}'::text[],
    normalized_text text NOT NULL,
    trigrams text[] NOT NULL DEFAULT '{}'::text[],
    dictionary text NOT NULL,
    search_vector tsvector NOT NULL,
    updated_at_ms bigint NOT NULL,
    PRIMARY KEY (store, doc_id),
    CHECK ((price_cents IS NULL) = (currency IS NULL))
);

CREATE INDEX documents_store_vis_updated_idx
    ON baskrel_search.documents (store, visibility, updated_at_ms DESC, doc_id ASC);

CREATE INDEX documents_store_vis_price_idx
    ON baskrel_search.documents (store, visibility, currency, price_cents, doc_id);

CREATE INDEX documents_search_vector_gin_idx
    ON baskrel_search.documents USING gin (search_vector);

CREATE INDEX documents_trigrams_gin_idx
    ON baskrel_search.documents USING gin (trigrams);

CREATE INDEX documents_categories_gin_idx
    ON baskrel_search.documents USING gin (categories);

CREATE INDEX documents_tags_gin_idx
    ON baskrel_search.documents USING gin (tags);

CREATE TABLE baskrel_search.document_attributes (
    store bigint NOT NULL CHECK (store > 0),
    doc_id bigint NOT NULL CHECK (doc_id > 0),
    attr_key text NOT NULL CHECK (octet_length(attr_key) BETWEEN 1 AND 64),
    attr_value text NOT NULL CHECK (octet_length(attr_value) BETWEEN 1 AND 128),
    PRIMARY KEY (store, doc_id, attr_key, attr_value),
    FOREIGN KEY (store, doc_id)
        REFERENCES baskrel_search.documents (store, doc_id)
        ON DELETE CASCADE
);

CREATE INDEX document_attributes_store_key_value_idx
    ON baskrel_search.document_attributes (store, attr_key, attr_value, doc_id);

CREATE TABLE baskrel_search.document_revisions (
    store bigint NOT NULL CHECK (store > 0),
    doc_id bigint NOT NULL CHECK (doc_id > 0),
    revision bigint NOT NULL CHECK (revision > 0),
    deleted boolean NOT NULL DEFAULT false,
    updated_at_ms bigint NOT NULL,
    PRIMARY KEY (store, doc_id)
);

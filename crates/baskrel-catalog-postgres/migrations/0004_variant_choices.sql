CREATE TABLE baskrel_catalog.variant_choices (
    store bigint NOT NULL,
    product_id bigint NOT NULL,
    attributes jsonb NOT NULL CHECK (jsonb_typeof(attributes) = 'array'),
    variants jsonb NOT NULL CHECK (jsonb_typeof(variants) = 'array'),
    revision bigint NOT NULL CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (store, product_id),
    FOREIGN KEY (store, product_id) REFERENCES baskrel_catalog.products (store, product_id)
);

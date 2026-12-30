CREATE TABLE baskrel_catalog.barcodes (
    store bigint NOT NULL,
    code text COLLATE "C" NOT NULL CHECK (
        octet_length(code) BETWEEN 1 AND 128
        AND btrim(code) = code
        AND code !~ '[[:cntrl:]]'
        AND code ~ '[^[:space:]]'
    ),
    product_id bigint,
    variant_id bigint,
    PRIMARY KEY (store, code),
    CHECK (num_nonnulls(product_id, variant_id) = 1),
    UNIQUE (store, product_id),
    UNIQUE (store, variant_id),
    FOREIGN KEY (store, product_id) REFERENCES baskrel_catalog.products (store, product_id),
    FOREIGN KEY (store, variant_id) REFERENCES baskrel_catalog.variants (store, variant_id)
);

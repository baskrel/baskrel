CREATE SCHEMA baskrel_catalog;

CREATE TABLE baskrel_catalog.products (
    store bigint NOT NULL CHECK (store > 0),
    product_id bigint NOT NULL CHECK (product_id > 0),
    slug text NOT NULL CHECK (
        octet_length(slug) BETWEEN 1 AND 128
        AND btrim(slug) = slug
        AND slug !~ '[[:cntrl:]]'
        AND slug ~ '[^[:space:]]'
    ),
    title text NOT NULL CHECK (
        octet_length(title) BETWEEN 1 AND 256
        AND btrim(title) = title
        AND title !~ '[[:cntrl:]]'
        AND title ~ '[^[:space:]]'
    ),
    status text NOT NULL CHECK (status IN ('published', 'hidden', 'archived')),
    tax_class text NOT NULL CHECK (
        octet_length(tax_class) BETWEEN 1 AND 64
        AND btrim(tax_class) = tax_class
        AND tax_class !~ '[[:cntrl:]]'
        AND tax_class ~ '[^[:space:]]'
    ),
    revision bigint NOT NULL CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (store, product_id),
    UNIQUE (store, slug)
);

CREATE INDEX catalog_products_by_status
    ON baskrel_catalog.products (store, status, product_id);

CREATE TABLE baskrel_catalog.variants (
    store bigint NOT NULL CHECK (store > 0),
    variant_id bigint NOT NULL CHECK (variant_id > 0),
    product_id bigint NOT NULL CHECK (product_id > 0),
    sku text NOT NULL CHECK (
        octet_length(sku) BETWEEN 1 AND 128
        AND btrim(sku) = sku
        AND sku !~ '[[:cntrl:]]'
        AND sku ~ '[^[:space:]]'
    ),
    currency bytea NOT NULL CHECK (octet_length(currency) = 3),
    regular_price_minor bigint NOT NULL CHECK (regular_price_minor >= 0),
    sale_price_minor bigint,
    shipping_class text NOT NULL CHECK (
        octet_length(shipping_class) BETWEEN 1 AND 64
        AND btrim(shipping_class) = shipping_class
        AND shipping_class !~ '[[:cntrl:]]'
        AND shipping_class ~ '[^[:space:]]'
    ),
    selling_unit text NOT NULL CHECK (
        octet_length(selling_unit) BETWEEN 1 AND 64
        AND btrim(selling_unit) = selling_unit
        AND selling_unit !~ '[[:cntrl:]]'
        AND selling_unit ~ '[^[:space:]]'
    ),
    step_thousandths bigint NOT NULL CHECK (step_thousandths > 0),
    pieces_per_unit bigint NOT NULL CHECK (pieces_per_unit > 0),
    min_thousandths bigint NOT NULL CHECK (min_thousandths > 0),
    max_thousandths bigint CHECK (max_thousandths IS NULL OR max_thousandths >= min_thousandths),
    status text NOT NULL CHECK (status IN ('active', 'hidden', 'archived')),
    revision bigint NOT NULL CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (store, variant_id),
    UNIQUE (store, sku),
    FOREIGN KEY (store, product_id) REFERENCES baskrel_catalog.products (store, product_id),
    CHECK (sale_price_minor IS NULL OR (sale_price_minor >= 0 AND sale_price_minor < regular_price_minor)),
    CHECK (min_thousandths % step_thousandths = 0),
    CHECK (max_thousandths IS NULL OR max_thousandths % step_thousandths = 0)
);

CREATE INDEX catalog_variants_by_product
    ON baskrel_catalog.variants (store, product_id, status, variant_id);

CREATE TABLE baskrel_catalog.taxonomy_terms (
    store bigint NOT NULL CHECK (store > 0),
    term_id bigint NOT NULL CHECK (term_id > 0),
    taxonomy text NOT NULL CHECK (
        octet_length(taxonomy) BETWEEN 1 AND 64
        AND btrim(taxonomy) = taxonomy
        AND taxonomy !~ '[[:cntrl:]]'
        AND taxonomy ~ '[^[:space:]]'
    ),
    slug text NOT NULL CHECK (
        octet_length(slug) BETWEEN 1 AND 128
        AND btrim(slug) = slug
        AND slug !~ '[[:cntrl:]]'
        AND slug ~ '[^[:space:]]'
    ),
    label text NOT NULL CHECK (
        octet_length(label) BETWEEN 1 AND 256
        AND btrim(label) = label
        AND label !~ '[[:cntrl:]]'
        AND label ~ '[^[:space:]]'
    ),
    revision bigint NOT NULL CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (store, term_id),
    UNIQUE (store, taxonomy, slug)
);

CREATE TABLE baskrel_catalog.product_terms (
    store bigint NOT NULL CHECK (store > 0),
    product_id bigint NOT NULL CHECK (product_id > 0),
    term_id bigint NOT NULL CHECK (term_id > 0),
    PRIMARY KEY (store, product_id, term_id),
    FOREIGN KEY (store, product_id) REFERENCES baskrel_catalog.products (store, product_id),
    FOREIGN KEY (store, term_id) REFERENCES baskrel_catalog.taxonomy_terms (store, term_id)
);

CREATE INDEX catalog_product_terms_by_term
    ON baskrel_catalog.product_terms (store, term_id, product_id);

CREATE TABLE baskrel_catalog.product_upsells (
    store bigint NOT NULL CHECK (store > 0),
    product_id bigint NOT NULL CHECK (product_id > 0),
    target_product_id bigint NOT NULL CHECK (target_product_id > 0),
    position integer NOT NULL CHECK (position >= 1),
    PRIMARY KEY (store, product_id, target_product_id),
    UNIQUE (store, product_id, position),
    CHECK (product_id <> target_product_id),
    FOREIGN KEY (store, product_id) REFERENCES baskrel_catalog.products (store, product_id),
    FOREIGN KEY (store, target_product_id) REFERENCES baskrel_catalog.products (store, product_id)
);

CREATE TABLE baskrel_catalog.product_galleries (
    store bigint NOT NULL CHECK (store > 0),
    product_id bigint NOT NULL CHECK (product_id > 0),
    revision bigint NOT NULL CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (store, product_id),
    FOREIGN KEY (store, product_id) REFERENCES baskrel_catalog.products (store, product_id)
);

CREATE TABLE baskrel_catalog.product_gallery_photos (
    store bigint NOT NULL CHECK (store > 0),
    product_id bigint NOT NULL CHECK (product_id > 0),
    photo_id bigint NOT NULL CHECK (photo_id > 0),
    position integer NOT NULL CHECK (position >= 1),
    alt text NOT NULL CHECK (
        char_length(alt) <= 250
        AND alt !~ '[[:cntrl:]]'
    ),
    variant_id bigint CHECK (variant_id IS NULL OR variant_id > 0),
    PRIMARY KEY (store, product_id, photo_id),
    UNIQUE (store, product_id, position),
    FOREIGN KEY (store, product_id) REFERENCES baskrel_catalog.product_galleries (store, product_id),
    FOREIGN KEY (store, variant_id) REFERENCES baskrel_catalog.variants (store, variant_id)
);

CREATE UNIQUE INDEX catalog_gallery_photo_variant
    ON baskrel_catalog.product_gallery_photos (store, product_id, variant_id)
    WHERE variant_id IS NOT NULL;

CREATE TABLE baskrel_catalog.bundles (
    store bigint NOT NULL CHECK (store > 0),
    parent_variant_id bigint NOT NULL CHECK (parent_variant_id > 0),
    min_slots integer NOT NULL CHECK (min_slots > 0),
    max_slots integer NOT NULL CHECK (max_slots >= min_slots),
    currency bytea NOT NULL CHECK (octet_length(currency) = 3),
    fixed_price_minor bigint NOT NULL CHECK (fixed_price_minor >= 0),
    tax_class text NOT NULL CHECK (
        octet_length(tax_class) BETWEEN 1 AND 64
        AND btrim(tax_class) = tax_class
        AND tax_class !~ '[[:cntrl:]]'
        AND tax_class ~ '[^[:space:]]'
    ),
    active boolean NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (store, parent_variant_id),
    FOREIGN KEY (store, parent_variant_id) REFERENCES baskrel_catalog.variants (store, variant_id)
);

CREATE TABLE baskrel_catalog.bundle_children (
    store bigint NOT NULL CHECK (store > 0),
    parent_variant_id bigint NOT NULL CHECK (parent_variant_id > 0),
    child_variant_id bigint NOT NULL CHECK (child_variant_id > 0),
    location_id bigint NOT NULL CHECK (location_id > 0),
    unit_quantity_thousandths bigint NOT NULL CHECK (unit_quantity_thousandths > 0),
    max_per_bundle integer NOT NULL CHECK (max_per_bundle > 0),
    PRIMARY KEY (store, parent_variant_id, child_variant_id),
    CHECK (parent_variant_id <> child_variant_id),
    FOREIGN KEY (store, parent_variant_id) REFERENCES baskrel_catalog.bundles (store, parent_variant_id),
    FOREIGN KEY (store, child_variant_id) REFERENCES baskrel_catalog.variants (store, variant_id)
);

CREATE TABLE baskrel_catalog.option_groups (
    store bigint NOT NULL CHECK (store > 0),
    group_id bigint NOT NULL CHECK (group_id > 0),
    scope_kind text NOT NULL CHECK (scope_kind IN ('category', 'product')),
    scope_id bigint NOT NULL CHECK (scope_id > 0),
    name text NOT NULL CHECK (
        octet_length(name) BETWEEN 1 AND 256
        AND btrim(name) = name
        AND name !~ '[[:cntrl:]]'
        AND name ~ '[^[:space:]]'
    ),
    required boolean NOT NULL,
    selection_mode text NOT NULL CHECK (selection_mode IN ('single', 'multiple')),
    min_choices integer,
    max_choices integer,
    active boolean NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (store, group_id),
    CHECK (
        (selection_mode = 'single' AND min_choices IS NULL AND max_choices IS NULL)
        OR (selection_mode = 'multiple'
            AND min_choices IS NOT NULL
            AND max_choices IS NOT NULL
            AND min_choices >= 0
            AND max_choices > 0
            AND max_choices >= min_choices
            AND (NOT required OR min_choices > 0))
    )
);

CREATE INDEX catalog_option_groups_by_scope
    ON baskrel_catalog.option_groups (store, scope_kind, scope_id, group_id)
    WHERE active;

CREATE TABLE baskrel_catalog.option_choices (
    store bigint NOT NULL CHECK (store > 0),
    group_id bigint NOT NULL CHECK (group_id > 0),
    choice_id bigint NOT NULL CHECK (choice_id > 0),
    position integer NOT NULL CHECK (position >= 1),
    label text NOT NULL CHECK (
        octet_length(label) BETWEEN 1 AND 256
        AND btrim(label) = label
        AND label !~ '[[:cntrl:]]'
        AND label ~ '[^[:space:]]'
    ),
    default_fee_minor bigint NOT NULL CHECK (default_fee_minor >= 0),
    requires_attachment boolean NOT NULL,
    allowed_media_types jsonb NOT NULL CHECK (jsonb_typeof(allowed_media_types) = 'array'),
    PRIMARY KEY (store, group_id, choice_id),
    UNIQUE (store, group_id, position),
    FOREIGN KEY (store, group_id) REFERENCES baskrel_catalog.option_groups (store, group_id)
);

CREATE TABLE baskrel_catalog.product_option_fee_overrides (
    store bigint NOT NULL CHECK (store > 0),
    product_id bigint NOT NULL CHECK (product_id > 0),
    group_id bigint NOT NULL CHECK (group_id > 0),
    choice_id bigint NOT NULL CHECK (choice_id > 0),
    fee_minor bigint NOT NULL CHECK (fee_minor >= 0),
    revision bigint NOT NULL CHECK (revision > 0),
    updated_by bigint NOT NULL CHECK (updated_by > 0),
    updated_at_ms bigint NOT NULL CHECK (updated_at_ms > 0),
    PRIMARY KEY (store, product_id, group_id, choice_id),
    FOREIGN KEY (store, product_id) REFERENCES baskrel_catalog.products (store, product_id),
    FOREIGN KEY (store, group_id, choice_id) REFERENCES baskrel_catalog.option_choices (store, group_id, choice_id)
);

CREATE TABLE baskrel_catalog.order_line_option_bindings (
    store bigint NOT NULL CHECK (store > 0),
    order_id bigint NOT NULL CHECK (order_id > 0),
    line_id numeric(20,0) NOT NULL CHECK (line_id BETWEEN 0 AND 18446744073709551615),
    binding_count integer NOT NULL CHECK (binding_count >= 0),
    PRIMARY KEY (store, order_id, line_id)
);

CREATE TABLE baskrel_catalog.order_line_attachments (
    store bigint NOT NULL CHECK (store > 0),
    order_id bigint NOT NULL CHECK (order_id > 0),
    line_id numeric(20,0) NOT NULL CHECK (line_id BETWEEN 0 AND 18446744073709551615),
    group_id bigint NOT NULL CHECK (group_id > 0),
    choice_id bigint NOT NULL CHECK (choice_id > 0),
    digest bytea NOT NULL CHECK (
        octet_length(digest) = 32
        AND digest <> '\x0000000000000000000000000000000000000000000000000000000000000000'::bytea
    ),
    media_type text NOT NULL CHECK (
        octet_length(media_type) BETWEEN 1 AND 128
        AND btrim(media_type) = media_type
        AND media_type !~ '[[:cntrl:][:space:];]'
    ),
    byte_len bigint NOT NULL CHECK (byte_len > 0),
    bound_at_ms bigint NOT NULL CHECK (bound_at_ms > 0),
    PRIMARY KEY (store, order_id, line_id, group_id),
    FOREIGN KEY (store, group_id, choice_id) REFERENCES baskrel_catalog.option_choices (store, group_id, choice_id)
);

CREATE TABLE baskrel_catalog.unit_override_audit (
    audit_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    store bigint NOT NULL CHECK (store > 0),
    order_id bigint NOT NULL CHECK (order_id > 0),
    line_id numeric(20,0) NOT NULL CHECK (line_id BETWEEN 0 AND 18446744073709551615),
    variant_id bigint NOT NULL CHECK (variant_id > 0),
    unit text NOT NULL CHECK (
        octet_length(unit) BETWEEN 1 AND 64
        AND btrim(unit) = unit
        AND unit !~ '[[:cntrl:]]'
        AND unit ~ '[^[:space:]]'
    ),
    ordered_thousandths bigint NOT NULL CHECK (ordered_thousandths > 0),
    pieces_thousandths bigint NOT NULL CHECK (pieces_thousandths > 0),
    min_thousandths bigint NOT NULL CHECK (min_thousandths > 0),
    max_thousandths bigint CHECK (max_thousandths IS NULL OR max_thousandths >= min_thousandths),
    step_thousandths bigint NOT NULL CHECK (step_thousandths > 0),
    actor bigint NOT NULL CHECK (actor > 0),
    reason text NOT NULL CHECK (
        octet_length(reason) BETWEEN 1 AND 512
        AND btrim(reason) = reason
        AND reason !~ '[[:cntrl:]]'
        AND reason ~ '[^[:space:]]'
    ),
    at_ms bigint NOT NULL CHECK (at_ms > 0),
    FOREIGN KEY (store, variant_id) REFERENCES baskrel_catalog.variants (store, variant_id)
);

CREATE INDEX catalog_unit_override_audit_by_line
    ON baskrel_catalog.unit_override_audit (store, order_id, line_id, audit_id);

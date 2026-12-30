ALTER TABLE baskrel_catalog.products
    ADD COLUMN description text NOT NULL DEFAULT '' CHECK (
        octet_length(description) <= 8192 AND btrim(description) = description
        AND description !~ '[[:cntrl:]]'
    ),
    ADD COLUMN short_description text NOT NULL DEFAULT '' CHECK (
        octet_length(short_description) <= 512 AND btrim(short_description) = short_description
        AND short_description !~ '[[:cntrl:]]'
    ),
    ADD COLUMN purchase_note text NOT NULL DEFAULT '' CHECK (
        octet_length(purchase_note) <= 2048 AND btrim(purchase_note) = purchase_note
        AND purchase_note !~ '[[:cntrl:]]'
    );

ALTER TABLE baskrel_catalog.variants
    ADD COLUMN description text NOT NULL DEFAULT '' CHECK (
        octet_length(description) <= 4096 AND btrim(description) = description
        AND description !~ '[[:cntrl:]]'
    );

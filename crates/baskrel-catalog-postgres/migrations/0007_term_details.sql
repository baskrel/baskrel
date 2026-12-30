ALTER TABLE baskrel_catalog.taxonomy_terms
    ADD COLUMN parent_id bigint CHECK (parent_id <> term_id),
    ADD COLUMN position integer NOT NULL DEFAULT 0 CHECK (position >= 0),
    ADD COLUMN description text NOT NULL DEFAULT '' CHECK (
        octet_length(description) <= 8192 AND btrim(description) = description
        AND description !~ '[[:cntrl:]]'
    ),
    ADD COLUMN thumbnail_id bigint CHECK (thumbnail_id > 0),
    ADD UNIQUE (store, taxonomy, term_id),
    ADD FOREIGN KEY (store, taxonomy, parent_id)
        REFERENCES baskrel_catalog.taxonomy_terms (store, taxonomy, term_id);

CREATE INDEX catalog_terms_by_parent ON baskrel_catalog.taxonomy_terms (store, parent_id);

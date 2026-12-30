ALTER TABLE baskrel_catalog.variant_choices
    ADD COLUMN verified_revision bigint CHECK (verified_revision = revision);

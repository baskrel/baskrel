ALTER TABLE baskrel_catalog.products
    ADD COLUMN weight_g bigint CHECK (weight_g >= 0),
    ADD COLUMN length_mm bigint CHECK (length_mm >= 0),
    ADD COLUMN width_mm bigint CHECK (width_mm >= 0),
    ADD COLUMN height_mm bigint CHECK (height_mm >= 0);

ALTER TABLE baskrel_catalog.variants
    ADD COLUMN weight_g bigint CHECK (weight_g >= 0),
    ADD COLUMN length_mm bigint CHECK (length_mm >= 0),
    ADD COLUMN width_mm bigint CHECK (width_mm >= 0),
    ADD COLUMN height_mm bigint CHECK (height_mm >= 0);

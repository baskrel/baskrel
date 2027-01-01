-- A grouped offering and a legacy Pick-N offering share the same parent row,
-- revision and active flag. NULL retains the original Pick-N representation.
ALTER TABLE baskrel_catalog.bundles ADD COLUMN grouped_definition jsonb;

-- A remembered receipt choice lives and expires with its directory entry.
ALTER TABLE baskrel_customer_accounts.counter_directory
    ADD COLUMN receipt_print boolean,
    ADD COLUMN receipt_email boolean,
    ADD COLUMN updated_ms bigint NOT NULL DEFAULT floor(extract(epoch FROM clock_timestamp()) * 1000),
    ADD CHECK ((receipt_print IS NULL) = (receipt_email IS NULL));

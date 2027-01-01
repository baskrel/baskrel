-- Refuse to discard a private preview's selections without reconciliation.
ALTER TABLE baskrel_pos.sales ADD CHECK (counter_buyer IS NULL);
ALTER TABLE baskrel_pos.sales DROP COLUMN counter_buyer;

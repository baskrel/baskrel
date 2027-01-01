-- Private preview stores must move existing preferences before upgrading.
ALTER TABLE baskrel_pos.receipt_preferences ADD CHECK (false);
DROP TABLE baskrel_pos.receipt_preferences;

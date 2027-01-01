-- Store the selected buyer once, under the same erasure and replay rules
-- as any other assignment. Unsettled selections grant no access.
ALTER TABLE baskrel_orders.purchase_buyers
    ADD COLUMN pending_counter boolean NOT NULL DEFAULT false;

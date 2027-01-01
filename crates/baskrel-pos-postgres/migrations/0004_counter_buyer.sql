-- Keep the explicit first-leg choice separate from coupon and basket attribution.
ALTER TABLE baskrel_pos.sales
    ADD COLUMN counter_buyer bigint CHECK (counter_buyer > 0);

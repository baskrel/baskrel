-- No backfill: commercial attribution is not evidence of ownership.
CREATE TABLE baskrel_orders.purchase_buyers (
    order_id bigint PRIMARY KEY REFERENCES baskrel_orders.orders(order_id),
    customer_id bigint NOT NULL CHECK (customer_id > 0),
    account_id bigint CHECK (account_id > 0),
    company_id bigint CHECK (company_id > 0),
    membership_id bigint CHECK (membership_id > 0),
    CHECK ((company_id IS NULL) = (membership_id IS NULL))
);

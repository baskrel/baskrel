-- The live row remains the only visibility predicate. Erasure leaves a
-- tombstone so that retrying a guest checkout cannot claim the order.
ALTER TABLE baskrel_orders.purchase_buyers
    ALTER COLUMN customer_id DROP NOT NULL,
    ADD COLUMN revision bigint NOT NULL DEFAULT 0 CHECK (revision >= 0),
    ADD CHECK (customer_id IS NOT NULL OR (account_id IS NULL AND company_id IS NULL));

-- Each command archives the assignment it replaced, not a second copy
-- of the destination. Revision zero is the original acceptance.
CREATE TABLE baskrel_orders.buyer_corrections (
    order_id bigint NOT NULL REFERENCES baskrel_orders.purchase_buyers(order_id),
    revision bigint NOT NULL CHECK (revision >= 0),
    command_id bigint NOT NULL CHECK (command_id > 0),
    actor bigint NOT NULL CHECK (actor > 0),
    reason text NOT NULL,
    recorded_ms bigint NOT NULL CHECK (recorded_ms >= 0),
    customer_id bigint,
    account_id bigint,
    company_id bigint,
    membership_id bigint,
    PRIMARY KEY (order_id, revision),
    UNIQUE (order_id, command_id)
);

CREATE VIEW baskrel_orders.buyer_assignments AS
    SELECT order_id, revision, customer_id, account_id, company_id, membership_id
    FROM baskrel_orders.purchase_buyers
    UNION ALL
    SELECT order_id, revision, customer_id, account_id, company_id, membership_id
    FROM baskrel_orders.buyer_corrections;

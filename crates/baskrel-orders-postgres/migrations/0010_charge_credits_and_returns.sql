-- Standalone shipping/fee credits and durable return-to-inventory links.
-- Orders-only databases do not need to install the inventory schema.
ALTER TABLE baskrel_orders.revisions
    ADD COLUMN amount_minor bigint CHECK (amount_minor > 0);

ALTER TABLE baskrel_orders.revisions
    DROP CONSTRAINT revisions_kind_check,
    ADD CONSTRAINT revisions_kind_check
        CHECK (kind IN ('reduce','add','return','complete','cancel','payment',
                        'request_capture','resolve_capture','request_refund','resolve_refund',
                        'credit_charge'));

ALTER TABLE baskrel_orders.revisions
    DROP CONSTRAINT revisions_check1,
    ADD CONSTRAINT revisions_check1
        CHECK ((reason IS NOT NULL) = (kind IN ('reduce','add','cancel','credit_charge')));

ALTER TABLE baskrel_orders.revisions
    DROP CONSTRAINT revisions_check2,
    ADD CONSTRAINT revisions_check2
        CHECK (
            (kind = 'credit_charge'
                AND line_id IS NOT NULL
                AND quantity IS NULL
                AND unit IS NULL
                AND amount_minor IS NOT NULL)
            OR (kind <> 'credit_charge'
                AND amount_minor IS NULL
                AND num_nonnulls(line_id,quantity,unit) IN (0,3))
        );

ALTER TABLE baskrel_orders.revisions
    DROP CONSTRAINT revisions_check3,
    ADD CONSTRAINT revisions_check3
        CHECK (kind IN ('add','credit_charge') OR (line_id IS NOT NULL) = (kind IN ('reduce','return')));

CREATE TABLE baskrel_orders.returns (
    order_id bigint NOT NULL,
    revision bigint NOT NULL,
    request_key text NOT NULL,
    stock_revision bigint NOT NULL CHECK (stock_revision > 0),
    disposition text NOT NULL CHECK (disposition IN ('restock', 'discard', 'quarantine')),
    PRIMARY KEY (order_id, revision),
    FOREIGN KEY (order_id, revision) REFERENCES baskrel_orders.revisions,
    UNIQUE (request_key, stock_revision)
);

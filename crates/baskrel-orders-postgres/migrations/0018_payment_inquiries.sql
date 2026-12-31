-- Keep the receipt after dispatch so a retry cannot enqueue the same approval.
CREATE TABLE baskrel_orders.payment_inquiries (
    store_id bigint NOT NULL CHECK (store_id > 0),
    command_id bigint NOT NULL CHECK (command_id > 0),
    actor bigint NOT NULL CHECK (actor > 0),
    order_id bigint NOT NULL REFERENCES baskrel_orders.orders,
    attempt_id numeric(20,0) NOT NULL CHECK (attempt_id BETWEEN 1 AND 18446744073709551615),
    kind text NOT NULL CHECK (kind IN ('authorize', 'void', 'capture', 'refund')),
    account text NOT NULL,
    currency text NOT NULL,
    binding bytea NOT NULL CHECK (octet_length(binding) = 32),
    target bytea NOT NULL CHECK (octet_length(target) = 32),
    done boolean NOT NULL DEFAULT false,
    PRIMARY KEY (store_id, command_id)
);
CREATE UNIQUE INDEX one_active_payment_inquiry
    ON baskrel_orders.payment_inquiries (attempt_id) WHERE NOT done;

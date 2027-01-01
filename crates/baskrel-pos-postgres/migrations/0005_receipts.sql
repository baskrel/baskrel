CREATE TABLE baskrel_pos.receipt_preferences (
    store_id bigint NOT NULL CHECK (store_id > 0),
    customer_id bigint NOT NULL CHECK (customer_id > 0),
    print boolean NOT NULL,
    email boolean NOT NULL,
    PRIMARY KEY (store_id, customer_id)
);

CREATE TABLE baskrel_pos.receipt_decisions (
    store_id bigint NOT NULL,
    order_id bigint NOT NULL,
    PRIMARY KEY (store_id, order_id),
    FOREIGN KEY (store_id, order_id) REFERENCES baskrel_pos.sales
);

-- A counter contact is a lookup key, not an online credential.
CREATE TABLE baskrel_customer_accounts.counter_directory (
    store bigint NOT NULL,
    customer_id bigint NOT NULL,
    display_name text NOT NULL,
    contact text NOT NULL,
    PRIMARY KEY (store, customer_id),
    FOREIGN KEY (store, customer_id)
        REFERENCES baskrel_customer_accounts.customers (store, customer_id)
);
CREATE INDEX counter_directory_contact
    ON baskrel_customer_accounts.counter_directory (store, contact);

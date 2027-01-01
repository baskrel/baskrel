CREATE TABLE baskrel_customer_accounts.customers (
    store bigint NOT NULL CHECK (store > 0),
    customer_id bigint NOT NULL CHECK (customer_id > 0),
    PRIMARY KEY (store, customer_id)
);

INSERT INTO baskrel_customer_accounts.customers (store, customer_id)
SELECT store, customer_id FROM baskrel_customer_accounts.accounts;

ALTER TABLE baskrel_customer_accounts.accounts
    DROP CONSTRAINT accounts_store_customer_id_key,
    ADD FOREIGN KEY (store, customer_id)
    REFERENCES baskrel_customer_accounts.customers (store, customer_id);

CREATE INDEX accounts_by_customer
    ON baskrel_customer_accounts.accounts (store, customer_id, account_id);

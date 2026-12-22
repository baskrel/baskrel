CREATE SCHEMA baskrel_carts;

CREATE TABLE baskrel_carts.carts (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    store bigint NOT NULL CHECK (store > 0),
    account bigint NOT NULL CHECK (account > 0),
    customer bigint NOT NULL CHECK (customer > 0),
    company bigint CHECK (company > 0),
    membership bigint CHECK (membership > 0),
    CHECK ((company IS NULL) = (membership IS NULL)),
    revision bigint NOT NULL CHECK (revision > 0),
    UNIQUE NULLS NOT DISTINCT (store, account, customer, company, membership)
);

CREATE TABLE baskrel_carts.lines (
    cart_id bigint NOT NULL REFERENCES baskrel_carts.carts(id),
    variant bigint NOT NULL CHECK (variant > 0),
    thousandths bigint NOT NULL CHECK (thousandths > 0),
    PRIMARY KEY (cart_id, variant)
);

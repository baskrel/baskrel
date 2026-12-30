CREATE TABLE baskrel_pos.sale_bundles (
    store_id bigint NOT NULL CHECK (store_id > 0),
    order_id bigint NOT NULL CHECK (order_id > 0),
    line_id numeric(20,0) NOT NULL CHECK (line_id > 0 AND line_id <= 18446744073709551615),
    PRIMARY KEY (store_id, order_id, line_id),
    FOREIGN KEY (store_id, order_id) REFERENCES baskrel_pos.sales
);

CREATE TABLE baskrel_pos.sale_tiers (
    store_id bigint NOT NULL CHECK (store_id > 0),
    order_id bigint NOT NULL CHECK (order_id > 0),
    schedule_id bigint NOT NULL CHECK (schedule_id > 0),
    schedule_revision bigint NOT NULL CHECK (schedule_revision > 0),
    company_id numeric(20,0) NOT NULL CHECK (company_id > 0 AND company_id <= 18446744073709551615),
    priority integer NOT NULL,
    total_scaled numeric(30,0) NOT NULL CHECK (total_scaled >= 0),
    PRIMARY KEY (store_id, order_id),
    FOREIGN KEY (store_id, order_id) REFERENCES baskrel_pos.sales
);

CREATE TABLE baskrel_pos.sale_bundles (
    store_id bigint NOT NULL CHECK (store_id > 0),
    order_id bigint NOT NULL CHECK (order_id > 0),
    line_id numeric(20,0) NOT NULL CHECK (line_id > 0 AND line_id <= 18446744073709551615),
    selection_json jsonb NOT NULL CHECK (jsonb_typeof(selection_json) = 'object'),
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
    losing_coupon_id bigint NULL CHECK (losing_coupon_id IS NULL OR losing_coupon_id > 0),
    losing_coupon_revision bigint NULL CHECK (losing_coupon_revision IS NULL OR losing_coupon_revision > 0),
    losing_coupon_fingerprint bytea NULL CHECK (losing_coupon_fingerprint IS NULL OR octet_length(losing_coupon_fingerprint) = 32),
    CHECK (num_nonnulls(losing_coupon_id, losing_coupon_revision, losing_coupon_fingerprint) IN (0, 3)),
    PRIMARY KEY (store_id, order_id),
    FOREIGN KEY (store_id, order_id) REFERENCES baskrel_pos.sales
);

CREATE TABLE baskrel_pos.sale_discount_evidence (
    store_id bigint NOT NULL CHECK (store_id > 0),
    order_id bigint NOT NULL CHECK (order_id > 0),
    company_id numeric(20,0) NULL CHECK (company_id IS NULL OR (company_id > 0 AND company_id <= 18446744073709551615)),
    manual_coupon_id bigint NULL CHECK (manual_coupon_id IS NULL OR manual_coupon_id > 0),
    manual_coupon_revision bigint NULL CHECK (manual_coupon_revision IS NULL OR manual_coupon_revision > 0),
    manual_fingerprint bytea NULL CHECK (manual_fingerprint IS NULL OR octet_length(manual_fingerprint) = 32),
    PRIMARY KEY (store_id, order_id),
    FOREIGN KEY (store_id, order_id) REFERENCES baskrel_pos.sales (store_id, order_id),
    CHECK (num_nonnulls(manual_coupon_id, manual_coupon_revision, manual_fingerprint) IN (0, 3))
);

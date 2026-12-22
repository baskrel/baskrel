-- Settled money is in the order currency's minor units. Exact amounts
-- are integer counts of 10^-10 minor units, which can exceed bigint.
CREATE TABLE baskrel_orders.quotes (
    order_id bigint REFERENCES baskrel_orders.orders(order_id),
    revision bigint CHECK (revision >= 0),
    line_count integer NOT NULL CHECK (line_count > 0),
    component_count integer NOT NULL CHECK (component_count >= 0),
    rounding text NOT NULL CHECK (rounding IN ('line', 'subtotal')),
    coupon bigint CHECK (coupon >= 0),
    tier_minimum bigint CHECK (tier_minimum >= 0),
    basis_points integer CHECK (basis_points BETWEEN 0 AND 10000),
    spend_basis text CHECK (spend_basis IN ('eligible', 'merchandise')),
    spend_scaled numeric(30,0) CHECK (spend_scaled >= 0),
    merchandise bigint NOT NULL,
    discount bigint NOT NULL,
    shipping bigint NOT NULL,
    fees bigint NOT NULL,
    net bigint NOT NULL,
    tax bigint NOT NULL,
    gross bigint NOT NULL,
    PRIMARY KEY (order_id, revision),
    CHECK (gross = net + tax),
    CHECK (net = merchandise - discount + shipping + fees),
    CHECK (num_nonnulls(tier_minimum, basis_points, spend_basis, spend_scaled) IN (0,4)),
    CHECK (coupon IS NULL OR tier_minimum IS NULL)
);

CREATE TABLE baskrel_orders.quote_lines (
    order_id bigint,
    revision bigint,
    line_index integer CHECK (line_index >= 0),
    line_id numeric(20,0) NOT NULL CHECK (line_id BETWEEN 0 AND 18446744073709551615),
    kind text NOT NULL CHECK (kind IN ('product', 'shipping', 'fee')),
    price bigint NOT NULL,
    unit bigint,
    thousandths bigint CHECK (thousandths > 0),
    eligible boolean,
    base_scaled numeric(30,0) NOT NULL,
    reduction_scaled numeric(30,0) NOT NULL,
    discount bigint NOT NULL,
    tax_status text NOT NULL CHECK (tax_status IN ('taxable','zero','exempt','customer_exempt')),
    net bigint NOT NULL,
    tax bigint NOT NULL,
    gross bigint NOT NULL,
    PRIMARY KEY (order_id, revision, line_index),
    UNIQUE (order_id, revision, line_id),
    FOREIGN KEY (order_id, revision) REFERENCES baskrel_orders.quotes,
    CHECK (gross = net + tax),
    CHECK (num_nonnulls(unit, thousandths, eligible) = CASE WHEN kind = 'product' THEN 3 ELSE 0 END)
);

CREATE TABLE baskrel_orders.quote_components (
    order_id bigint,
    revision bigint,
    line_index integer,
    component_index integer CHECK (component_index >= 0),
    rate_id bigint NOT NULL CHECK (rate_id > 0),
    ppm integer NOT NULL CHECK (ppm BETWEEN 1 AND 1000000),
    compound boolean NOT NULL,
    amount bigint NOT NULL,
    PRIMARY KEY (order_id, revision, line_index, component_index),
    UNIQUE (order_id, revision, line_index, rate_id),
    FOREIGN KEY (order_id, revision, line_index) REFERENCES baskrel_orders.quote_lines
);

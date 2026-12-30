CREATE SCHEMA baskrel_pos;

CREATE TABLE baskrel_pos.registers (
    store_id bigint NOT NULL CHECK (store_id > 0),
    register_id bigint NOT NULL CHECK (register_id > 0),
    location_id bigint NOT NULL CHECK (location_id > 0),
    code text NOT NULL CHECK (btrim(code) <> ''),
    label text NOT NULL CHECK (btrim(label) <> ''),
    currency char(3) NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    PRIMARY KEY (store_id, register_id),
    UNIQUE (store_id, code)
);

CREATE TABLE baskrel_pos.sessions (
    store_id bigint NOT NULL CHECK (store_id > 0),
    session_id bigint NOT NULL CHECK (session_id > 0),
    register_id bigint NOT NULL CHECK (register_id > 0),
    currency char(3) NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    status text NOT NULL CHECK (status IN ('open', 'closed')),
    revision bigint NOT NULL CHECK (revision >= 0),
    opened_by bigint NOT NULL CHECK (opened_by > 0),
    opened_at_ms bigint NOT NULL CHECK (opened_at_ms >= 0),
    opened_local_day text NOT NULL CHECK (btrim(opened_local_day) <> ''),
    last_at_ms bigint NOT NULL CHECK (last_at_ms >= opened_at_ms),
    opening_float_minor bigint CHECK (opening_float_minor IS NULL OR opening_float_minor >= 0),
    cash_in_minor bigint NOT NULL DEFAULT 0 CHECK (cash_in_minor >= 0),
    cash_out_minor bigint NOT NULL DEFAULT 0 CHECK (cash_out_minor >= 0),
    cash_sales_minor bigint NOT NULL DEFAULT 0 CHECK (cash_sales_minor >= 0),
    cash_refunds_minor bigint NOT NULL DEFAULT 0 CHECK (cash_refunds_minor >= 0),
    closed_by bigint CHECK (closed_by IS NULL OR closed_by > 0),
    closed_at_ms bigint CHECK (closed_at_ms IS NULL OR closed_at_ms >= opened_at_ms),
    closed_local_day text CHECK (closed_local_day IS NULL OR btrim(closed_local_day) <> ''),
    expected_cash_minor bigint,
    counted_cash_minor bigint CHECK (counted_cash_minor IS NULL OR counted_cash_minor >= 0),
    variance_minor bigint,
    closing_note text,
    open_partial_count bigint CHECK (open_partial_count IS NULL OR open_partial_count >= 0),
    request_key text NOT NULL CHECK (btrim(request_key) <> '' AND octet_length(request_key) <= 128),
    PRIMARY KEY (store_id, session_id),
    UNIQUE (store_id, request_key),
    UNIQUE (store_id, register_id, session_id),
    FOREIGN KEY (store_id, register_id) REFERENCES baskrel_pos.registers,
    CHECK (
        (
            status = 'open'
            AND closed_by IS NULL
            AND closed_at_ms IS NULL
            AND closed_local_day IS NULL
            AND expected_cash_minor IS NULL
            AND counted_cash_minor IS NULL
            AND variance_minor IS NULL
            AND closing_note IS NULL
            AND open_partial_count IS NULL
        )
        OR (
            status = 'closed'
            AND closed_by IS NOT NULL
            AND closed_at_ms IS NOT NULL
            AND closed_local_day IS NOT NULL
            AND open_partial_count IS NOT NULL
        )
    ),
    CHECK ((counted_cash_minor IS NULL OR expected_cash_minor IS NULL) = (variance_minor IS NULL)),
    CHECK (
        variance_minor IS NULL
        OR variance_minor::numeric = counted_cash_minor::numeric - expected_cash_minor::numeric
    )
);

CREATE UNIQUE INDEX pos_one_open_session_per_register
    ON baskrel_pos.sessions (store_id, register_id)
    WHERE status = 'open';

CREATE TABLE baskrel_pos.operator_shifts (
    store_id bigint NOT NULL CHECK (store_id > 0),
    shift_id bigint NOT NULL CHECK (shift_id > 0),
    register_id bigint NOT NULL CHECK (register_id > 0),
    session_id bigint NOT NULL CHECK (session_id > 0),
    operator_person bigint NOT NULL CHECK (operator_person > 0),
    started_at_ms bigint NOT NULL CHECK (started_at_ms >= 0),
    ended_at_ms bigint CHECK (ended_at_ms IS NULL OR ended_at_ms >= started_at_ms),
    request_key text NOT NULL CHECK (btrim(request_key) <> '' AND octet_length(request_key) <= 128),
    PRIMARY KEY (store_id, shift_id),
    UNIQUE (store_id, request_key),
    FOREIGN KEY (store_id, register_id) REFERENCES baskrel_pos.registers,
    FOREIGN KEY (store_id, register_id, session_id) REFERENCES baskrel_pos.sessions (store_id, register_id, session_id)
);

CREATE TABLE baskrel_pos.cash_movements (
    store_id bigint NOT NULL CHECK (store_id > 0),
    movement_id bigint NOT NULL CHECK (movement_id > 0),
    session_id bigint NOT NULL CHECK (session_id > 0),
    kind text NOT NULL CHECK (kind IN ('float_open', 'cash_in', 'cash_drop', 'cash_out')),
    amount_minor bigint NOT NULL CHECK (amount_minor > 0),
    reason text NOT NULL CHECK (btrim(reason) <> ''),
    actor bigint NOT NULL CHECK (actor > 0),
    at_ms bigint NOT NULL CHECK (at_ms >= 0),
    request_key text NOT NULL CHECK (btrim(request_key) <> '' AND octet_length(request_key) <= 128),
    PRIMARY KEY (store_id, movement_id),
    UNIQUE (store_id, request_key),
    FOREIGN KEY (store_id, session_id) REFERENCES baskrel_pos.sessions
);

CREATE TABLE baskrel_pos.baskets (
    store_id bigint NOT NULL CHECK (store_id > 0),
    basket_id bigint NOT NULL CHECK (basket_id > 0),
    register_id bigint NOT NULL CHECK (register_id > 0),
    status text NOT NULL CHECK (status IN ('active', 'parked', 'committed', 'discarded')),
    revision bigint NOT NULL DEFAULT 0 CHECK (revision >= 0),
    coupon_id bigint CHECK (coupon_id IS NULL OR coupon_id > 0),
    manual_override_json jsonb,
    customer_id bigint CHECK (customer_id IS NULL OR customer_id > 0),
    customer_roles jsonb CHECK (customer_roles IS NULL OR jsonb_typeof(customer_roles) = 'array'),
    PRIMARY KEY (store_id, basket_id),
    FOREIGN KEY (store_id, register_id) REFERENCES baskrel_pos.registers,
    CHECK (NOT (coupon_id IS NOT NULL AND manual_override_json IS NOT NULL))
);

CREATE TABLE baskrel_pos.basket_lines (
    store_id bigint NOT NULL CHECK (store_id > 0),
    basket_id bigint NOT NULL CHECK (basket_id > 0),
    line_index integer NOT NULL CHECK (line_index >= 0),
    line_id numeric(20,0) NOT NULL CHECK (line_id > 0 AND line_id <= 18446744073709551615),
    description text NOT NULL,
    quantity_units integer NOT NULL CHECK (quantity_units > 0),
    line_kind text NOT NULL CHECK (line_kind IN ('catalog', 'custom')),
    product_id numeric(20,0) CHECK (product_id IS NULL OR (product_id > 0 AND product_id <= 18446744073709551615)),
    variant_id numeric(20,0) CHECK (variant_id IS NULL OR (variant_id > 0 AND variant_id <= 18446744073709551615)),
    sku text NOT NULL CHECK (btrim(sku) <> ''),
    label text NOT NULL CHECK (btrim(label) <> ''),
    unit_price_minor bigint NOT NULL CHECK (unit_price_minor >= 0),
    tax_class text NOT NULL CHECK (btrim(tax_class) <> ''),
    categories_json jsonb,
    on_sale boolean,
    eligible boolean,
    discountable boolean,
    returnable boolean,
    unit_id numeric(20,0) NOT NULL CHECK (unit_id >= 0 AND unit_id <= 9223372036854775807),
    PRIMARY KEY (store_id, basket_id, line_id),
    UNIQUE (store_id, basket_id, line_index),
    FOREIGN KEY (store_id, basket_id) REFERENCES baskrel_pos.baskets ON DELETE CASCADE,
    CHECK (
        (
            line_kind = 'catalog'
            AND product_id IS NOT NULL
            AND variant_id IS NOT NULL
            AND categories_json IS NOT NULL
            AND on_sale IS NOT NULL
            AND eligible IS NOT NULL
            AND discountable IS NULL
            AND returnable IS NULL
        )
        OR (
            line_kind = 'custom'
            AND product_id IS NULL
            AND variant_id IS NULL
            AND categories_json IS NULL
            AND on_sale IS NULL
            AND eligible IS NULL
            AND discountable IS NOT NULL
            AND returnable IS NOT NULL
        )
    )
);

CREATE TABLE baskrel_pos.sales (
    store_id bigint NOT NULL CHECK (store_id > 0),
    order_id bigint NOT NULL CHECK (order_id > 0),
    register_id bigint NOT NULL CHECK (register_id > 0),
    opened_session_id bigint NOT NULL CHECK (opened_session_id > 0),
    completed_session_id bigint CHECK (completed_session_id IS NULL OR completed_session_id > 0),
    basket_id bigint CHECK (basket_id IS NULL OR basket_id > 0),
    basket_revision bigint CHECK (basket_revision IS NULL OR basket_revision >= 0),
    customer_id bigint CHECK (customer_id IS NULL OR customer_id > 0),
    currency char(3) NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    state text NOT NULL CHECK (state IN ('open_partial', 'completed', 'aborted')),
    channel text NOT NULL CHECK (btrim(channel) <> ''),
    stock_reservation_key text CHECK (stock_reservation_key IS NULL OR btrim(stock_reservation_key) <> ''),
    shortfall_keys_json jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(shortfall_keys_json) = 'array'),
    coupon_id bigint CHECK (coupon_id IS NULL OR coupon_id > 0),
    coupon_request_key text CHECK (coupon_request_key IS NULL OR btrim(coupon_request_key) <> ''),
    gift_card_request_key text CHECK (gift_card_request_key IS NULL OR btrim(gift_card_request_key) <> ''),
    order_gross_minor bigint NOT NULL CHECK (order_gross_minor >= 0),
    cash_rounding_delta_minor bigint NOT NULL DEFAULT 0,
    created_at_ms bigint NOT NULL CHECK (created_at_ms >= 0),
    settled_at_ms bigint CHECK (settled_at_ms IS NULL OR settled_at_ms >= created_at_ms),
    request_key text NOT NULL CHECK (btrim(request_key) <> '' AND octet_length(request_key) <= 128),
    complete_request_key text CHECK (complete_request_key IS NULL OR (btrim(complete_request_key) <> '' AND octet_length(complete_request_key) <= 128)),
    abort_request_key text CHECK (abort_request_key IS NULL OR (btrim(abort_request_key) <> '' AND octet_length(abort_request_key) <= 128)),
    PRIMARY KEY (store_id, order_id),
    UNIQUE (store_id, request_key),
    UNIQUE (store_id, complete_request_key),
    UNIQUE (store_id, abort_request_key),
    UNIQUE (store_id, basket_id),
    FOREIGN KEY (store_id, register_id) REFERENCES baskrel_pos.registers,
    FOREIGN KEY (store_id, register_id, opened_session_id) REFERENCES baskrel_pos.sessions (store_id, register_id, session_id),
    FOREIGN KEY (store_id, register_id, completed_session_id) REFERENCES baskrel_pos.sessions (store_id, register_id, session_id),
    CHECK ((basket_id IS NULL) = (basket_revision IS NULL)),
    CHECK ((coupon_id IS NULL) = (coupon_request_key IS NULL)),
    CHECK (
        (state = 'open_partial' AND completed_session_id IS NULL AND settled_at_ms IS NULL)
        OR (state = 'completed' AND completed_session_id IS NOT NULL AND settled_at_ms IS NOT NULL)
        OR (state = 'aborted' AND completed_session_id IS NULL AND settled_at_ms IS NOT NULL)
    )
);

CREATE INDEX pos_sales_by_opened_session_state
    ON baskrel_pos.sales (store_id, opened_session_id, state);

CREATE TABLE baskrel_pos.sale_legs (
    store_id bigint NOT NULL CHECK (store_id > 0),
    request_key text NOT NULL CHECK (btrim(request_key) <> '' AND octet_length(request_key) <= 128),
    order_id bigint NOT NULL CHECK (order_id > 0),
    session_id bigint NOT NULL CHECK (session_id > 0),
    register_id bigint NOT NULL CHECK (register_id > 0),
    leg_kind text NOT NULL CHECK (leg_kind IN ('initial', 'completion')),
    cash_rounding_increment_minor integer CHECK (cash_rounding_increment_minor IS NULL OR cash_rounding_increment_minor BETWEEN 1 AND 100),
    rounding_delta_minor bigint NOT NULL DEFAULT 0,
    cash_applied_minor bigint NOT NULL DEFAULT 0 CHECK (cash_applied_minor >= 0),
    cash_collected_minor bigint NOT NULL DEFAULT 0 CHECK (cash_collected_minor >= 0),
    change_minor bigint NOT NULL DEFAULT 0 CHECK (change_minor >= 0),
    tenders_json jsonb NOT NULL CHECK (jsonb_typeof(tenders_json) = 'array'),
    recorded_at_ms bigint NOT NULL CHECK (recorded_at_ms >= 0),
    PRIMARY KEY (store_id, request_key),
    UNIQUE (store_id, order_id, leg_kind),
    FOREIGN KEY (store_id, order_id) REFERENCES baskrel_pos.sales,
    FOREIGN KEY (store_id, register_id, session_id) REFERENCES baskrel_pos.sessions (store_id, register_id, session_id)
);

CREATE TABLE baskrel_pos.return_receipts (
    store_id bigint NOT NULL CHECK (store_id > 0),
    request_key text NOT NULL CHECK (btrim(request_key) <> '' AND octet_length(request_key) <= 128),
    order_id bigint NOT NULL CHECK (order_id > 0),
    order_revision bigint NOT NULL CHECK (order_revision > 0),
    final_order_revision bigint NOT NULL CHECK (final_order_revision >= order_revision),
    order_command_id bigint NOT NULL CHECK (order_command_id > 0),
    session_id bigint NOT NULL CHECK (session_id > 0),
    register_id bigint NOT NULL CHECK (register_id > 0),
    line_id numeric(20,0) NOT NULL CHECK (line_id > 0 AND line_id <= 18446744073709551615),
    quantity_thousandths bigint NOT NULL CHECK (quantity_thousandths > 0),
    disposition text NOT NULL CHECK (disposition IN ('restock', 'discard', 'quarantine')),
    refund_amount_minor bigint NOT NULL CHECK (refund_amount_minor >= 0),
    refund_allocations_json jsonb NOT NULL CHECK (jsonb_typeof(refund_allocations_json) = 'array'),
    variance_ids_json jsonb NOT NULL CHECK (jsonb_typeof(variance_ids_json) = 'array'),
    variance_reason text,
    post_close boolean NOT NULL,
    at_ms bigint NOT NULL CHECK (at_ms >= 0),
    PRIMARY KEY (store_id, request_key),
    UNIQUE (store_id, order_id, order_revision),
    FOREIGN KEY (store_id, order_id) REFERENCES baskrel_pos.sales,
    FOREIGN KEY (store_id, register_id, session_id) REFERENCES baskrel_pos.sessions (store_id, register_id, session_id)
);

CREATE TABLE baskrel_pos.abort_receipts (
    store_id bigint NOT NULL CHECK (store_id > 0),
    request_key text NOT NULL CHECK (btrim(request_key) <> '' AND octet_length(request_key) <= 128),
    order_id bigint NOT NULL CHECK (order_id > 0),
    session_id bigint NOT NULL CHECK (session_id > 0),
    register_id bigint NOT NULL CHECK (register_id > 0),
    order_revision bigint NOT NULL CHECK (order_revision >= 0),
    final_order_revision bigint NOT NULL CHECK (final_order_revision >= order_revision),
    reason text NOT NULL CHECK (btrim(reason) <> ''),
    refunds_json jsonb NOT NULL CHECK (jsonb_typeof(refunds_json) = 'array'),
    variance_ids_json jsonb NOT NULL CHECK (jsonb_typeof(variance_ids_json) = 'array'),
    variance_reason text,
    post_close boolean NOT NULL,
    at_ms bigint NOT NULL CHECK (at_ms >= 0),
    PRIMARY KEY (store_id, request_key),
    UNIQUE (store_id, order_id),
    FOREIGN KEY (store_id, order_id) REFERENCES baskrel_pos.sales,
    FOREIGN KEY (store_id, register_id, session_id) REFERENCES baskrel_pos.sessions (store_id, register_id, session_id)
);

CREATE TABLE baskrel_pos.sale_tenders (
    store_id bigint NOT NULL CHECK (store_id > 0),
    order_id bigint NOT NULL CHECK (order_id > 0),
    session_id bigint NOT NULL CHECK (session_id > 0),
    payment_id numeric(20,0) NOT NULL CHECK (payment_id > 0 AND payment_id <= 18446744073709551615),
    parent_payment_id numeric(20,0) CHECK (parent_payment_id IS NULL OR (parent_payment_id > 0 AND parent_payment_id <= 18446744073709551615)),
    direction text NOT NULL CHECK (direction IN ('capture', 'refund')),
    status text NOT NULL CHECK (status IN ('held', 'captured', 'released')),
    tender_code text NOT NULL CHECK (tender_code ~ '^[a-z0-9_-]{1,32}$'),
    tender_kind text NOT NULL CHECK (tender_kind IN ('cash', 'external_terminal', 'gift_card', 'promo', 'manual_other')),
    cash_rounding_eligible boolean NOT NULL DEFAULT false,
    tendered_minor bigint NOT NULL CHECK (tendered_minor >= 0),
    applied_minor bigint NOT NULL CHECK (applied_minor > 0),
    change_minor bigint NOT NULL DEFAULT 0 CHECK (change_minor >= 0),
    rounding_delta_minor bigint NOT NULL DEFAULT 0,
    external_ref_digest bytea CHECK (external_ref_digest IS NULL OR octet_length(external_ref_digest) = 32),
    gift_card_digest bytea CHECK (gift_card_digest IS NULL OR octet_length(gift_card_digest) = 32),
    post_close boolean NOT NULL DEFAULT false,
    actor bigint NOT NULL CHECK (actor > 0),
    at_ms bigint NOT NULL CHECK (at_ms >= 0),
    request_key text NOT NULL CHECK (btrim(request_key) <> '' AND octet_length(request_key) <= 128),
    PRIMARY KEY (store_id, payment_id),
    UNIQUE (store_id, order_id, payment_id),
    FOREIGN KEY (store_id, order_id) REFERENCES baskrel_pos.sales,
    FOREIGN KEY (store_id, session_id) REFERENCES baskrel_pos.sessions,
    CHECK (direction = 'refund' OR NOT post_close),
    CHECK (tender_kind IN ('external_terminal', 'manual_other') OR external_ref_digest IS NULL),
    CHECK (
        tendered_minor > 0
        OR (
            tender_kind = 'cash'
            AND applied_minor > 0
            AND change_minor = 0
            AND rounding_delta_minor = -applied_minor
        )
    ),
    CHECK (
        (direction = 'capture' AND parent_payment_id IS NULL)
        OR (
            direction = 'refund'
            AND parent_payment_id IS NOT NULL
            AND status = 'captured'
            AND change_minor = 0
            AND (tender_kind = 'cash' OR rounding_delta_minor = 0)
        )
    ),
    CHECK (tendered_minor::numeric - change_minor::numeric = applied_minor::numeric + rounding_delta_minor::numeric),
    CHECK (
        (
            tender_kind = 'gift_card'
            AND gift_card_digest IS NOT NULL
            AND gift_card_digest <> '\x0000000000000000000000000000000000000000000000000000000000000000'::bytea
        )
        OR (tender_kind <> 'gift_card' AND gift_card_digest IS NULL)
    )
);

CREATE INDEX pos_sale_tenders_by_session
    ON baskrel_pos.sale_tenders (store_id, session_id, status);

CREATE TABLE baskrel_pos.tender_reclassifications (
    store_id bigint NOT NULL CHECK (store_id > 0),
    reclassification_id bigint NOT NULL CHECK (reclassification_id > 0),
    order_id bigint NOT NULL CHECK (order_id > 0),
    payment_id numeric(20,0) NOT NULL CHECK (payment_id > 0 AND payment_id <= 18446744073709551615),
    from_tender_code text NOT NULL CHECK (from_tender_code ~ '^[a-z0-9_-]{1,32}$'),
    to_tender_code text NOT NULL CHECK (to_tender_code ~ '^[a-z0-9_-]{1,32}$'),
    amount_minor bigint NOT NULL CHECK (amount_minor > 0),
    reason text NOT NULL CHECK (btrim(reason) <> ''),
    post_close boolean NOT NULL DEFAULT false,
    actor bigint NOT NULL CHECK (actor > 0),
    at_ms bigint NOT NULL CHECK (at_ms >= 0),
    request_key text NOT NULL CHECK (btrim(request_key) <> '' AND octet_length(request_key) <= 128),
    PRIMARY KEY (store_id, reclassification_id),
    UNIQUE (store_id, request_key),
    FOREIGN KEY (store_id, order_id) REFERENCES baskrel_pos.sales,
    FOREIGN KEY (store_id, order_id, payment_id) REFERENCES baskrel_pos.sale_tenders (store_id, order_id, payment_id),
    CHECK (from_tender_code <> to_tender_code)
);

CREATE TABLE baskrel_pos.post_close_variances (
    store_id bigint NOT NULL CHECK (store_id > 0),
    variance_id bigint NOT NULL CHECK (variance_id > 0),
    register_id bigint NOT NULL CHECK (register_id > 0),
    session_id bigint NOT NULL CHECK (session_id > 0),
    order_id bigint CHECK (order_id IS NULL OR order_id > 0),
    tender_code text CHECK (tender_code IS NULL OR tender_code ~ '^[a-z0-9_-]{1,32}$'),
    delta_minor bigint NOT NULL CHECK (delta_minor <> 0 OR (order_id IS NOT NULL AND tender_code IS NOT NULL)),
    reason text NOT NULL CHECK (btrim(reason) <> ''),
    recorded_by bigint NOT NULL CHECK (recorded_by > 0),
    at_ms bigint NOT NULL CHECK (at_ms >= 0),
    request_key text NOT NULL CHECK (btrim(request_key) <> '' AND octet_length(request_key) <= 128),
    PRIMARY KEY (store_id, variance_id),
    UNIQUE (store_id, request_key),
    FOREIGN KEY (store_id, register_id) REFERENCES baskrel_pos.registers,
    FOREIGN KEY (store_id, register_id, session_id) REFERENCES baskrel_pos.sessions (store_id, register_id, session_id)
);

CREATE TABLE baskrel_pos.z_close_links (
    store_id bigint NOT NULL CHECK (store_id > 0),
    register_id bigint NOT NULL CHECK (register_id > 0),
    session_id bigint NOT NULL CHECK (session_id > 0),
    report text NOT NULL CHECK (report ~ '^[a-z0-9._-]{1,80}$'),
    local_day text NOT NULL CHECK (btrim(local_day) <> ''),
    currency char(3) NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    start_ms bigint NOT NULL CHECK (start_ms >= 0),
    end_ms bigint NOT NULL CHECK (end_ms > start_ms),
    fingerprint bytea NOT NULL CHECK (octet_length(fingerprint) = 32),
    summary_json jsonb NOT NULL,
    archived_by bigint NOT NULL CHECK (archived_by > 0),
    archived_at_ms bigint NOT NULL CHECK (archived_at_ms > 0),
    PRIMARY KEY (store_id, register_id, report, session_id),
    FOREIGN KEY (store_id, register_id) REFERENCES baskrel_pos.registers,
    FOREIGN KEY (store_id, register_id, session_id) REFERENCES baskrel_pos.sessions (store_id, register_id, session_id)
);

CREATE INDEX pos_z_close_links_by_store_day
    ON baskrel_pos.z_close_links (store_id, report, local_day, session_id);

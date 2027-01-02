-- One immutable set of rates (including explicit gaps) per accepted basket.
CREATE TABLE baskrel_reports.composition_costs (
    store bigint NOT NULL CHECK (store > 0),
    order_id bigint NOT NULL CHECK (order_id > 0),
    rates text NOT NULL,
    PRIMARY KEY (store, order_id)
);

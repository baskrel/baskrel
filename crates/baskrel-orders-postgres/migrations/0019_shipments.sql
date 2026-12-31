CREATE TABLE baskrel_orders.shipments (
    order_id bigint REFERENCES baskrel_orders.orders,
    shipment_id bigint CHECK (shipment_id > 0),
    order_revision bigint NOT NULL CHECK (order_revision >= 0),
    actor bigint NOT NULL CHECK (actor > 0),
    shipped_ms bigint NOT NULL CHECK (shipped_ms >= 0),
    carrier text NOT NULL CHECK (btrim(carrier) <> ''),
    tracking_number text NOT NULL CHECK (btrim(tracking_number) <> ''),
    PRIMARY KEY (order_id, shipment_id)
);

CREATE TABLE baskrel_orders.shipment_items (
    order_id bigint,
    shipment_id bigint,
    line_id numeric(20,0) CHECK (line_id BETWEEN 0 AND 18446744073709551615),
    unit bigint NOT NULL,
    thousandths bigint NOT NULL CHECK (thousandths > 0),
    PRIMARY KEY (order_id, shipment_id, line_id),
    FOREIGN KEY (order_id, shipment_id) REFERENCES baskrel_orders.shipments
);

-- Variant 0 supplies the store default. Quantities are in thousandths.
CREATE TABLE baskrel_inventory.low_stock_thresholds (
    variant_id bigint PRIMARY KEY CHECK (variant_id >= 0),
    threshold bigint NOT NULL CHECK (threshold >= 0)
);

CREATE TABLE baskrel_inventory.low_stock_alerts (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    location_id bigint NOT NULL,
    variant_id bigint NOT NULL,
    threshold bigint NOT NULL CHECK (threshold >= 0),
    available bigint NOT NULL CHECK (available BETWEEN 0 AND threshold),
    FOREIGN KEY (location_id, variant_id) REFERENCES baskrel_inventory.balances
);

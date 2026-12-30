CREATE SCHEMA baskrel_shipping;

CREATE TABLE baskrel_shipping.settings (
    store bigint PRIMARY KEY CHECK (store > 0),
    revision bigint NOT NULL CHECK (revision > 0),
    settings jsonb NOT NULL CHECK (jsonb_typeof(settings) = 'object')
);

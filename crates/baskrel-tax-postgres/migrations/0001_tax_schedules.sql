CREATE SCHEMA baskrel_tax;

CREATE TABLE baskrel_tax.schedules (
    schedule_id bigserial PRIMARY KEY,
    country text COLLATE "C" NOT NULL CHECK (country ~ '[^[:space:]]' AND btrim(country) = country AND country = upper(country) AND octet_length(country) <= 64),
    region text COLLATE "C" NOT NULL DEFAULT '' CHECK (btrim(region) = region AND region = upper(region) AND octet_length(region) <= 64),
    postal_prefix text COLLATE "C" NOT NULL DEFAULT '' CHECK (postal_prefix ~ '^[A-Z0-9]*$' AND octet_length(postal_prefix) <= 32),
    tax_class text COLLATE "C" NOT NULL CHECK (tax_class ~ '[^[:space:]]' AND btrim(tax_class) = tax_class AND tax_class = lower(tax_class) AND octet_length(tax_class) <= 64),
    kind text COLLATE "C" NOT NULL CHECK (kind IN ('taxable', 'zero_rated', 'exempt')),
    effective_from_ms bigint NOT NULL CHECK (effective_from_ms >= 0),
    effective_to_ms bigint CHECK (effective_to_ms IS NULL OR effective_to_ms > effective_from_ms),
    CHECK (postal_prefix = '' OR region <> '')
);

CREATE INDEX schedules_lookup_idx
    ON baskrel_tax.schedules (country, tax_class, region, postal_prefix, effective_from_ms);

CREATE TABLE baskrel_tax.schedule_rates (
    revision_id bigserial PRIMARY KEY,
    schedule_id bigint NOT NULL REFERENCES baskrel_tax.schedules (schedule_id),
    code text COLLATE "C" NOT NULL CHECK (code ~ '[^[:space:]]' AND btrim(code) = code AND code = upper(code) AND octet_length(code) <= 64),
    ppm integer NOT NULL CHECK (ppm BETWEEN 1 AND 1000000),
    compound boolean NOT NULL DEFAULT false,
    priority integer NOT NULL DEFAULT 0,
    UNIQUE (schedule_id, code)
);

CREATE INDEX schedule_rates_order_idx
    ON baskrel_tax.schedule_rates (schedule_id, compound, priority, revision_id);

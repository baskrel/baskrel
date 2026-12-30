CREATE TABLE baskrel_templates.schedules (
    store bigint NOT NULL CHECK (store > 0),
    kind text COLLATE "C" NOT NULL CHECK (kind IN ('banner', 'popup')),
    template_key text COLLATE "C" NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    start_at_ms bigint NOT NULL CHECK (start_at_ms >= 0),
    end_at_ms bigint NOT NULL CHECK (end_at_ms > start_at_ms),
    priority integer NOT NULL,
    enabled boolean NOT NULL,
    PRIMARY KEY (store, kind, template_key, revision),
    FOREIGN KEY (store, kind, template_key, revision)
        REFERENCES baskrel_templates.revisions (store, kind, template_key, revision)
        ON DELETE RESTRICT
);

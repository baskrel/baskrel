CREATE SCHEMA baskrel_templates;

CREATE TABLE baskrel_templates.revisions (
    store bigint NOT NULL CHECK (store > 0),
    kind text COLLATE "C" NOT NULL,
    template_key text COLLATE "C" NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    actor bigint NOT NULL CHECK (actor > 0),
    template jsonb NOT NULL,
    PRIMARY KEY (store, kind, template_key, revision)
);

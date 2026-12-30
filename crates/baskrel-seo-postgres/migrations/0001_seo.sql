CREATE SCHEMA baskrel_seo;

CREATE TABLE baskrel_seo.redirects (
    store bigint NOT NULL CHECK (store > 0),
    id bigint NOT NULL CHECK (id > 0),
    pattern text NOT NULL CHECK (octet_length(pattern) BETWEEN 1 AND 2048),
    kind text NOT NULL CHECK (kind IN ('exact', 'prefix', 'regex')),
    status integer NOT NULL CHECK (status IN (301, 302, 410)),
    target text NULL CHECK (target IS NULL OR octet_length(target) BETWEEN 1 AND 2048),
    priority integer NOT NULL,
    enabled boolean NOT NULL,
    hit_count bigint NOT NULL DEFAULT 0 CHECK (hit_count >= 0),
    last_hit_ms bigint NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    updated_at_ms bigint NOT NULL,
    PRIMARY KEY (store, id),
    CHECK ((status = 410) = (target IS NULL)),
    CHECK (kind <> 'regex' OR octet_length(pattern) <= 256)
);

CREATE UNIQUE INDEX redirects_store_kind_pattern_idx
    ON baskrel_seo.redirects (store, kind, pattern);

CREATE INDEX redirects_store_enabled_lookup_idx
    ON baskrel_seo.redirects (store, enabled, kind, priority, id);

CREATE TABLE baskrel_seo.editorial_overrides (
    store bigint NOT NULL CHECK (store > 0),
    canonical_path text NOT NULL CHECK (octet_length(canonical_path) BETWEEN 1 AND 2048),
    title_override text NULL CHECK (title_override IS NULL OR octet_length(title_override) BETWEEN 1 AND 512),
    description_override text NULL CHECK (description_override IS NULL OR octet_length(description_override) <= 2048),
    robots_index boolean NULL,
    robots_follow boolean NULL,
    robots_noarchive boolean NULL,
    robots_nosnippet boolean NULL,
    primary_category text NULL CHECK (primary_category IS NULL OR octet_length(primary_category) BETWEEN 1 AND 256),
    canonical_url_override text NULL CHECK (canonical_url_override IS NULL OR octet_length(canonical_url_override) BETWEEN 1 AND 2048),
    og_image_override text NULL CHECK (og_image_override IS NULL OR octet_length(og_image_override) BETWEEN 1 AND 2048),
    revision bigint NOT NULL CHECK (revision > 0),
    updated_at_ms bigint NOT NULL,
    PRIMARY KEY (store, canonical_path),
    CHECK (
        (robots_index IS NULL AND robots_follow IS NULL AND robots_noarchive IS NULL AND robots_nosnippet IS NULL)
        OR
        (robots_index IS NOT NULL AND robots_follow IS NOT NULL AND robots_noarchive IS NOT NULL AND robots_nosnippet IS NOT NULL)
    )
);

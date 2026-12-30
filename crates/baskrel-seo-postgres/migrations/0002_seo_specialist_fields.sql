ALTER TABLE baskrel_seo.editorial_overrides
    ADD COLUMN focus_keyword text NULL CHECK (focus_keyword IS NULL OR octet_length(focus_keyword) BETWEEN 1 AND 512),
    ADD COLUMN secondary_keywords text[] NOT NULL DEFAULT '{}' CHECK (coalesce(array_length(secondary_keywords, 1), 0) <= 20),
    ADD COLUMN meta_keywords_override text NULL CHECK (meta_keywords_override IS NULL OR octet_length(meta_keywords_override) BETWEEN 1 AND 2048),
    ADD COLUMN og_title_override text NULL CHECK (og_title_override IS NULL OR octet_length(og_title_override) BETWEEN 1 AND 2048),
    ADD COLUMN og_description_override text NULL CHECK (og_description_override IS NULL OR octet_length(og_description_override) <= 8192),
    ADD COLUMN og_image_alt_override text NULL CHECK (og_image_alt_override IS NULL OR octet_length(og_image_alt_override) BETWEEN 1 AND 2048),
    ADD COLUMN twitter_card_override text NULL CHECK (twitter_card_override IS NULL OR twitter_card_override IN ('summary', 'summary_large_image')),
    ADD COLUMN twitter_title_override text NULL CHECK (twitter_title_override IS NULL OR octet_length(twitter_title_override) BETWEEN 1 AND 2048),
    ADD COLUMN twitter_description_override text NULL CHECK (twitter_description_override IS NULL OR octet_length(twitter_description_override) <= 8192),
    ADD COLUMN twitter_image_override text NULL CHECK (twitter_image_override IS NULL OR octet_length(twitter_image_override) BETWEEN 1 AND 2048),
    ADD COLUMN robots_noimageindex boolean NULL,
    ADD COLUMN robots_max_snippet integer NULL CHECK (robots_max_snippet IS NULL OR robots_max_snippet >= -1),
    ADD COLUMN robots_max_image_preview text NULL CHECK (robots_max_image_preview IS NULL OR robots_max_image_preview IN ('none', 'standard', 'large')),
    ADD COLUMN robots_max_video_preview integer NULL CHECK (robots_max_video_preview IS NULL OR robots_max_video_preview >= -1),
    ADD COLUMN sitemap_exclude boolean NULL,
    ADD COLUMN notes text NULL CHECK (notes IS NULL OR octet_length(notes) <= 8192);

UPDATE baskrel_seo.editorial_overrides
SET robots_noimageindex = false
WHERE robots_index IS NOT NULL AND robots_noimageindex IS NULL;

ALTER TABLE baskrel_seo.editorial_overrides
    ADD CONSTRAINT editorial_overrides_robots_ext_check CHECK (
        (
            robots_index IS NULL
            AND robots_noimageindex IS NULL
            AND robots_max_snippet IS NULL
            AND robots_max_image_preview IS NULL
            AND robots_max_video_preview IS NULL
        )
        OR
        (
            robots_index IS NOT NULL
            AND robots_noimageindex IS NOT NULL
        )
    );

CREATE INDEX editorial_overrides_focus_keyword_idx
    ON baskrel_seo.editorial_overrides (store, lower(btrim(focus_keyword)))
    WHERE focus_keyword IS NOT NULL;

CREATE TABLE baskrel_seo.site_settings (
    store bigint PRIMARY KEY CHECK (store > 0),
    settings_json jsonb NOT NULL CHECK (jsonb_typeof(settings_json) = 'object'),
    revision bigint NOT NULL CHECK (revision > 0),
    updated_at_ms bigint NOT NULL
);

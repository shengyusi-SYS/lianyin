-- Keep the user's explicit choice even when it currently matches the default.
ALTER TABLE library ADD COLUMN playback_retention TEXT
    CHECK(playback_retention IN ('direct','cache','save'));

-- Provenance is local, not ownership. Removing a root cannot delete a private copy.
ALTER TABLE acquired_file_source ADD COLUMN origin_root TEXT;

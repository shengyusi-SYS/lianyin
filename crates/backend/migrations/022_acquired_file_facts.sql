-- Evidence belongs to the bytes, independent of catalog ownership and copies.
CREATE TABLE file_derivation (
    algorithm TEXT NOT NULL,
    digest TEXT NOT NULL,
    lossy_source INTEGER CHECK (lossy_source IN (0, 1)),
    upscaled INTEGER CHECK (upscaled IN (0, 1)),
    PRIMARY KEY (algorithm, digest),
    FOREIGN KEY (algorithm, digest) REFERENCES file_content_identity(algorithm, digest) ON DELETE CASCADE
);

-- The original ID is a historical reference, never a redirect target or a
-- membership grant. The same instance can observe different bytes over time.
CREATE TABLE acquired_file_source (
    instance_id TEXT NOT NULL REFERENCES music_resource_instance(id) ON DELETE CASCADE,
    algorithm TEXT NOT NULL,
    digest TEXT NOT NULL,
    original_music_id TEXT NOT NULL,
    source_basis TEXT NOT NULL,
    filtered_on_acquisition INTEGER CHECK (filtered_on_acquisition IN (0, 1)),
    PRIMARY KEY (instance_id, algorithm, digest, original_music_id, source_basis),
    FOREIGN KEY (algorithm, digest) REFERENCES file_content_identity(algorithm, digest) ON DELETE CASCADE
);
CREATE INDEX idx_acquired_file_source_content ON acquired_file_source(algorithm, digest);

-- Keep deferred basic-mode resources out of executable-work lookups.
-- These indexes derive from existing observation/policy facts; no second queue.
CREATE INDEX idx_resource_hash_requested ON music_resource_instance(id)
WHERE hash_state='pending' AND content_digest IS NULL AND music_id IS NOT NULL
  AND source_retired=0 AND availability IN ('unknown','available')
  AND hash_requested_revision=observation_revision;

CREATE INDEX idx_resource_hash_library ON music_resource_instance(library_id,id)
WHERE hash_state='pending' AND content_digest IS NULL AND music_id IS NOT NULL
  AND source_retired=0 AND availability IN ('unknown','available');

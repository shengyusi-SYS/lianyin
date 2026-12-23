-- Entry-specific references contain only wire-safe resource constraints and
-- source identities. Reachability and current permissions remain runtime facts.
-- Queue ownership is read from list_music, not duplicated in this binding.
CREATE TABLE zone_queue_entry_sources (
    entry_id TEXT PRIMARY KEY REFERENCES list_music(entry_id) ON DELETE CASCADE,
    sources TEXT NOT NULL
);

-- Preserve explicit metadata borrowing without inferring a byte identity.
-- Existing aliases have no recoverable requested/resolved evidence.
ALTER TABLE music_remote_alias ADD COLUMN resolved_remote_music_id TEXT;

-- Current source evidence is independent from adopted catalog metadata.
ALTER TABLE music_resource_instance ADD COLUMN source_basis TEXT;
ALTER TABLE music_resource_instance ADD COLUMN continuity_pending INTEGER NOT NULL DEFAULT 0;
ALTER TABLE music_resource_instance ADD COLUMN continuity_digest TEXT;
ALTER TABLE external_resource_instance ADD COLUMN source_basis TEXT;
ALTER TABLE external_resource_instance ADD COLUMN continuity_pending INTEGER NOT NULL DEFAULT 0;
ALTER TABLE external_resource_instance ADD COLUMN continuity_digest TEXT;
ALTER TABLE music_source_locator ADD COLUMN resource_facts TEXT;
ALTER TABLE music ADD COLUMN resource_revision INTEGER NOT NULL DEFAULT 1;
CREATE TRIGGER continuity_music_resource_instance_insert AFTER INSERT ON music_resource_instance BEGIN
 UPDATE music SET resource_revision=resource_revision+1 WHERE id=NEW.music_id;
END;
CREATE TRIGGER continuity_music_resource_instance_delete AFTER DELETE ON music_resource_instance BEGIN
 UPDATE music SET resource_revision=resource_revision+1 WHERE id=OLD.music_id;
END;
CREATE TRIGGER continuity_music_resource_instance_update AFTER UPDATE ON music_resource_instance BEGIN
 UPDATE music SET resource_revision=resource_revision+1 WHERE id=OLD.music_id;
 UPDATE music SET resource_revision=resource_revision+1 WHERE id=NEW.music_id;
END;
CREATE TRIGGER continuity_external_resource_instance_insert AFTER INSERT ON external_resource_instance BEGIN
 UPDATE music SET resource_revision=resource_revision+1 WHERE id=NEW.music_id;
END;
CREATE TRIGGER continuity_external_resource_instance_delete AFTER DELETE ON external_resource_instance BEGIN
 UPDATE music SET resource_revision=resource_revision+1 WHERE id=OLD.music_id;
END;
CREATE TRIGGER continuity_external_resource_instance_update AFTER UPDATE ON external_resource_instance BEGIN
 UPDATE music SET resource_revision=resource_revision+1 WHERE id=OLD.music_id;
 UPDATE music SET resource_revision=resource_revision+1 WHERE id=NEW.music_id;
END;
-- One prior scope is sufficient to publish its current correction after a rebind.
ALTER TABLE music_resource_instance ADD COLUMN previous_scope TEXT;
ALTER TABLE music_resource_instance ADD COLUMN previous_scope_revision INTEGER;
ALTER TABLE external_resource_instance ADD COLUMN previous_scope TEXT;
ALTER TABLE external_resource_instance ADD COLUMN previous_scope_revision INTEGER;
CREATE TRIGGER continuity_catalog_removed BEFORE DELETE ON music BEGIN
 UPDATE music_resource_instance SET previous_scope_revision=OLD.resource_revision+1 WHERE previous_scope=OLD.id;
 UPDATE external_resource_instance SET previous_scope_revision=OLD.resource_revision+1 WHERE previous_scope=OLD.id;
END;
ALTER TABLE music_source_locator ADD COLUMN resource_scope_updates TEXT;
ALTER TABLE music_resource_instance ADD COLUMN source_retired INTEGER NOT NULL DEFAULT 0;

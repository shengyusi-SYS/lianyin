-- Derived membership only: the locator JSON remains the sole fact authority.
CREATE TABLE resource_fact_locator (
    issuer TEXT NOT NULL,
    scope TEXT NOT NULL,
    endpoint_id TEXT NOT NULL,
    remote_music_id TEXT NOT NULL,
    PRIMARY KEY (issuer, scope, endpoint_id, remote_music_id),
    FOREIGN KEY (endpoint_id, remote_music_id)
        REFERENCES music_source_locator(endpoint_id, remote_music_id) ON DELETE CASCADE ON UPDATE CASCADE
);
CREATE INDEX idx_resource_fact_locator_source
    ON resource_fact_locator(endpoint_id, remote_music_id);

INSERT INTO resource_fact_locator
SELECT json_extract(j.value, '$.issuer'), json_extract(j.value, '$.scope'),
       l.endpoint_id, l.remote_music_id
FROM music_source_locator l, json_each(COALESCE(l.resource_facts, '[]')) j
UNION
SELECT json_extract(j.value, '$.issuer'), json_extract(j.value, '$.scope'),
       l.endpoint_id, l.remote_music_id
FROM music_source_locator l, json_each(COALESCE(l.resource_scope_updates, '[]')) j;

CREATE TRIGGER resource_fact_locator_insert AFTER INSERT ON music_source_locator BEGIN
    INSERT INTO resource_fact_locator
    SELECT json_extract(value, '$.issuer'), json_extract(value, '$.scope'),
           NEW.endpoint_id, NEW.remote_music_id
    FROM json_each(COALESCE(NEW.resource_facts, '[]'))
    UNION
    SELECT json_extract(value, '$.issuer'), json_extract(value, '$.scope'),
           NEW.endpoint_id, NEW.remote_music_id
    FROM json_each(COALESCE(NEW.resource_scope_updates, '[]'));
END;
CREATE TRIGGER resource_fact_locator_update
AFTER UPDATE OF endpoint_id, remote_music_id, resource_facts, resource_scope_updates ON music_source_locator BEGIN
    DELETE FROM resource_fact_locator
    WHERE (endpoint_id=OLD.endpoint_id AND remote_music_id=OLD.remote_music_id)
       OR (endpoint_id=NEW.endpoint_id AND remote_music_id=NEW.remote_music_id);
    INSERT INTO resource_fact_locator
    SELECT json_extract(value, '$.issuer'), json_extract(value, '$.scope'),
           NEW.endpoint_id, NEW.remote_music_id
    FROM json_each(COALESCE(NEW.resource_facts, '[]'))
    UNION
    SELECT json_extract(value, '$.issuer'), json_extract(value, '$.scope'),
           NEW.endpoint_id, NEW.remote_music_id
    FROM json_each(COALESCE(NEW.resource_scope_updates, '[]'));
END;

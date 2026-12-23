-- NULL uses the adopted description. Several original observations can
-- share one independent spelling of a second release on the same file.
ALTER TABLE catalog_position_member ADD COLUMN edition_id INTEGER;
DROP VIEW catalog_alternate_edition;
CREATE VIEW catalog_alternate_edition AS
  SELECT p.* FROM catalog_position_member p
  WHERE p.id=p.edition_id OR (p.edition_id IS NULL AND
      EXISTS(SELECT 1 FROM catalog_edition_index e WHERE e.id=p.id));

-- Preserve the exact scoped object behind just the credits that moved.
-- Reads keep the existing indexes on the projected membership. A delete or
-- replacement of a credit also retires its inference in the same transaction.
CREATE TABLE catalog_credit_origin (
    object_id TEXT NOT NULL,
    music_id TEXT NOT NULL,
    namespace TEXT NOT NULL,
    role TEXT NOT NULL,
    position INTEGER NOT NULL,
    source_id TEXT NOT NULL REFERENCES catalog_object(id),
    PRIMARY KEY(object_id,music_id,namespace,role,position),
    FOREIGN KEY(object_id,music_id,namespace,role,position)
        REFERENCES catalog_object_member(object_id,music_id,namespace,role,position)
        ON DELETE CASCADE ON UPDATE CASCADE
) WITHOUT ROWID;
CREATE INDEX idx_credit_origin_source ON catalog_credit_origin(source_id);
CREATE VIEW catalog_source_credit AS
 SELECT m.rowid AS credit_row,m.*,COALESCE(x.source_id,m.object_id) AS source_id
   FROM catalog_object_member m
   LEFT JOIN catalog_credit_origin x USING(object_id,music_id,namespace,role,position);

-- Only confirmed overlaps need a reverse lookup. A later song on either
-- release can contradict the match without editing the shared track.
CREATE TABLE catalog_release_overlap (
    member_id INTEGER NOT NULL REFERENCES catalog_position_member(id) ON DELETE CASCADE,
    object_id TEXT NOT NULL REFERENCES catalog_object(id),
    PRIMARY KEY(member_id,object_id)
) WITHOUT ROWID;
CREATE INDEX idx_release_overlap_object ON catalog_release_overlap(object_id);

-- Replace even a partially completed old traversal. The existing worker
-- reads live facts in bounded batches after activation, never on open.
DELETE FROM catalog_position_backfill;
INSERT INTO catalog_position_backfill
    SELECT 0, MAX(rowid) FROM music HAVING MAX(rowid) IS NOT NULL;

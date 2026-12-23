-- Queue/workspace edit receipts and deduplication cursors. Entry source
-- bindings follow in an additive migration; this registered schema stays fixed.
-- Sequences are decimal TEXT to retain the complete unsigned wire range;
-- comparisons are performed as u64 by the Queue transaction owner.
CREATE TABLE zone_queue_edit_cursor (
    queue_id TEXT NOT NULL REFERENCES music_list(id) ON DELETE CASCADE,
    caller TEXT NOT NULL,
    session TEXT NOT NULL,
    host_epoch TEXT NOT NULL,
    highwater TEXT NOT NULL,
    PRIMARY KEY (queue_id, caller, session)
);

CREATE TABLE zone_queue_edit_receipt (
    receipt_order INTEGER PRIMARY KEY AUTOINCREMENT,
    queue_id TEXT NOT NULL REFERENCES music_list(id) ON DELETE CASCADE,
    caller TEXT NOT NULL,
    session TEXT NOT NULL,
    sequence TEXT NOT NULL,
    payload TEXT NOT NULL,
    receipt TEXT NOT NULL,
    UNIQUE (queue_id, caller, session, sequence)
);
CREATE INDEX idx_zone_queue_edit_receipt_retention
    ON zone_queue_edit_receipt(queue_id, receipt_order);

-- Shared Queue membership/order. An empty workspace row is also the durable
-- legacy-import marker; JSON retains playback restore choices only.
CREATE TABLE zone_workspace (
    zone_id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0)
);
CREATE TABLE zone_workspace_queue (
    zone_id TEXT NOT NULL REFERENCES zone_workspace(zone_id) ON DELETE CASCADE,
    queue_id TEXT NOT NULL REFERENCES music_list(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    PRIMARY KEY (zone_id, queue_id),
    UNIQUE (zone_id, position)
);
CREATE INDEX idx_zone_workspace_queue_queue ON zone_workspace_queue(queue_id);

-- Includes FK cascades from physical Queue deletion. Versions are monotonic;
-- a multi-row membership change need not advance by exactly one.
CREATE TRIGGER zone_workspace_queue_insert_revision AFTER INSERT ON zone_workspace_queue
BEGIN
    UPDATE zone_workspace SET revision = revision + 1 WHERE zone_id = NEW.zone_id;
END;
CREATE TRIGGER zone_workspace_queue_delete_revision AFTER DELETE ON zone_workspace_queue
BEGIN
    UPDATE zone_workspace SET revision = revision + 1 WHERE zone_id = OLD.zone_id;
END;
CREATE TRIGGER zone_workspace_queue_order_revision AFTER UPDATE OF position ON zone_workspace_queue
WHEN OLD.position <> NEW.position
BEGIN
    UPDATE zone_workspace SET revision = revision + 1 WHERE zone_id = NEW.zone_id;
END;

CREATE TABLE zone_workspace_edit_cursor (
    zone_id TEXT NOT NULL REFERENCES zone_workspace(zone_id) ON DELETE CASCADE,
    caller TEXT NOT NULL,
    session TEXT NOT NULL,
    host_epoch TEXT NOT NULL,
    highwater TEXT NOT NULL,
    PRIMARY KEY (zone_id, caller, session)
);
-- Empty queue_id denotes a workspace edit. A nonempty ID is reserved for a
-- terminal Queue deletion result, whose lifetime must outlive that Queue.
CREATE TABLE zone_workspace_receipt (
    receipt_order INTEGER PRIMARY KEY AUTOINCREMENT,
    zone_id TEXT NOT NULL REFERENCES zone_workspace(zone_id) ON DELETE CASCADE,
    queue_id TEXT NOT NULL,
    caller TEXT NOT NULL,
    session TEXT NOT NULL,
    sequence TEXT NOT NULL,
    payload TEXT NOT NULL,
    receipt TEXT NOT NULL,
    UNIQUE (zone_id, queue_id, caller, session, sequence)
);
CREATE INDEX idx_zone_workspace_receipt_retention
    ON zone_workspace_receipt(zone_id, receipt_order);

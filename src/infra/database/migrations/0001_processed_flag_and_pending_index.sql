-- Version 1: track whether `analyze` has summarized a message and serve the pending scan by kind.

ALTER TABLE messages ADD COLUMN is_processed INTEGER NOT NULL DEFAULT 0;
DROP INDEX attachments_pending;
CREATE INDEX attachments_pending ON attachments (kind, id) WHERE transcribed = 0;

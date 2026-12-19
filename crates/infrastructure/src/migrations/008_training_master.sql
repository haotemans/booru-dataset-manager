-- Older clients cannot interpret master dimensions, retention or receipts.
-- Also guard a legacy connection opened before migration that rewrites media
-- metadata from a v7 struct and would silently strip the irreversible receipt.
CREATE TRIGGER training_master_receipt_immutable BEFORE UPDATE OF metadata ON media
WHEN json_extract(CASE WHEN json_valid(OLD.metadata) THEN OLD.metadata END,'$.training_master') IS NOT NULL
  AND json_extract(CASE WHEN json_valid(OLD.metadata) THEN OLD.metadata END,'$.training_master')
   IS NOT json_extract(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata END,'$.training_master')
BEGIN SELECT RAISE(ABORT,'immutable training master receipt'); END;
PRAGMA user_version=8;

-- V7 creates a deletion intention before moving/unlinking anything. Its
-- serialized media omits the receipt, so stop that write before the FS step.
CREATE TRIGGER training_master_delete_intent BEFORE INSERT ON deletion_journal
WHEN (SELECT json_extract(CASE WHEN json_valid(metadata) THEN metadata END,'$.training_master')
        FROM media WHERE id=NEW.media_id) IS NOT NULL
 AND (SELECT json_extract(metadata,'$.training_master') FROM media WHERE id=NEW.media_id)
   IS NOT json_extract(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata END,'$.StagedV2[0].training_master')
BEGIN SELECT RAISE(ABORT,'missing master deletion receipt'); END;
CREATE TRIGGER training_master_delete_intent_required BEFORE DELETE ON media
WHEN json_extract(CASE WHEN json_valid(OLD.metadata) THEN OLD.metadata END,'$.training_master') IS NOT NULL
 AND NOT EXISTS(SELECT 1 FROM deletion_journal j WHERE j.media_id=OLD.id AND
   json_extract(CASE WHEN json_valid(j.metadata) THEN j.metadata END,'$.StagedV2[0].training_master')
    IS json_extract(OLD.metadata,'$.training_master'))
BEGIN SELECT RAISE(ABORT,'missing master deletion intent'); END;

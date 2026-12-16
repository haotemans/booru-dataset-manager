-- Only installed inside a successful, explicit quarantine transaction.
-- Pinned separately from the catalog event feed. Do not change v1 in place.
CREATE INDEX bdm_recycle_guard_held ON agent_reviews(media_id) WHERE decision='recycled';

CREATE TRIGGER bdm_recycle_guard_journal_insert BEFORE INSERT ON deletion_journal
WHEN EXISTS(SELECT 1 FROM agent_reviews WHERE media_id=NEW.media_id AND decision='recycled')
BEGIN SELECT RAISE(ABORT,'restore_recycled_media_first'); END;
CREATE TRIGGER bdm_recycle_guard_journal_update BEFORE UPDATE ON deletion_journal
WHEN EXISTS(SELECT 1 FROM agent_reviews WHERE media_id=NEW.media_id AND decision='recycled')
BEGIN SELECT RAISE(ABORT,'restore_recycled_media_first'); END;

-- BEFORE DELETE alone is insufficient: REPLACE can suppress delete triggers.
CREATE TRIGGER bdm_recycle_guard_media_insert BEFORE INSERT ON media
WHEN EXISTS(SELECT 1 FROM agent_reviews WHERE media_id=NEW.id AND decision='recycled')
  OR EXISTS(SELECT 1 FROM media m JOIN agent_reviews r ON r.media_id=m.id WHERE m.md5=NEW.md5 AND r.decision='recycled')
BEGIN SELECT RAISE(ABORT,'restore_recycled_media_first'); END;
CREATE TRIGGER bdm_recycle_guard_media_update BEFORE UPDATE ON media
WHEN EXISTS(SELECT 1 FROM agent_reviews WHERE media_id IN (OLD.id,NEW.id) AND decision='recycled')
  OR (OLD.md5<>NEW.md5 AND EXISTS(SELECT 1 FROM media m JOIN agent_reviews r ON r.media_id=m.id WHERE m.md5=NEW.md5 AND r.decision='recycled'))
BEGIN SELECT RAISE(ABORT,'restore_recycled_media_first'); END;
CREATE TRIGGER bdm_recycle_guard_media_delete BEFORE DELETE ON media
WHEN EXISTS(SELECT 1 FROM agent_reviews WHERE media_id=OLD.id AND decision='recycled')
BEGIN SELECT RAISE(ABORT,'restore_recycled_media_first'); END;

CREATE TRIGGER bdm_recycle_guard_review_insert BEFORE INSERT ON agent_reviews
WHEN EXISTS(SELECT 1 FROM agent_reviews WHERE media_id=NEW.media_id AND decision='recycled')
BEGIN SELECT RAISE(ABORT,'restore_recycled_media_first'); END;
CREATE TRIGGER bdm_recycle_guard_review_delete BEFORE DELETE ON agent_reviews
WHEN OLD.decision='recycled'
BEGIN SELECT RAISE(ABORT,'restore_recycled_media_first'); END;
CREATE TRIGGER bdm_recycle_guard_review_update BEFORE UPDATE ON agent_reviews
WHEN OLD.decision='recycled' OR EXISTS(SELECT 1 FROM agent_reviews WHERE media_id=NEW.media_id AND decision='recycled')
BEGIN SELECT RAISE(ABORT,'restore_recycled_media_first'); END;

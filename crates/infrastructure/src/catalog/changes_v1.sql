-- Additive catalog extension v1. No source text or file paths enter the feed.
-- Readers re-query the authoritative topic; related row updates are invalidations.
CREATE TABLE bdm_catalog_evt_v1 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    topic TEXT NOT NULL,
    entity_id INTEGER NOT NULL,
    operation TEXT NOT NULL CHECK(operation IN ('insert','update','delete'))
);
CREATE TRIGGER bdm_catalog_evt_trim AFTER INSERT ON bdm_catalog_evt_v1
WHEN NEW.id % 64 = 0
BEGIN
    DELETE FROM bdm_catalog_evt_v1 WHERE id <= NEW.id - 8192;
END;
CREATE INDEX bdm_catalog_evt_pending ON analysis_jobs(media_id) WHERE state='pending';
CREATE INDEX bdm_catalog_evt_ready ON analysis_jobs(media_id) WHERE state IN ('pending','needs_model');
CREATE INDEX bdm_catalog_evt_reject ON agent_reviews(media_id) WHERE decision='reject';

CREATE TRIGGER bdm_catalog_evt_media_insert AFTER INSERT ON media
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('media',NEW.id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_media_update AFTER UPDATE ON media
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('media',NEW.id,'update');
END;
CREATE TRIGGER bdm_catalog_evt_media_delete AFTER DELETE ON media
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('media',OLD.id,'delete');
END;

CREATE TRIGGER bdm_catalog_evt_media_sources_insert AFTER INSERT ON media_sources
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('source',NEW.media_id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_media_sources_update AFTER UPDATE ON media_sources
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('source',NEW.media_id,'update');
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation)
    SELECT 'source',OLD.media_id,'update' WHERE OLD.media_id<>NEW.media_id;
END;
CREATE TRIGGER bdm_catalog_evt_media_sources_delete AFTER DELETE ON media_sources
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('source',OLD.media_id,'delete');
END;

CREATE TRIGGER bdm_catalog_evt_collection_media_insert AFTER INSERT ON collection_media
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('membership',NEW.media_id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_collection_media_update AFTER UPDATE ON collection_media
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('membership',NEW.media_id,'update');
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation)
    SELECT 'membership',OLD.media_id,'update' WHERE OLD.media_id<>NEW.media_id;
END;
CREATE TRIGGER bdm_catalog_evt_collection_media_delete AFTER DELETE ON collection_media
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('membership',OLD.media_id,'delete');
END;

CREATE TRIGGER bdm_catalog_evt_collections_insert AFTER INSERT ON collections
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('collection',NEW.id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_collections_update AFTER UPDATE ON collections
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('collection',NEW.id,'update');
END;
CREATE TRIGGER bdm_catalog_evt_collections_delete AFTER DELETE ON collections
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('collection',OLD.id,'delete');
END;

CREATE TRIGGER bdm_catalog_evt_text_artifacts_insert AFTER INSERT ON text_artifacts
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('annotation',NEW.media_id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_text_artifacts_update AFTER UPDATE ON text_artifacts
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('annotation',NEW.media_id,'update');
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation)
    SELECT 'annotation',OLD.media_id,'update' WHERE OLD.media_id<>NEW.media_id;
END;
CREATE TRIGGER bdm_catalog_evt_text_artifacts_delete AFTER DELETE ON text_artifacts
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('annotation',OLD.media_id,'delete');
END;

CREATE TRIGGER bdm_catalog_evt_agent_reviews_insert AFTER INSERT ON agent_reviews
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('review',NEW.media_id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_agent_reviews_update AFTER UPDATE ON agent_reviews
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('review',NEW.media_id,'update');
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation)
    SELECT 'review',OLD.media_id,'update' WHERE OLD.media_id<>NEW.media_id;
END;
CREATE TRIGGER bdm_catalog_evt_agent_reviews_delete AFTER DELETE ON agent_reviews
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('review',OLD.media_id,'delete');
END;

CREATE TRIGGER bdm_catalog_evt_media_quality_insert AFTER INSERT ON media_quality
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('quality',NEW.media_id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_media_quality_update AFTER UPDATE ON media_quality
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('quality',NEW.media_id,'update');
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation)
    SELECT 'quality',OLD.media_id,'update' WHERE OLD.media_id<>NEW.media_id;
END;
CREATE TRIGGER bdm_catalog_evt_media_quality_delete AFTER DELETE ON media_quality
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('quality',OLD.media_id,'delete');
END;

CREATE TRIGGER bdm_catalog_evt_ingest_jobs_insert AFTER INSERT ON ingest_jobs
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('download',NEW.id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_ingest_jobs_update AFTER UPDATE ON ingest_jobs
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('download',NEW.id,'update');
END;
CREATE TRIGGER bdm_catalog_evt_ingest_jobs_delete AFTER DELETE ON ingest_jobs
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('download',OLD.id,'delete');
END;

CREATE TRIGGER bdm_catalog_evt_agent_downloads_insert AFTER INSERT ON agent_downloads
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('download',NEW.id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_agent_downloads_update AFTER UPDATE OF state ON agent_downloads
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('download',NEW.id,'update');
END;
CREATE TRIGGER bdm_catalog_evt_agent_downloads_delete AFTER DELETE ON agent_downloads
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('download',OLD.id,'delete');
END;

CREATE TRIGGER bdm_catalog_evt_workflow_jobs_insert AFTER INSERT ON workflow_jobs
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('job',NEW.id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_workflow_jobs_update AFTER UPDATE ON workflow_jobs
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('job',NEW.id,'update');
END;
CREATE TRIGGER bdm_catalog_evt_workflow_jobs_delete AFTER DELETE ON workflow_jobs
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('job',OLD.id,'delete');
END;

CREATE TRIGGER bdm_catalog_evt_agent_jobs_insert AFTER INSERT ON agent_jobs
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('job',NEW.id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_agent_jobs_update AFTER UPDATE OF state ON agent_jobs
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('job',NEW.id,'update');
END;
CREATE TRIGGER bdm_catalog_evt_agent_jobs_delete AFTER DELETE ON agent_jobs
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('job',OLD.id,'delete');
END;

CREATE TRIGGER bdm_catalog_evt_agent_handoffs_insert AFTER INSERT ON agent_handoffs
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('handoff',NEW.job_id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_agent_handoffs_update AFTER UPDATE ON agent_handoffs
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('handoff',NEW.job_id,'update');
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation)
    SELECT 'handoff',OLD.job_id,'update' WHERE OLD.job_id<>NEW.job_id;
END;
CREATE TRIGGER bdm_catalog_evt_agent_handoffs_delete AFTER DELETE ON agent_handoffs
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('handoff',OLD.job_id,'delete');
END;

CREATE TRIGGER bdm_catalog_evt_agent_work_insert AFTER INSERT ON agent_work
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('work',NEW.job_id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_agent_work_update AFTER UPDATE OF stage,lease,generation ON agent_work
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('work',NEW.job_id,'update');
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation)
    SELECT 'work',OLD.job_id,'update' WHERE OLD.job_id<>NEW.job_id;
END;
CREATE TRIGGER bdm_catalog_evt_agent_work_delete AFTER DELETE ON agent_work
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('work',OLD.job_id,'delete');
END;

CREATE TRIGGER bdm_catalog_evt_tag_rules_insert AFTER INSERT ON tag_rules
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('tag_rules',NEW.id,'insert');
END;
CREATE TRIGGER bdm_catalog_evt_tag_rules_update AFTER UPDATE ON tag_rules
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('tag_rules',NEW.id,'update');
END;
CREATE TRIGGER bdm_catalog_evt_tag_rules_delete AFTER DELETE ON tag_rules
BEGIN
    INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) VALUES('tag_rules',OLD.id,'delete');
END;

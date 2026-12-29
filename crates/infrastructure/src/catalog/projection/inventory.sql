-- The media rows include the final file and thumbnail paths only during
-- background accounting. No original byte stream or tag body enters the UI.
WITH source AS (
  SELECT media_id,
         min(CASE WHEN post_id > 0 AND
                 ((provider='danbooru' AND lower(json_extract(metadata,'$.rating'))='g')
               OR (provider='gelbooru' AND lower(json_extract(metadata,'$.rating')) IN ('general','g')))
              THEN 1 ELSE 0 END) AS general,
         max(provider='danbooru') + 2*max(provider='gelbooru') + 4*max(provider='pixiv') AS sources
    FROM media_sources GROUP BY media_id
), reviewed AS (
  SELECT DISTINCT CASE WHEN action='agent_assessment' AND json_valid(metadata)
                       THEN json_extract(metadata,'$.media_id')
                       ELSE CAST(metadata AS INTEGER) END AS id
    FROM audit_log
   WHERE action IN ('desktop_keep','desktop_reject','agent_review_override','agent_assessment')
     AND date(created_at,'localtime')=date('now','localtime')
), art AS (
  SELECT media_id,
         max(CASE WHEN kind='tags' THEN CASE state WHEN 'complete' THEN 1 ELSE 2 END ELSE 0 END) AS tags,
         max(CASE WHEN kind='caption' THEN CASE state WHEN 'complete' THEN 1 ELSE 2 END ELSE 0 END) AS caption
    FROM text_artifacts
   WHERE is_current=1 AND kind IN ('tags','caption') AND state IN ('complete','needs_review')
     AND provenance NOT IN ('','local-normalization-v1') AND trim(content,char(9,10,11,12,13,32))<>''
   GROUP BY media_id
), current AS (
  SELECT m.id,m.metadata,m.keep,json_extract(m.metadata,'$.sha256') AS digest,
         CASE WHEN json_valid(q.provenance) THEN q.provenance ELSE '{}' END AS info,
         r.decision, r.report
    FROM media m
    LEFT JOIN media_quality q ON m.id=q.media_id
    LEFT JOIN agent_reviews r ON m.id=r.media_id AND r.image_sha256=json_extract(m.metadata,'$.sha256')
   WHERE coalesce(r.decision,'')<>'recycled'
)
SELECT m.id,
       coalesce(json_extract(m.metadata,'$.edit.dimensions[0]'),json_extract(m.metadata,'$.training_master.master_dimensions[0]'),json_extract(m.metadata,'$.post.image_width'),1),
       coalesce(json_extract(m.metadata,'$.edit.dimensions[1]'),json_extract(m.metadata,'$.training_master.master_dimensions[1]'),json_extract(m.metadata,'$.post.image_height'),1),
       CASE WHEN m.decision='reject' THEN 3 WHEN m.keep THEN 1 ELSE 2 END,
       CASE WHEN json_extract(m.info,'$.tags_image_sha256')<>m.digest THEN 0 ELSE coalesce(a.tags,0) END,
       CASE WHEN json_extract(m.info,'$.image_sha256')<>m.digest THEN 0 ELSE coalesce(a.caption,0) END,
       CASE WHEN json_extract(m.info,'$.image_sha256')=m.digest
              AND json_type(m.info,'$.aesthetics.rating.aesthetic_score') IN ('integer','real')
            THEN json_extract(m.info,'$.aesthetics.rating.aesthetic_score')
            WHEN json_valid(m.report) AND json_type(m.report,'$.aesthetic') IN ('integer','real')
            THEN json_extract(m.report,'$.aesthetic') END,
       coalesce(s.general,0) AND coalesce(json_extract(m.metadata,'$.post.id'),0)>0
         AND lower(coalesce(json_extract(m.metadata,'$.post.rating'),'')) IN ('g','general'),
       coalesce(s.sources,0), d.id IS NOT NULL,
       coalesce(json_extract(m.metadata,'$.path'),''),coalesce(json_extract(m.metadata,'$.thumbnail'),''),
       coalesce(substr(m.digest,1,16),''),
       CAST(substr(json_extract(m.metadata,'$.post.created_at'),1,4) AS INTEGER)
  FROM current m LEFT JOIN source s ON s.media_id=m.id
  LEFT JOIN art a ON a.media_id=m.id LEFT JOIN reviewed d ON d.id=m.id
 ORDER BY m.id

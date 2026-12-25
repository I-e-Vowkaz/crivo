-- Achados já publicados pelo app antigo, que os guardava em settings (`published.<run_id>`, com o
-- `-` do id trocado por `_`, valor `{"<seq>": <id do comentário>}`). Passam para
-- published_findings, para nenhum deles ser publicado de novo. As chaves antigas ficam.
INSERT OR IGNORE INTO published_findings (run_id, finding_seq, remote_id)
SELECT rr.id, CAST(j.key AS INTEGER), CAST(j.value AS TEXT)
FROM settings s
JOIN review_runs rr ON 'published.' || replace(lower(rr.id), '-', '_') = s.key
JOIN json_each(CASE WHEN json_valid(s.value_json) THEN s.value_json ELSE '{}' END) j
WHERE s.key LIKE 'published.%';

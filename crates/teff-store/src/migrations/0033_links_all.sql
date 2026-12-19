-- 0033_links_all: the view over `links` and the older columns that hold links.
-- [SOT:links:all] One view of every link: the new table and the older columns in the same shape.
CREATE VIEW links_all AS
SELECT from_id, rel, to_id, origin, evidence, created_at FROM links
UNION ALL
SELECT 'mem:' || source_id, kind, 'mem:' || target_id, 'recorded', NULL, created_at FROM memory_links
UNION ALL
SELECT 'mem:' || id, 'supersedes', 'mem:' || supersedes, 'recorded', NULL, created_at
FROM memories WHERE supersedes IS NOT NULL
UNION ALL
SELECT 'mem:' || m.id, 'cites',
  CASE
    WHEN j.value LIKE 'b:%' OR j.value LIKE 'f:%' OR j.value LIKE 'src:%' OR j.value LIKE 'tag:%'
      OR j.value LIKE 'agent:%' OR j.value LIKE 'mem:%' OR j.value LIKE 'dec:%' OR j.value LIKE 'turn:%'
      OR j.value LIKE 'run:%' OR j.value LIKE 'msg:%' OR j.value LIKE 'learn:%' OR j.value LIKE 'adr:%'
      OR j.value LIKE 'md:%' OR j.value LIKE 'sym:%' OR j.value LIKE 'commit:%' OR j.value LIKE 'c:%'
      THEN j.value
    WHEN instr(j.value, ':') > 0 THEN 'turn:' || j.value
    ELSE 'dec:' || j.value
  END,
  'recorded', NULL, m.created_at
FROM memories m, json_each(CASE WHEN json_valid(m.sources) THEN m.sources ELSE '[]' END) j
WHERE typeof(j.value) = 'text' AND j.value <> ''
UNION ALL
SELECT 'mem:' || m.id, 'cites', 'sym:' || j.value, 'recorded', NULL, m.created_at
FROM memories m, json_each(CASE WHEN json_valid(m.symbols) THEN m.symbols ELSE '[]' END) j
WHERE typeof(j.value) = 'text' AND j.value <> ''
UNION ALL
SELECT 'commit:' || c.sha, 'committed-in', 'turn:' || c.session_id || ':' || c.turn, 'recorded', NULL, c.at
FROM commits c WHERE c.session_id IS NOT NULL AND c.turn IS NOT NULL
UNION ALL
SELECT 'commit:' || c.sha, 'decided-by', 'dec:' || c.decision_id, 'recorded', NULL, c.at
FROM commits c WHERE c.decision_id IS NOT NULL;

-- Read-only views over a frozen copy of a swarm's SQLite index (schema 18, ekip/src/index.rs).
--
-- Every view is TEMP: it lives in the connection, never in the file. Use them from the sqlite3
-- shell on a copy opened read-only:
--
--     sqlite3 -readonly 'file:run.sqlite?mode=ro&immutable=1' -cmd '.read scripts/run-evidence.sql'
--
-- or through scripts/run-evidence.py, which opens the file the same way and runs these first.
--
-- The views select relational columns only. They never select events.event, events.blob,
-- agents.seed, spaces.rule, wakes.cursor, subs.filter or subs.cursor: message bodies, seeds and
-- filters stay out of every result. Times are milliseconds since the epoch, as in the index.
-- A NULL means the snapshot does not say; it is never written as 0.

-- Who a key is. An agent key is named by its first record that it answered with a proof, else by
-- its first record, as the kernel names it.
CREATE TEMP VIEW v_names AS
SELECT key, kind, name, agent_id FROM (
    -- a key may be recorded as a person more than once: one name for it
    SELECT DISTINCT p.key AS key, 'person' AS kind, 'person ' || substr(p.key, 1, 8) AS name, NULL AS agent_id, 0 AS rank
    FROM persons p
    UNION ALL
    SELECT a.key, 'agent', COALESCE(a.label, 'agent ' || substr(a.key, 1, 8)), a.id,
           ROW_NUMBER() OVER (PARTITION BY a.key ORDER BY EXISTS (SELECT 1 FROM proofs q WHERE q.agent = a.id AND q.by = a.key) DESC, a.seq)
    FROM agents a WHERE a.key NOT IN (SELECT key FROM persons)
) WHERE rank <= 1;

-- One row per close record, its usage read field by field. A field that is absent, null, or not a
-- non-negative integer is NULL here, and `usage_fault` says which.
CREATE TEMP VIEW v_close_usage AS
WITH c AS (
    SELECT cl.id, cl.wake, cl.how, cl.seq, cl.usage IS NOT NULL AS has_usage,
           CASE WHEN json_valid(cl.usage) AND json_type(cl.usage) = 'object' THEN cl.usage END AS u,
           cl.metered IS NOT NULL AS has_metered
    FROM closes cl
), f AS (
    SELECT c.*,
        CASE WHEN json_type(u, '$.reported_tokens') = 'integer' AND json_extract(u, '$.reported_tokens') >= 0 THEN json_extract(u, '$.reported_tokens') END AS total,
        CASE WHEN json_type(u, '$.reported_input') = 'integer' AND json_extract(u, '$.reported_input') >= 0 THEN json_extract(u, '$.reported_input') END AS input,
        CASE WHEN json_type(u, '$.reported_output') = 'integer' AND json_extract(u, '$.reported_output') >= 0 THEN json_extract(u, '$.reported_output') END AS output,
        CASE WHEN json_type(u, '$.reported_cached_read') = 'integer' AND json_extract(u, '$.reported_cached_read') >= 0 THEN json_extract(u, '$.reported_cached_read') END AS cache_read,
        CASE WHEN json_type(u, '$.reported_cached_write') = 'integer' AND json_extract(u, '$.reported_cached_write') >= 0 THEN json_extract(u, '$.reported_cached_write') END AS cache_write,
        CASE WHEN json_type(u, '$.reported_thought') = 'integer' AND json_extract(u, '$.reported_thought') >= 0 THEN json_extract(u, '$.reported_thought') END AS thought,
        CASE WHEN json_type(u, '$.reported_cost') = 'integer' AND json_extract(u, '$.reported_cost') >= 0 THEN json_extract(u, '$.reported_cost') END AS cost_millionths,
        CASE WHEN json_type(u, '$.context_sum') = 'integer' AND json_extract(u, '$.context_sum') >= 0 THEN json_extract(u, '$.context_sum') END AS context_sum,
        CASE WHEN json_type(u, '$.context_end') = 'integer' THEN json_extract(u, '$.context_end') END AS context_end,
        CASE WHEN json_type(u, '$.context_window') = 'integer' THEN json_extract(u, '$.context_window') END AS context_window,
        CASE WHEN json_type(u, '$.ms') = 'integer' THEN json_extract(u, '$.ms') END AS harness_ms,
        CASE WHEN json_type(u, '$.turns') = 'integer' THEN json_extract(u, '$.turns') END AS turns,
        CASE WHEN json_type(u, '$.tool_calls') = 'integer' THEN json_extract(u, '$.tool_calls') END AS tool_calls,
        json_type(u, '$.reported_tokens') IS NOT NULL AND json_type(u, '$.reported_tokens') != 'null' AS has_total_key,
        (SELECT group_concat(key, ',') FROM json_each(u)
          WHERE key IN ('reported_tokens', 'reported_input', 'reported_output', 'reported_cached_read', 'reported_cached_write', 'reported_cost', 'context_sum')
            AND NOT (type = 'integer' AND value >= 0) AND type != 'null') AS bad_fields
    FROM c
), s AS (
    SELECT f.*,
        total - output - cache_read - COALESCE(cache_write, 0) AS fresh
    FROM f
)
SELECT id AS close_id, wake AS wake_id, how, seq,
    has_usage, has_metered, total, input, output, cache_read, cache_write, thought, cost_millionths,
    context_sum, context_end, context_window, harness_ms, turns, tool_calls,
    -- what the close says about counts; missing is never zero
    CASE WHEN NOT has_usage THEN 'no-usage'
         WHEN u IS NULL THEN 'unreadable-usage'
         WHEN total > 0 THEN 'reported'
         WHEN total = 0 THEN 'reported-zero'
         WHEN NOT has_total_key AND context_sum > 0 THEN 'estimate-only'
         ELSE 'no-counts' END AS usage_status,
    -- the kernel's split (ekip/src/usage.rs): input may be exclusive or include one or both caches
    CASE WHEN total IS NULL OR total = 0 THEN NULL
         WHEN input IS NULL OR output IS NULL OR cache_read IS NULL THEN 'unsplit:missing-part'
         WHEN fresh < 0 THEN 'unsplit:parts-exceed-total'
         WHEN input - fresh IN (0, cache_read, COALESCE(cache_write, 0), cache_read + COALESCE(cache_write, 0)) THEN 'split'
         ELSE 'unsplit:input-disagrees' END AS split_status,
    CASE WHEN total > 0 AND input IS NOT NULL AND output IS NOT NULL AND cache_read IS NOT NULL AND fresh >= 0
              AND input - fresh IN (0, cache_read, COALESCE(cache_write, 0), cache_read + COALESCE(cache_write, 0))
         THEN fresh END AS fresh_input,
    bad_fields
FROM s;

-- One row per wake: the session it opened, when, by whom, and its first close if any.
CREATE TEMP VIEW v_sessions AS
WITH first_close AS (
    SELECT cu.*, ROW_NUMBER() OVER (PARTITION BY cu.wake_id ORDER BY cu.seq) AS nth,
           COUNT(*) OVER (PARTITION BY cu.wake_id) AS closes
    FROM v_close_usage cu
)
SELECT w.id AS wake_id, w.seq AS wake_seq, w.agent AS agent_id, a.key AS agent_key,
    COALESCE(n.name, a.label, 'unknown ' || substr(w.agent, 1, 8)) AS agent,
    a.body, a.model, a.effort, a.script IS NOT NULL AS is_script,
    ew.ms AS wake_ms, fc.close_id, ec.ms AS close_ms, fc.how,
    ec.ms - ew.ms AS wall_ms, fc.harness_ms, fc.closes, fc.seq AS close_seq,
    fc.usage_status, fc.split_status, fc.total, fc.input, fc.output, fc.cache_read, fc.cache_write,
    fc.thought, fc.cost_millionths, fc.context_sum, fc.context_end, fc.context_window, fc.turns, fc.tool_calls,
    -- uncached as the kernel counts a reported session: fresh input + cache writes + output, or the
    -- whole total when the parts do not add up; NULL when nothing was reported
    CASE WHEN fc.split_status = 'split' THEN fc.fresh_input + COALESCE(fc.cache_write, 0) + fc.output
         WHEN fc.split_status LIKE 'unsplit:%' THEN fc.total END AS uncached_reported,
    -- what the kernel's budget charges: the report, else the context estimate, else 100,000
    -- a script session has no model, and the budget leaves it out (agent.rs, usage_today)
    CASE WHEN fc.close_id IS NULL OR a.script IS NOT NULL THEN NULL
         WHEN fc.split_status = 'split' THEN fc.fresh_input + COALESCE(fc.cache_write, 0) + fc.output
         WHEN fc.split_status LIKE 'unsplit:%' THEN fc.total
         WHEN fc.usage_status = 'estimate-only' THEN fc.context_sum
         ELSE 100000 END AS uncached_charged,
    fc.bad_fields
FROM wakes w
LEFT JOIN events ew ON ew.seq = w.seq
LEFT JOIN agents a ON a.id = w.agent
LEFT JOIN v_names n ON n.key = a.key
LEFT JOIN first_close fc ON fc.wake_id = w.id AND fc.nth = 1
LEFT JOIN events ec ON ec.seq = fc.seq;

-- Session bounds in the log's order, taken once, as a table, at load: the snapshot is frozen, and
-- the views below nest too deep for SQLite otherwise. A session ends at its close. With no close
-- in the snapshot it ends at the agent's next wake at the latest, since an agent has at most one
-- session at a time; with no next wake either, it is open to the end of the snapshot. Placing a
-- post in a session, or a request while its recipient ran, compares sequence numbers, never
-- milliseconds: two events can share a millisecond, never a sequence number.
CREATE TEMP TABLE t_sessions AS
SELECT wake_id, wake_seq, wake_ms, agent_id, agent_key, close_id, close_seq, close_ms,
    LEAD(wake_seq) OVER (PARTITION BY agent_id ORDER BY wake_seq) AS next_wake_seq,
    COALESCE(close_seq, LEAD(wake_seq) OVER (PARTITION BY agent_id ORDER BY wake_seq)) AS end_seq
FROM v_sessions;

-- Model sessions with both ends known: the ones concurrency is measured over.
CREATE TEMP VIEW v_closed_sessions AS
SELECT * FROM v_sessions WHERE NOT is_script AND wake_ms IS NOT NULL AND close_ms IS NOT NULL;

-- The time from the first wake to the last close, cut at every wake and close, with how many
-- sessions and how many distinct agents were open in each piece. Gaps with none open are kept.
CREATE TEMP VIEW v_open_segments AS
WITH pts AS (SELECT wake_ms AS p FROM v_closed_sessions UNION SELECT close_ms FROM v_closed_sessions),
seg AS (SELECT p AS from_ms, LEAD(p) OVER (ORDER BY p) AS to_ms FROM pts)
SELECT seg.from_ms, seg.to_ms, seg.to_ms - seg.from_ms AS ms,
    (SELECT COUNT(*) FROM v_closed_sessions s WHERE s.wake_ms <= seg.from_ms AND s.close_ms >= seg.to_ms) AS open_sessions,
    (SELECT COUNT(DISTINCT s.agent_id) FROM v_closed_sessions s WHERE s.wake_ms <= seg.from_ms AND s.close_ms >= seg.to_ms) AS open_agents
FROM seg WHERE seg.to_ms IS NOT NULL;

-- The concurrency table: one row. Unrounded.
CREATE TEMP VIEW v_concurrency AS
SELECT (SELECT COUNT(*) FROM v_closed_sessions) AS closed_sessions,
    (SELECT COUNT(DISTINCT agent_id) FROM v_closed_sessions) AS agents,
    (SELECT MIN(wake_ms) FROM v_closed_sessions) AS from_ms,
    (SELECT MAX(close_ms) FROM v_closed_sessions) AS to_ms,
    SUM(ms) AS span_ms,
    CAST(SUM(open_sessions * ms) AS REAL) / NULLIF(SUM(ms), 0) AS mean_open,
    MAX(open_sessions) AS peak_open,
    100.0 * SUM(CASE WHEN open_agents = (SELECT COUNT(DISTINCT agent_id) FROM v_closed_sessions) THEN ms ELSE 0 END) / NULLIF(SUM(ms), 0) AS all_agents_open_pct,
    100.0 * SUM(CASE WHEN open_sessions = 0 THEN ms ELSE 0 END) / NULLIF(SUM(ms), 0) AS none_open_pct
FROM v_open_segments;

-- Model-session closes in the order they landed, with the running sum the budget would have seen
-- and how many other sessions were still open at that moment.
CREATE TEMP VIEW v_cumulative_usage AS
SELECT ROW_NUMBER() OVER (ORDER BY s.close_ms, s.wake_seq) AS nth, s.wake_id, s.close_id, s.agent, s.close_ms,
    s.usage_status, s.uncached_reported, s.uncached_charged,
    SUM(COALESCE(s.uncached_reported, 0)) OVER (ORDER BY s.close_ms, s.wake_seq ROWS UNBOUNDED PRECEDING) AS cum_reported,
    SUM(s.uncached_charged) OVER (ORDER BY s.close_ms, s.wake_seq ROWS UNBOUNDED PRECEDING) AS cum_charged,
    (SELECT COUNT(*) FROM v_sessions o WHERE o.wake_id != s.wake_id AND o.wake_ms <= s.close_ms
        AND (o.close_ms IS NULL OR o.close_ms > s.close_ms)) AS others_open
FROM v_sessions s WHERE s.close_ms IS NOT NULL AND NOT s.is_script;

-- Recruitment: when each agent record was written, by whom, when it first woke and closed.
CREATE TEMP VIEW v_agents AS
SELECT a.id AS agent_id, a.key AS agent_key, COALESCE(n.name, a.label, 'agent ' || substr(a.key, 1, 8)) AS agent,
    a.body, a.model, a.effort, a.script IS NOT NULL AS is_script, a.sealed,
    a.by AS spawned_by, COALESCE(sp.name, 'unknown ' || substr(a.by, 1, 8)) AS spawner,
    e.id AS spawn_event_id, e.ms AS spawn_ms,
    EXISTS (SELECT 1 FROM proofs q WHERE q.agent = a.id AND q.by = a.key) AS answered,
    (SELECT MIN(s.wake_ms) FROM v_sessions s WHERE s.agent_id = a.id) AS first_wake_ms,
    (SELECT s.wake_id FROM v_sessions s WHERE s.agent_id = a.id ORDER BY s.wake_ms LIMIT 1) AS first_wake_id,
    (SELECT MAX(s.close_ms) FROM v_sessions s WHERE s.agent_id = a.id) AS last_close_ms,
    (SELECT COUNT(*) FROM v_sessions s WHERE s.agent_id = a.id) AS sessions,
    (SELECT COUNT(*) FROM v_sessions s WHERE s.agent_id = a.id AND s.close_ms IS NULL) AS open_sessions,
    (SELECT COUNT(*) FROM v_sessions s WHERE s.wake_ms <= e.ms AND (s.close_ms IS NULL OR s.close_ms > e.ms)) AS sessions_open_at_spawn,
    (SELECT SUM(s.uncached_reported) FROM v_sessions s WHERE s.agent_id = a.id) AS uncached_reported,
    (SELECT SUM(s.cache_read) FROM v_sessions s WHERE s.agent_id = a.id) AS cache_read,
    (SELECT SUM(s.cache_write) FROM v_sessions s WHERE s.agent_id = a.id) AS cache_write,
    (SELECT COUNT(*) FROM v_sessions s WHERE s.agent_id = a.id AND s.usage_status != 'reported') AS sessions_without_report
FROM agents a
LEFT JOIN events e ON e.seq = a.seq
LEFT JOIN v_names n ON n.key = a.key
LEFT JOIN v_names sp ON sp.key = a.by;

-- How long each pair of agents had sessions open at the same time.
CREATE TEMP VIEW v_agent_overlap AS
SELECT x.agent AS agent_a, y.agent AS agent_b,
    SUM(MAX(0, MIN(x.close_ms, y.close_ms) - MAX(x.wake_ms, y.wake_ms))) AS overlap_ms
FROM v_closed_sessions x JOIN v_closed_sessions y ON x.agent_id < y.agent_id
GROUP BY x.agent_id, y.agent_id;

-- Which events carry a file, taken once here so that no view reads events.blob: the `sql` command
-- refuses every read of a private column, inside a view or not.
CREATE TEMP TABLE has_file AS SELECT seq FROM events WHERE blob IS NOT NULL;

-- Posts: events outside the kernel space. Metadata only, never the body.
CREATE TEMP VIEW v_posts AS
SELECT e.id AS event_id, e.seq, e.ms, e.by AS writer_key, COALESCE(n.name, 'unknown ' || substr(e.by, 1, 8)) AS writer,
    e.space AS space_id, COALESCE(sp.name, 'unknown ' || substr(e.space, 1, 8)) AS space, sp.owner IS NOT NULL AS journal,
    e.origin, e.tainted, e.seq IN (SELECT seq FROM has_file) AS has_file,
    (SELECT COUNT(*) FROM refs r WHERE r.seq = e.seq) AS refs_out,
    (SELECT group_concat(t.tag, ' ') FROM tags t WHERE t.seq = e.seq AND t.tag NOT LIKE '@%' AND length(t.tag) < 64) AS tags
FROM events e
LEFT JOIN v_names n ON n.key = e.by
LEFT JOIN spaces sp ON sp.id = e.space
WHERE e.space != 'kernel';

-- Every @mention on a post, with what the mentioned agent did around it. A later wake is the
-- earliest the agent could have read it: the snapshot cannot show that it did.
CREATE TEMP VIEW v_mentions AS
WITH m AS (
    SELECT p.event_id, p.seq, p.ms, p.writer_key, p.writer, p.space, p.journal, p.origin, p.tainted,
        substr(t.tag, 2) AS target_key,
        EXISTS (SELECT 1 FROM tags r WHERE r.seq = p.seq AND r.tag = 'review-request') AS review_request
    FROM v_posts p JOIN tags t ON t.seq = p.seq AND t.tag LIKE '@%'
), j AS (
    SELECT m.*, n.kind AS target_kind, COALESCE(n.name, 'unknown ' || substr(m.target_key, 1, 8)) AS target, n.agent_id AS target_agent,
        (SELECT s.wake_id FROM t_sessions s WHERE s.agent_key = m.target_key AND s.wake_seq > m.seq ORDER BY s.wake_seq LIMIT 1) AS next_wake_id,
        (SELECT s.wake_ms FROM t_sessions s WHERE s.agent_key = m.target_key AND s.wake_seq > m.seq ORDER BY s.wake_seq LIMIT 1) AS next_wake_ms,
        (SELECT s.wake_id FROM t_sessions s WHERE s.agent_key = m.target_key AND s.wake_seq < m.seq
            AND (s.end_seq IS NULL OR s.end_seq > m.seq) ORDER BY s.wake_seq DESC LIMIT 1) AS open_wake_id,
        (SELECT s.close_id FROM t_sessions s WHERE s.agent_key = m.target_key AND s.close_seq < m.seq ORDER BY s.close_seq DESC LIMIT 1) AS prev_close_id,
        (SELECT MAX(s.close_ms) FROM v_sessions s WHERE s.agent_key = m.target_key) AS target_last_close_ms
    FROM m LEFT JOIN v_names n ON n.key = m.target_key
)
SELECT j.*, j.next_wake_ms - j.ms AS wait_ms,
    CASE WHEN j.target_kind IS NULL THEN 'unknown-target'
         WHEN j.target_kind = 'person' THEN 'to-person'
         WHEN j.target_key = j.writer_key THEN 'self'
         WHEN j.next_wake_id IS NOT NULL THEN 'later-wake'
         WHEN j.open_wake_id IS NOT NULL THEN 'open-session-only'
         ELSE 'no-later-wake' END AS status
FROM j;

-- What the snapshot holds and what it lacks, as counts.
CREATE TEMP VIEW v_coverage AS
SELECT 'wakes' AS item, COUNT(*) AS n FROM wakes
UNION ALL SELECT 'wakes without a close', COUNT(*) FROM v_sessions WHERE close_id IS NULL
UNION ALL SELECT 'wakes without their event', COUNT(*) FROM v_sessions WHERE wake_ms IS NULL
UNION ALL SELECT 'wakes of an agent not in the snapshot', COUNT(*) FROM v_sessions WHERE agent_key IS NULL
UNION ALL SELECT 'wakes closed more than once', COUNT(*) FROM v_sessions WHERE closes > 1
UNION ALL SELECT 'closes of a wake not in the snapshot', COUNT(*) FROM closes WHERE wake NOT IN (SELECT id FROM wakes)
UNION ALL SELECT 'closes before their wake', COUNT(*) FROM v_sessions WHERE close_ms < wake_ms
UNION ALL SELECT 'script sessions (not model sessions)', COUNT(*) FROM v_sessions WHERE is_script
UNION ALL SELECT 'usage: ' || usage_status, COUNT(*) FROM v_sessions WHERE usage_status IS NOT NULL GROUP BY usage_status
UNION ALL SELECT 'split: ' || split_status, COUNT(*) FROM v_sessions WHERE split_status IS NOT NULL GROUP BY split_status
UNION ALL SELECT 'closes with malformed usage fields', COUNT(*) FROM v_sessions WHERE bad_fields IS NOT NULL
UNION ALL SELECT 'closes with no cost report', COUNT(*) FROM v_sessions WHERE close_id IS NOT NULL AND cost_millionths IS NULL
UNION ALL SELECT 'closes with no cache-write field', COUNT(*) FROM v_sessions WHERE usage_status = 'reported' AND cache_write IS NULL
UNION ALL SELECT 'closes metered by the proxy', COUNT(*) FROM closes WHERE metered IS NOT NULL
UNION ALL SELECT 'agents with no model recorded', COUNT(*) FROM agents WHERE model IS NULL AND script IS NULL
UNION ALL SELECT 'refs to events not in the snapshot', COUNT(*) FROM refs WHERE ref NOT IN (SELECT id FROM events)
UNION ALL SELECT 'posts', COUNT(*) FROM v_posts
UNION ALL SELECT 'posts in a space not in the snapshot', COUNT(*) FROM v_posts WHERE space LIKE 'unknown %'
UNION ALL SELECT 'posts by an unknown writer', COUNT(*) FROM v_posts WHERE writer LIKE 'unknown %'
UNION ALL SELECT 'posts from outside or tainted', COUNT(*) FROM v_posts WHERE origin = 'outside' OR tainted;

-- ------------------------------------------------------------------ requests and repeat wakes
--
-- Did anyone handle a request, and was the next wake worth it? Each step below is a separate
-- column, each with the event that supports it, and each says when the snapshot cannot tell.
-- How the kernel decides a wake (ekip/src/agent.rs, `triggers_seen` and `open_wake`):
--   * a wake record refers to the agent's record, its digest (a hash, not an event), EVERY live
--     subscription (all are spent, not only one that fired) and up to 64 events that caused it;
--   * a mention by a person, by the agent's spawner or by an agent it spawned is looked for from
--     the cursor of the agent's last wake, whatever cursor its subscriptions carry;
--   * any other event wakes it only through a subscription, from that subscription's cursor or,
--     with none, from the last wake's cursor;
--   * a session that ended well and wrote nothing its spawner reads has its last words posted
--     for it, by its key, after its close, mentioning its spawner (`send_last_words`).

-- Tables the snapshot lacks, filled in by run-evidence.py before the views load. From the sqlite3
-- shell it is empty, which says every table is there.
CREATE TEMP TABLE IF NOT EXISTS absent_tables(name TEXT PRIMARY KEY);

-- Cursor comparisons from a sidecar (`*.cursor-facts.json`), each checked by run-evidence.py
-- against this snapshot before it is put here: its wake, post, subscription and previous wake
-- must be what they claim. Empty without a sidecar, and then nothing is known of cursors.
CREATE TEMP TABLE IF NOT EXISTS cursor_facts(wake_seq INTEGER NOT NULL, post_seq INTEGER NOT NULL, subscription_seq INTEGER,
    previous_wake_seq INTEGER, explicit_cursor INTEGER, subscription_cursor_past_post INTEGER, previous_wake_cursor_past_post INTEGER);

-- Each wake with the agent's previous wake and how that one closed.
CREATE TEMP VIEW v_wake_history AS
SELECT s.wake_id, s.wake_seq, s.wake_ms, s.agent_id, s.agent_key, s.agent, s.close_id, s.close_seq, s.close_ms, s.how,
    s.closes, s.usage_status, s.uncached_reported, s.uncached_charged, s.is_script,
    a.by AS spawner_key,
    LAG(s.wake_id) OVER w AS prev_wake_id, LAG(s.wake_seq) OVER w AS prev_wake_seq, LAG(s.wake_ms) OVER w AS prev_wake_ms,
    LAG(s.close_seq) OVER w AS prev_close_seq, LAG(s.close_ms) OVER w AS prev_close_ms, LAG(s.how) OVER w AS prev_how,
    ROW_NUMBER() OVER w AS nth
FROM v_sessions s LEFT JOIN agents a ON a.id = s.agent_id
WINDOW w AS (PARTITION BY s.agent_id ORDER BY s.wake_seq);

-- Every reference of a wake record, and what it is. A wake names one digest, which is never an
-- event: a second reference to something not in the snapshot is a cause the snapshot lacks.
CREATE TEMP VIEW v_wake_refs AS
SELECT h.wake_id, h.wake_seq, r.ref, e.seq AS ref_seq,
    CASE WHEN r.ref = h.agent_id THEN 'agent-record'
         WHEN r.ref IN (SELECT id FROM subs) THEN 'subscription'
         WHEN e.seq IS NULL THEN 'not-in-snapshot'
         WHEN e.space = 'kernel' AND 'subs' IN (SELECT name FROM absent_tables) THEN 'kernel-record-unsure'
         ELSE 'trigger' END AS role
FROM v_wake_history h JOIN refs r ON r.seq = h.wake_seq LEFT JOIN events e ON e.id = r.ref;

-- Which posts the node wrote for an agent: by its key, while none of its sessions was open,
-- after one closed. With a mention of its spawner that is the shape of last words; without one
-- it is still not something a session wrote, and is kept apart. A session whose close is not in
-- the snapshot ends at the agent's next wake (t_sessions), so it never takes in later posts.
CREATE TEMP TABLE t_post_sessions AS
SELECT p.event_id, p.seq, p.ms, p.writer_key, p.journal,
    (SELECT s.wake_id FROM t_sessions s WHERE s.agent_key = p.writer_key AND s.wake_seq < p.seq
        AND (s.end_seq IS NULL OR s.end_seq > p.seq) ORDER BY s.wake_seq DESC LIMIT 1) AS in_wake_id,
    (SELECT s.wake_id FROM t_sessions s WHERE s.agent_key = p.writer_key AND s.close_seq < p.seq ORDER BY s.close_seq DESC LIMIT 1) AS after_close_of,
    (SELECT s.close_ms FROM t_sessions s WHERE s.agent_key = p.writer_key AND s.close_seq < p.seq ORDER BY s.close_seq DESC LIMIT 1) AS after_close_ms,
    EXISTS (SELECT 1 FROM agents a JOIN tags t ON t.seq = p.seq AND t.tag = '@' || a.by WHERE a.key = p.writer_key) AS mentions_spawner
FROM v_posts p WHERE p.writer_key IN (SELECT key FROM agents);

CREATE TEMP VIEW v_post_sessions AS SELECT * FROM t_post_sessions;

-- Posts by an agent's key outside its sessions. `last-words` is the automatic notice; the views
-- below call only that one automatic, and show the other kind as `notice_kind` beside it.
CREATE TEMP VIEW v_auto_notices AS
SELECT event_id, seq, ms, writer_key, after_close_of AS closed_wake_id, ms - after_close_ms AS after_close_ms,
    CASE WHEN mentions_spawner THEN 'last-words' ELSE 'outside-a-session' END AS kind
FROM t_post_sessions WHERE in_wake_id IS NULL AND after_close_of IS NOT NULL;

-- Posts a session wrote itself: not a journal entry, not one the node wrote for it.
CREATE TEMP VIEW v_session_posts AS
SELECT ps.event_id, ps.seq, ps.ms, ps.writer_key, ps.in_wake_id AS wake_id
FROM t_post_sessions ps WHERE ps.in_wake_id IS NOT NULL AND NOT ps.journal;

-- One row per cause a wake names, with the five things kept apart: when the cause was posted,
-- whether the agent was running then, what the agent did about it before, what woke it, and
-- when it woke. Every column that rests on an event names it. Two kinds of sign are kept apart:
--   seen     where the cursors stood. A cursor past a post does not show the agent read it: a
--            query's cursor passes every indexed event when its page is not full, whatever its
--            filter left out (kernel.rs, `query`)
--   handled  what the agent posted about it, after it and before this wake
CREATE TEMP VIEW v_wake_causes AS
WITH c AS (
    SELECT h.*, wr.ref AS trigger_id, e.seq AS trigger_seq, e.ms AS trigger_ms, e.by AS writer_key, e.origin,
        COALESCE(n.name, 'unknown ' || substr(e.by, 1, 8)) AS writer,
        EXISTS (SELECT 1 FROM tags t WHERE t.seq = e.seq AND t.tag = '@' || h.agent_key) AS mentions_recipient,
        EXISTS (SELECT 1 FROM tags t WHERE t.seq = e.seq AND t.tag = 'review-request') AS review_request,
        (SELECT a.kind FROM v_auto_notices a WHERE a.event_id = e.id) AS notice_kind
    FROM v_wake_history h
    JOIN v_wake_refs wr ON wr.wake_id = h.wake_id AND wr.role = 'trigger'
    JOIN events e ON e.id = wr.ref
    LEFT JOIN v_names n ON n.key = e.by
), d AS (
    SELECT c.*,
        CASE WHEN prev_wake_id IS NULL THEN 'no-previous-wake'
             WHEN prev_close_seq IS NULL THEN 'previous-not-closed'
             WHEN trigger_seq > prev_close_seq THEN 'after-previous-close'
             WHEN trigger_seq > prev_wake_seq THEN 'during-previous-session'
             ELSE 'before-previous-wake' END AS timing,
        CASE WHEN NOT mentions_recipient THEN 'not-a-mention'
             WHEN origin = 'person' THEN 'person-mention'
             WHEN writer_key = spawner_key AND spawner_key != agent_key THEN 'spawner-mention'
             WHEN writer_key IN (SELECT k.key FROM agents k WHERE k.by = c.agent_key AND k.key != c.agent_key
                                 AND EXISTS (SELECT 1 FROM proofs q WHERE q.agent = k.id AND q.by = k.key)) THEN 'child-mention'
             ELSE 'other-mention' END AS path,
        -- the recipient's session open when the cause was posted
        (SELECT s.wake_id FROM t_sessions s WHERE s.agent_id = c.agent_id AND s.wake_seq < c.trigger_seq
            AND (s.end_seq IS NULL OR s.end_seq > c.trigger_seq) ORDER BY s.wake_seq DESC LIMIT 1) AS running_wake_id
    FROM c
), x AS (
SELECT d.wake_id, d.wake_seq, d.wake_ms, d.agent_id, d.agent_key, d.agent, d.close_seq, d.how,
    d.trigger_id, d.trigger_seq, d.trigger_ms, d.writer_key, d.writer, d.origin, d.review_request,
    d.notice_kind, COALESCE(d.notice_kind = 'last-words', 0) AS automatic_notice,
    d.prev_wake_id, d.prev_wake_seq, d.prev_close_seq, d.prev_how, d.timing, d.path,
    d.path IN ('person-mention', 'spawner-mention', 'child-mention') AS bypasses_subscription_cursor,
    d.running_wake_id, (SELECT wake_seq FROM t_sessions WHERE wake_id = d.running_wake_id) AS running_wake_seq,
    d.wake_ms - d.trigger_ms AS delay_ms,
    -- what the agent's sessions posted after the cause and before this wake: a post that refers
    -- to it, or one that names its writer. The second may be about anything
    (SELECT sp.event_id FROM v_session_posts sp JOIN refs r ON r.seq = sp.seq AND r.ref = d.trigger_id
        WHERE sp.writer_key = d.agent_key AND sp.seq > d.trigger_seq AND sp.seq < d.wake_seq ORDER BY sp.seq LIMIT 1) AS prev_reply_by_ref,
    (SELECT sp.seq FROM v_session_posts sp JOIN tags t ON t.seq = sp.seq AND t.tag = '@' || d.writer_key
        WHERE sp.writer_key = d.agent_key AND sp.seq > d.trigger_seq AND sp.seq < d.wake_seq ORDER BY sp.seq LIMIT 1) AS prev_mention_back_seq,
    -- the agent's last post naming the writer before the cause: the writer's mentions of the agent
    -- after it were all waiting on an answer
    (SELECT MAX(sp.seq) FROM v_session_posts sp JOIN tags t ON t.seq = sp.seq AND t.tag = '@' || d.writer_key
        WHERE sp.writer_key = d.agent_key AND sp.seq < d.trigger_seq) AS answered_writer_before_seq,
    -- and what this session did about it
    (SELECT sp.event_id FROM v_session_posts sp JOIN refs r ON r.seq = sp.seq AND r.ref = d.trigger_id
        WHERE sp.wake_id = d.wake_id ORDER BY sp.seq LIMIT 1) AS this_reply_by_ref,
    -- the cursor comparisons, if a checked sidecar gave any for this pair. A subscription with no
    -- explicit cursor is matched from the previous wake's cursor, so that comparison stands for it
    (SELECT COUNT(*) FROM cursor_facts f WHERE f.wake_seq = d.wake_seq AND f.post_seq = d.trigger_seq) AS cursor_facts,
    (SELECT COUNT(*) FROM v_wake_refs w WHERE w.wake_id = d.wake_id AND w.role = 'subscription') AS subscriptions_named,
    (SELECT COUNT(DISTINCT f.subscription_seq) FROM cursor_facts f WHERE f.wake_seq = d.wake_seq AND f.post_seq = d.trigger_seq
        AND f.subscription_seq IS NOT NULL) AS subscriptions_compared,
    (SELECT MIN(f.subscription_cursor_past_post) FROM cursor_facts f WHERE f.wake_seq = d.wake_seq AND f.post_seq = d.trigger_seq
        AND f.subscription_seq IS NOT NULL AND f.explicit_cursor = 1) AS explicit_cursors_min,
    (SELECT COUNT(*) FROM cursor_facts f WHERE f.wake_seq = d.wake_seq AND f.post_seq = d.trigger_seq
        AND f.subscription_seq IS NOT NULL AND f.explicit_cursor = 0) AS implicit_cursors,
    (SELECT f.subscription_seq FROM cursor_facts f WHERE f.wake_seq = d.wake_seq AND f.post_seq = d.trigger_seq
        AND f.subscription_cursor_past_post = 1 ORDER BY f.subscription_seq LIMIT 1) AS past_by_subscription_seq,
    -- one previous-wake cursor per wake: run-evidence.py refuses comparisons that disagree on it
    (SELECT MAX(f.previous_wake_cursor_past_post) FROM cursor_facts f WHERE f.wake_seq = d.wake_seq AND f.post_seq = d.trigger_seq) AS previous_wake_cursor_past
FROM d
), y AS (
SELECT x.*,
    (SELECT id FROM events WHERE seq = x.prev_mention_back_seq) AS prev_mention_back,
    (SELECT ms FROM events WHERE seq = x.prev_mention_back_seq) - x.trigger_ms AS prev_mention_back_after_ms,
    -- another mention of the agent by the same writer, waiting with this one when the agent named
    -- the writer back: the post may have answered that one instead
    EXISTS (SELECT 1 FROM v_posts o JOIN tags t ON t.seq = o.seq AND t.tag = '@' || x.agent_key
        WHERE o.writer_key = x.writer_key AND o.seq != x.trigger_seq AND o.seq > COALESCE(x.answered_writer_before_seq, 0)
          AND o.seq < x.prev_mention_back_seq AND o.event_id NOT IN (SELECT event_id FROM v_auto_notices)) AS mention_back_shared,
    -- every subscription the wake names had its cursor past the cause: 1, 0 when one was not, NULL
    -- when the facts do not say for every one
    CASE WHEN x.cursor_facts = 0 THEN NULL
         WHEN x.explicit_cursors_min = 0 OR (x.implicit_cursors > 0 AND x.previous_wake_cursor_past = 0) THEN 0
         WHEN x.subscriptions_named = 0 OR x.subscriptions_compared < x.subscriptions_named THEN NULL
         WHEN x.implicit_cursors > 0 AND x.previous_wake_cursor_past IS NULL THEN NULL
         ELSE 1 END AS all_subscription_cursors_past
FROM x
)
SELECT y.*,
    CASE WHEN all_subscription_cursors_past = 1 THEN 'all-cursors-past'
         WHEN previous_wake_cursor_past = 1 THEN 'in-previous-digest'
         WHEN all_subscription_cursors_past = 0 THEN 'a-cursor-short'
         WHEN cursor_facts > 0 THEN 'facts-incomplete'
         ELSE 'no-facts' END AS seen,
    CASE WHEN prev_reply_by_ref IS NOT NULL THEN 'reply-by-reference'
         WHEN prev_mention_back_seq IS NOT NULL AND NOT mention_back_shared THEN 'sole-mention-back'
         WHEN prev_mention_back_seq IS NOT NULL THEN 'shared-mention-back'
         ELSE 'none' END AS handled
FROM y;

-- One row per wake that names a cause, with one verdict. A wake is counted once, whatever number
-- of causes it has, so its cost is counted once. In this order:
--   new-work         some cause was posted after the previous session closed: a wake was due
--   unknown          a gap in the data, or something that is not an event may have woken it: a
--                    due timer, a reached count, a child's failed session, a gate's judgement of
--                    its claim. The wake record names none of these as a cause
--   answered-here    this session gave the first reply by reference to a cause: the wake did
--                    something about it
--   verified-repeat  every cause was posted before the previous session closed, and for every one
--                    the cursor of every subscription the wake names was past it AND an earlier
--                    post referred to it directly. Naming the writer can be unrelated.
--   candidate-repeat every cause came before the previous close with some sign it was handled.
--                    `candidate_strength`: by-reference (each was replied to by reference),
--                    mention-back (each was answered by reference or by naming its writer while
--                    no other mention by that writer waited), shared-mention-back (a post named
--                    the writer while other mentions by that writer waited), seen-only (a cursor
--                    or digest was past some cause, and no post answered it)
--   unknown          everything else: a cause the agent may not have seen
CREATE TEMP VIEW v_wake_verdicts AS
WITH r AS (
    SELECT wake_id, SUM(role = 'trigger') AS causes, SUM(role = 'not-in-snapshot') AS not_in_snapshot,
        SUM(role = 'kernel-record-unsure') AS unsure, SUM(role = 'subscription') AS subscriptions_spent
    FROM v_wake_refs GROUP BY wake_id
), c AS (
    SELECT wake_id,
        SUM(timing = 'after-previous-close') AS new_causes,
        SUM(timing IN ('during-previous-session', 'before-previous-wake')) AS old_causes,
        SUM(timing IN ('no-previous-wake', 'previous-not-closed')) AS gap_causes,
        SUM(seen = 'all-cursors-past') AS read_past,
        SUM(seen = 'all-cursors-past' AND handled = 'reply-by-reference') AS verified,
        SUM(seen = 'a-cursor-short') AS in_cursor_range,
        SUM(seen = 'facts-incomplete') AS facts_incomplete,
        SUM(seen = 'no-facts') AS no_cursor_fact,
        SUM(handled = 'reply-by-reference') AS strong,
        SUM(handled IN ('reply-by-reference', 'sole-mention-back')) AS attributable,
        SUM(handled != 'none') AS handled_by_post,
        SUM(handled != 'none' OR seen IN ('all-cursors-past', 'in-previous-digest')) AS handled_any,
        -- a cause with no reply by reference before, that this session replied to by reference
        SUM(this_reply_by_ref IS NOT NULL AND prev_reply_by_ref IS NULL) AS answered_here,
        SUM(bypasses_subscription_cursor) AS mention_causes,
        SUM(automatic_notice) AS automatic_causes,
        group_concat(trigger_id, ' ') AS cause_ids
    FROM v_wake_causes GROUP BY wake_id
), o AS (
    -- what wakes an agent without being an event the wake names (agent.rs, `triggers_seen`)
    SELECT h.wake_id,
        (SELECT COUNT(*) FROM v_wake_refs w JOIN subs s ON s.id = w.ref JOIN events se ON se.id = s.id
            WHERE w.wake_id = h.wake_id AND w.role = 'subscription' AND s.timer IS NOT NULL AND se.ms + s.timer <= h.wake_ms) AS timers_due,
        -- a subscription with a count is named only by a wake it caused (`open_wake`, step 5b)
        (SELECT COUNT(*) FROM v_wake_refs w JOIN subs s ON s.id = w.ref
            WHERE w.wake_id = h.wake_id AND w.role = 'subscription' AND s.count IS NOT NULL) AS counts_spent,
        (SELECT COUNT(*) FROM closes cl JOIN wakes cw ON cw.id = cl.wake JOIN agents ca ON ca.id = cw.agent
            WHERE ca.by = h.agent_key AND ca.key != h.agent_key AND cl.how IN ('failed', 'capped')
              AND cl.seq > h.prev_wake_seq AND cl.seq < h.wake_seq) AS children_failed,
        (SELECT COUNT(*) FROM judged j JOIN events ce ON ce.id = j.claim
            WHERE ce.by = h.agent_key AND j.seq > h.prev_wake_seq AND j.seq < h.wake_seq) AS judgements
    FROM v_wake_history h
), j AS (
    SELECT h.wake_id, h.wake_seq, h.wake_ms, h.agent, h.agent_key, h.prev_wake_id, h.prev_how, h.close_id, h.how,
        h.usage_status, h.uncached_reported, h.uncached_charged,
        r.causes, r.not_in_snapshot, r.unsure, r.subscriptions_spent,
        c.new_causes, c.old_causes, c.gap_causes, c.read_past, c.verified, c.in_cursor_range, c.facts_incomplete, c.no_cursor_fact,
        c.strong, c.attributable, c.handled_by_post, c.handled_any, c.answered_here, c.mention_causes, c.automatic_causes, c.cause_ids,
        o.timers_due, o.counts_spent, o.children_failed, o.judgements,
        (SELECT COUNT(*) FROM v_session_posts sp WHERE sp.wake_id = h.wake_id) AS session_posts
    FROM v_wake_history h JOIN r ON r.wake_id = h.wake_id LEFT JOIN c ON c.wake_id = h.wake_id JOIN o ON o.wake_id = h.wake_id
    WHERE r.causes > 0 OR r.not_in_snapshot > 1 OR r.unsure > 0
), v AS (
    SELECT j.*,
        CASE WHEN COALESCE(new_causes, 0) > 0 THEN 'a cause was posted after the previous close'
             WHEN not_in_snapshot > 1 THEN 'a cause is not in the snapshot'
             WHEN unsure > 0 THEN 'no subs table: a kernel record may be a subscription or a cause'
             WHEN causes >= 64 THEN 'the wake names 64 causes, the most it names: there may be more'
             WHEN causes = 0 THEN 'no cause in the snapshot'
             WHEN COALESCE(gap_causes, 0) > 0 THEN 'the previous session is not in the snapshot or never closed'
             WHEN timers_due > 0 THEN 'a timer it set was due: the wake may be for that'
             WHEN counts_spent > 0 THEN 'a count it set was reached: the wake may be for that'
             WHEN children_failed > 0 THEN 'a child''s session failed or was capped since its last wake: the wake may be for that'
             WHEN judgements > 0 THEN 'a gate judged its claim since its last wake: the wake may be for that'
             WHEN answered_here > 0 THEN 'this session gave the first reply by reference to a cause'
             WHEN verified = causes THEN 'every subscription cursor was past every cause and each had an earlier direct reference'
             WHEN handled_any = causes AND strong = causes THEN 'every cause was replied to by reference before, but its cursors are not known to be past it'
             WHEN handled_any = causes AND attributable = causes THEN 'an earlier post named the writer of every cause, with no other mention by that writer waiting'
             WHEN handled_any = causes AND handled_by_post = causes THEN 'an earlier post named the writer of every cause, but other mentions by that writer were waiting too'
             WHEN handled_any = causes THEN 'every cause was past a cursor or in the previous digest, and no post answered some of them'
             WHEN in_cursor_range > 0 THEN 'a subscription cursor had not passed a cause, and no post answered it'
             WHEN facts_incomplete > 0 THEN 'the cursor facts do not cover every subscription the wake names'
             WHEN no_cursor_fact > 0 THEN 'no cursor fact and no reply: whether the agent saw it is not known'
             ELSE 'no reply to some cause' END AS reason
    FROM j
)
SELECT v.*,
    CASE WHEN COALESCE(new_causes, 0) > 0 THEN 'new-work'
         WHEN reason = 'this session gave the first reply by reference to a cause' THEN 'answered-here'
         WHEN reason LIKE 'every subscription cursor was past every cause%' THEN 'verified-repeat'
         WHEN reason LIKE 'every cause was %' OR reason LIKE 'an earlier post named%' THEN 'candidate-repeat'
         ELSE 'unknown' END AS verdict,
    CASE WHEN COALESCE(new_causes, 0) > 0 OR reason NOT LIKE 'every cause was %' AND reason NOT LIKE 'an earlier post named%' THEN NULL
         WHEN strong = causes THEN 'by-reference'
         WHEN attributable = causes THEN 'mention-back'
         WHEN handled_by_post = causes THEN 'shared-mention-back'
         ELSE 'seen-only' END AS candidate_strength
FROM v;

-- The timing-only baseline, as the earlier wake check computed it: a wake whose every named cause
-- was posted between the previous wake and a close of it. Kept to compare against, not to use.
CREATE TEMP VIEW v_timing_baseline AS
WITH causes AS (
    SELECT h.wake_id, e.seq AS posted,
        EXISTS (SELECT 1 FROM closes c WHERE c.wake = h.prev_wake_id AND h.prev_wake_seq < e.seq AND e.seq < c.seq AND c.seq < h.wake_seq) AS during_prev
    FROM v_wake_history h JOIN refs r ON r.seq = h.wake_seq JOIN events e ON e.id = r.ref
    WHERE r.ref <> h.agent_id AND NOT EXISTS (SELECT 1 FROM subs s WHERE s.id = r.ref)
)
SELECT wake_id, MIN(during_prev) AS all_in_previous FROM causes GROUP BY wake_id;

-- Each mention of an agent as a request, with the same steps from the request's side. Running and
-- the next wake are placed by sequence number, as in v_wake_causes.
CREATE TEMP VIEW v_requests AS
SELECT m.event_id, m.seq, m.ms, m.writer_key, m.writer, m.space, m.target_key, m.target, m.target_agent, m.review_request, m.status,
    a.kind AS notice_kind, COALESCE(a.kind = 'last-words', 0) AS automatic_notice,
    m.open_wake_id AS running_wake_id, (SELECT wake_seq FROM t_sessions WHERE wake_id = m.open_wake_id) AS running_wake_seq,
    (SELECT sp.event_id FROM v_session_posts sp JOIN refs r ON r.seq = sp.seq AND r.ref = m.event_id
        WHERE sp.writer_key = m.target_key AND sp.seq > m.seq ORDER BY sp.seq LIMIT 1) AS reply_by_ref,
    (SELECT sp.ms FROM v_session_posts sp JOIN refs r ON r.seq = sp.seq AND r.ref = m.event_id
        WHERE sp.writer_key = m.target_key AND sp.seq > m.seq ORDER BY sp.seq LIMIT 1) - m.ms AS reply_by_ref_after_ms,
    (SELECT sp.event_id FROM v_session_posts sp JOIN tags t ON t.seq = sp.seq AND t.tag = '@' || m.writer_key
        WHERE sp.writer_key = m.target_key AND sp.seq > m.seq ORDER BY sp.seq LIMIT 1) AS mention_back,
    (SELECT sp.ms FROM v_session_posts sp JOIN tags t ON t.seq = sp.seq AND t.tag = '@' || m.writer_key
        WHERE sp.writer_key = m.target_key AND sp.seq > m.seq ORDER BY sp.seq LIMIT 1) - m.ms AS mention_back_after_ms,
    m.next_wake_id, m.next_wake_ms, m.wait_ms,
    -- the wakes of the recipient whose record names the request: a post is never a subscription
    -- or an agent record, so a wake that names it names it as a cause
    (SELECT COUNT(*) FROM refs r JOIN t_sessions s ON s.wake_seq = r.seq WHERE r.ref = m.event_id AND s.agent_key = m.target_key) AS woke_target,
    (SELECT group_concat(s.wake_id, ' ') FROM refs r JOIN t_sessions s ON s.wake_seq = r.seq WHERE r.ref = m.event_id AND s.agent_key = m.target_key) AS woke_wake_ids,
    (SELECT group_concat(s.wake_seq, ' ') FROM refs r JOIN t_sessions s ON s.wake_seq = r.seq WHERE r.ref = m.event_id AND s.agent_key = m.target_key) AS woke_wake_seqs
FROM v_mentions m LEFT JOIN v_auto_notices a ON a.event_id = m.event_id
WHERE m.target_kind = 'agent' AND m.status != 'self';

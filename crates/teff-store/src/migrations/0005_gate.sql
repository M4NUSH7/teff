CREATE TABLE gate_decisions (
  id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id), turn INTEGER NOT NULL,
  task_id TEXT, phase TEXT NOT NULL CHECK (phase IN ('plan','action','review')),
  attempt INTEGER NOT NULL, verdict TEXT NOT NULL CHECK (verdict IN ('yes','no')),
  weight REAL NOT NULL, behaviour TEXT NOT NULL CHECK (behaviour IN ('proceed','fill_gaps','replan','escalate')),
  hard TEXT NOT NULL, soft TEXT NOT NULL, missing TEXT NOT NULL, conflicts TEXT NOT NULL,
  evidence_refs TEXT NOT NULL, evidence TEXT, latency_ms INTEGER,
  outcome TEXT CHECK (outcome IN ('success','failure','partial','aborted')), outcome_notes TEXT,
  created_at INTEGER NOT NULL, outcome_at INTEGER);
CREATE INDEX gate_decisions_task ON gate_decisions(task_id);
CREATE INDEX gate_decisions_session ON gate_decisions(session_id, turn);
CREATE TABLE laya_answers (
  id TEXT PRIMARY KEY, session_id TEXT, use_no INTEGER NOT NULL, card_sha TEXT NOT NULL,
  card TEXT NOT NULL, question TEXT NOT NULL, kind TEXT NOT NULL, options TEXT NOT NULL,
  probabilities TEXT NOT NULL, decoded TEXT NOT NULL, checkpoint TEXT NOT NULL, cached INTEGER NOT NULL,
  gate_decision_id TEXT REFERENCES gate_decisions(id), created_at INTEGER NOT NULL);
CREATE INDEX laya_answers_use ON laya_answers(use_no);

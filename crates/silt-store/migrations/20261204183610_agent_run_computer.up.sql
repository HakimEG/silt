-- Whether the thread added computer use (ADR 0161); none had before.
ALTER TABLE agent_runs ADD COLUMN computer INTEGER NOT NULL DEFAULT 0;

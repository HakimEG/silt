-- Whether the run is in Silt's sandbox, which never reaches the person's own
-- desktop (ADR 0161). Tokens made before this are taken to be.
ALTER TABLE run_tokens ADD COLUMN sandboxed INTEGER NOT NULL DEFAULT 1;

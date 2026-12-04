-- Whether a run is in Silt's sandbox, which plugins are only for (ADR 0093).
-- Tokens made before it read as outside, so a run started earlier gets
-- plugins again once it's started again.
ALTER TABLE run_tokens ADD COLUMN sandboxed BOOLEAN NOT NULL DEFAULT FALSE;

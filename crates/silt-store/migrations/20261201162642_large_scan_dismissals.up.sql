-- Directories a project is meant to record, which a large scan never warns
-- about on this machine (#221).
CREATE TABLE large_scan_dismissals (
    project TEXT NOT NULL,
    dir TEXT NOT NULL,
    PRIMARY KEY (project, dir)
);

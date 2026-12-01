-- What the walk of a folder for untracked files last found in each of its
-- directories (ADR 0158), shared by every thread there: silt-git's record of
-- the directory, its ignore rules and the names in it, checked against the
-- disk before it's used.
CREATE TABLE folder_dirs (
    folder TEXT NOT NULL,
    dir TEXT NOT NULL,
    walked BLOB NOT NULL,
    PRIMARY KEY (folder, dir)
) WITHOUT ROWID;

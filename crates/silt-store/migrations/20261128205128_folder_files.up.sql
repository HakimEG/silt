-- What capture last found at each path of a folder, shared by every thread
-- there (#333): its stat, and the BLAKE3 hash of its bytes or the git object
-- they equal, whichever is known. A row counts only while the stat matches
-- and the mtime is before `written_ns`, git's rule for racily clean files.
CREATE TABLE folder_files (
    folder TEXT NOT NULL,
    path TEXT NOT NULL,
    size INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    ctime_ns INTEGER NOT NULL,
    ino INTEGER NOT NULL,
    mode INTEGER NOT NULL,
    hash BLOB,
    oid BLOB,
    written_ns INTEGER NOT NULL,
    PRIMARY KEY (folder, path)
) WITHOUT ROWID;

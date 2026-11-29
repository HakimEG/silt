-- Whether each file on disk was executable when recorded; rows from before
-- are read as not, so an executable file is read once more and corrected.
ALTER TABLE disk_files ADD COLUMN executable INTEGER NOT NULL DEFAULT 0;

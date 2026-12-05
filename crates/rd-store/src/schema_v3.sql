-- Set once the package post-processing ran, so a restart reruns only what was interrupted.
ALTER TABLE packages ADD COLUMN post_processed INTEGER NOT NULL DEFAULT 0;

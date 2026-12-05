-- The folder inside the download folder the user chose for a package (R13); NULL = automatic.
ALTER TABLE packages ADD COLUMN subfolder TEXT;

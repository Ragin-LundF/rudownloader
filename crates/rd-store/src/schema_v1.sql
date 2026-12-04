CREATE TABLE packages (
    id     INTEGER PRIMARY KEY,
    name   TEXT NOT NULL,
    folder TEXT NOT NULL,
    list   TEXT NOT NULL
);

CREATE TABLE links (
    id         INTEGER PRIMARY KEY,
    package_id INTEGER NOT NULL REFERENCES packages(id) ON DELETE CASCADE,
    item       TEXT NOT NULL,
    status     TEXT NOT NULL,
    part_path  TEXT
);
CREATE INDEX links_by_package ON links(package_id);

CREATE TABLE http_states (
    link_id       INTEGER PRIMARY KEY REFERENCES links(id) ON DELETE CASCADE,
    final_url     TEXT,
    size          INTEGER,
    etag          TEXT,
    last_modified TEXT
);

CREATE TABLE chunks (
    link_id    INTEGER NOT NULL REFERENCES http_states(link_id) ON DELETE CASCADE,
    start_byte INTEGER NOT NULL,
    end_byte   INTEGER NOT NULL,
    done       INTEGER NOT NULL,
    PRIMARY KEY (link_id, start_byte)
) WITHOUT ROWID;

CREATE TABLE segment_states (
    link_id       INTEGER PRIMARY KEY REFERENCES links(id) ON DELETE CASCADE,
    segment_count INTEGER NOT NULL,
    done          BLOB NOT NULL
);

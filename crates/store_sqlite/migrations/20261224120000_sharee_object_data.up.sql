-- What belongs to one sharee and not to the shared object itself. A row ends with the share and
-- with the object; it only counts for the object with this uid (a name can be used again).
CREATE TABLE calendar_object_sharees (
    owner TEXT NOT NULL,
    cal_id TEXT NOT NULL,
    object_id TEXT NOT NULL,
    sharee TEXT NOT NULL,
    "uid" TEXT NOT NULL,
    -- The sharee's own alarms: a VCALENDAR of components with only RECURRENCE-ID and VALARMs
    alarms TEXT,
    -- deleted_at of the object if the sharee moved it to the trash bin: only it may undo that.
    -- Every other deletion clears this
    trashed_at DATETIME,
    PRIMARY KEY (owner, cal_id, sharee, object_id),
    CONSTRAINT fk_calendar_object_sharee_share FOREIGN KEY (owner, cal_id, sharee)
    REFERENCES calendar_shares (owner, cal_id, sharee) ON DELETE CASCADE,
    CONSTRAINT fk_calendar_object_sharee_object FOREIGN KEY (owner, cal_id, object_id)
    REFERENCES calendarobjects (principal, cal_id, id) ON DELETE CASCADE ON UPDATE CASCADE
);

CREATE INDEX idx_calendar_object_sharees_object ON calendar_object_sharees (owner, cal_id, object_id);

-- Who created an object through a share; without a row the owner did. If its CLASS is not PUBLIC,
-- only the author sees it, not even the owner. So a row must not end with the share, and an author
-- cannot be removed before its private objects (RESTRICT). It only counts for the object with
-- this uid.
CREATE TABLE calendar_object_authors (
    owner TEXT NOT NULL,
    cal_id TEXT NOT NULL,
    object_id TEXT NOT NULL,
    "uid" TEXT NOT NULL,
    author TEXT NOT NULL,
    PRIMARY KEY (owner, cal_id, object_id),
    CONSTRAINT fk_calendar_object_author_object FOREIGN KEY (owner, cal_id, object_id)
    REFERENCES calendarobjects (principal, cal_id, id) ON DELETE CASCADE ON UPDATE CASCADE,
    CONSTRAINT fk_calendar_object_author_author FOREIGN KEY (author)
    REFERENCES principals (id) ON DELETE RESTRICT
);

CREATE INDEX idx_calendar_object_authors_author ON calendar_object_authors (author);

-- Contacts have neither CLASS nor alarms: only the undo of a deletion
CREATE TABLE addressbook_object_sharees (
    owner TEXT NOT NULL,
    addressbook_id TEXT NOT NULL,
    object_id TEXT NOT NULL,
    sharee TEXT NOT NULL,
    trashed_at DATETIME NOT NULL,
    PRIMARY KEY (owner, addressbook_id, sharee, object_id),
    CONSTRAINT fk_addressbook_object_sharee_share FOREIGN KEY (owner, addressbook_id, sharee)
    REFERENCES addressbook_shares (owner, addressbook_id, sharee) ON DELETE CASCADE,
    CONSTRAINT fk_addressbook_object_sharee_object FOREIGN KEY (owner, addressbook_id, object_id)
    REFERENCES addressobjects (principal, addressbook_id, id) ON DELETE CASCADE ON UPDATE CASCADE
);

CREATE INDEX idx_addressbook_object_sharees_object ON addressbook_object_sharees (owner, addressbook_id, object_id);

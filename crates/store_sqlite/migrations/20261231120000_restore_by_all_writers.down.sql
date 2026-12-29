ALTER TABLE calendar_object_sharees ADD COLUMN trashed_at DATETIME;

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

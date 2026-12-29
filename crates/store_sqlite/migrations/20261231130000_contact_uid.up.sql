-- To find a contact by its UID without reading the whole address book. Empty: it has none.
-- NULL: not known yet. Only the server can read it from the contact, it does so at its next start
-- (`SqliteAddressbookStore::fill_uids`).
ALTER TABLE addressobjects ADD COLUMN uid TEXT;

CREATE INDEX idx_addressobjects_uid ON addressobjects (principal, addressbook_id, uid);

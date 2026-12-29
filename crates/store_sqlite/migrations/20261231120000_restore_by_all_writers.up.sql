-- Who deleted an object does not matter anymore for adding it again: everyone who writes and saw it
-- may. Since when somebody sees a collection is `created_at` of the share.
ALTER TABLE calendar_object_sharees DROP COLUMN trashed_at;

DROP TABLE addressbook_object_sharees;

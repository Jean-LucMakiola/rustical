-- The ids a principal had before it was moved to another one (`rustical principals move`).
-- Devices that were set up with such an id keep using it, for signing in with an app token and in
-- addresses. It never means anybody else, so it cannot be the id of a principal as long as the
-- one it belongs to exists.
CREATE TABLE principal_aliases (
    alias TEXT NOT NULL,
    principal TEXT NOT NULL,
    created_at DATETIME DEFAULT CURRENT_TIMESTAMP NOT NULL,
    PRIMARY KEY (alias),
    CONSTRAINT fk_principal_alias_principal FOREIGN KEY (principal)
    REFERENCES principals (id) ON DELETE CASCADE
);

CREATE INDEX idx_principal_aliases_principal ON principal_aliases (principal);

CREATE TRIGGER principal_id_is_no_alias BEFORE INSERT ON principals
WHEN EXISTS (SELECT 1 FROM principal_aliases WHERE alias = NEW.id)
BEGIN
    SELECT RAISE(ABORT, 'principal id is an alias');
END;

CREATE TRIGGER principal_new_id_is_no_alias BEFORE UPDATE OF id ON principals
WHEN EXISTS (SELECT 1 FROM principal_aliases WHERE alias = NEW.id)
BEGIN
    SELECT RAISE(ABORT, 'principal id is an alias');
END;

CREATE TRIGGER principal_alias_is_no_id BEFORE INSERT ON principal_aliases
WHEN EXISTS (SELECT 1 FROM principals WHERE id = NEW.alias)
BEGIN
    SELECT RAISE(ABORT, 'alias is the id of a principal');
END;

CREATE TRIGGER principal_new_alias_is_no_id BEFORE UPDATE OF alias ON principal_aliases
WHEN EXISTS (SELECT 1 FROM principals WHERE id = NEW.alias)
BEGIN
    SELECT RAISE(ABORT, 'alias is the id of a principal');
END;

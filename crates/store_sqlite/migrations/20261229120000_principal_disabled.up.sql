-- A disabled principal cannot sign in, neither to the frontend nor with an app token
ALTER TABLE principals ADD COLUMN disabled BOOLEAN NOT NULL DEFAULT FALSE;

CREATE TYPE mood AS ENUM ('ok');
CREATE TABLE moods (m mood PRIMARY KEY, label text);
INSERT INTO moods VALUES ('ok', 'Ok');

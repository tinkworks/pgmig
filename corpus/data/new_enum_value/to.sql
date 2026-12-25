-- pgmig:data sync public.moods
CREATE TYPE mood AS ENUM ('ok', 'great');
CREATE TABLE moods (m mood PRIMARY KEY, label text);
INSERT INTO moods VALUES ('ok', 'Ok'), ('great', 'Great');

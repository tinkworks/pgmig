CREATE TYPE mood AS ENUM ('ok', 'bad');
CREATE DOMAIN feeling AS mood;
CREATE TABLE moods (m mood PRIMARY KEY, near mood[], felt feeling, label text);
INSERT INTO moods VALUES ('ok', '{bad,ok,NULL}', 'ok', 'Ok'), ('bad', '{ok}', 'bad', 'Bad');

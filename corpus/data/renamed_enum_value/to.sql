-- pgmig:data sync public.moods
CREATE TYPE mood AS ENUM ('so so', 'bad');
CREATE DOMAIN feeling AS mood;
CREATE TABLE moods (m mood PRIMARY KEY, near mood[], felt feeling, label text);
INSERT INTO moods VALUES ('so so', '{bad,"so so",NULL}', 'so so', 'So so'), ('bad', '{"so so"}', 'bad', 'Bad');

-- 'ok' is removed: the type is recreated and both tables' columns converted.
CREATE TYPE mood AS ENUM ('sad', 'happy');
CREATE TABLE people (id int, mood mood DEFAULT 'sad');
CREATE TABLE tickets (id int, mood mood);

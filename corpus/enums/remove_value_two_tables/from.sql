CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy');
CREATE TABLE people (id int, mood mood DEFAULT 'sad');
CREATE TABLE tickets (id int, mood mood);

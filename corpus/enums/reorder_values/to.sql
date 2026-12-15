-- Same values, another order: also a recreation, but nothing is removed.
CREATE TYPE mood AS ENUM ('happy', 'ok', 'sad');
CREATE TABLE people (id int, mood mood DEFAULT 'ok');

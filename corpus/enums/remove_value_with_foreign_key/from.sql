CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy');
CREATE TABLE o (m mood PRIMARY KEY);
CREATE TABLE c (m mood REFERENCES o(m));

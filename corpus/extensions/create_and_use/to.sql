CREATE EXTENSION citext;
CREATE EXTENSION pgcrypto;
CREATE TABLE users (id integer PRIMARY KEY, email citext NOT NULL, token bytea DEFAULT digest('x', 'sha256'));

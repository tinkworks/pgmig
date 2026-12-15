-- 'ok' is removed: the foreign key between the enum columns is dropped around the
-- conversion and added again after it.
CREATE TYPE mood AS ENUM ('sad', 'happy');
CREATE TABLE o (m mood PRIMARY KEY);
CREATE TABLE c (m mood REFERENCES o(m));

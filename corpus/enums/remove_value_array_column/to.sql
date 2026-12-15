-- 'ok' is removed from the array column's element type.
CREATE TYPE mood AS ENUM ('sad', 'happy');
CREATE TABLE people (id int, moods mood[] DEFAULT '{sad}');

-- id can only change its type once the old key is gone, so it stays an identity during the build. The new sequence
-- goes on from the identity after the build too, or it would give out the numbers used meanwhile again.
CREATE TABLE t (id bigserial, y int NOT NULL PRIMARY KEY);

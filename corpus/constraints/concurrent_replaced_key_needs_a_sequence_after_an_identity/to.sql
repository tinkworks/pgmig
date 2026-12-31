-- The key is on a new column that needs the new sequence, which can only go on from the identity once the old key is
-- gone: the key keeps the plain statements.
CREATE TABLE t (id bigserial);
ALTER TABLE t ADD COLUMN n bigint DEFAULT nextval('t_id_seq') PRIMARY KEY;

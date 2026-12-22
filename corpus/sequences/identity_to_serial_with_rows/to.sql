CREATE TABLE t (id serial PRIMARY KEY, v text);
CREATE SEQUENCE wrapped_id_seq AS integer START WITH 5 MINVALUE 1 MAXVALUE 10 CYCLE;
CREATE TABLE wrapped (id int DEFAULT nextval('wrapped_id_seq') PRIMARY KEY, v text);
ALTER SEQUENCE wrapped_id_seq OWNED BY wrapped.id;
CREATE SEQUENCE moved_id_seq AS integer START WITH 1000;
CREATE TABLE moved (id int DEFAULT nextval('moved_id_seq') PRIMARY KEY, v text);
ALTER SEQUENCE moved_id_seq OWNED BY moved.id;

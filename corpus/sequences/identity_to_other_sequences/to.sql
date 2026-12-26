CREATE SEQUENCE kept;
CREATE TABLE a (id bigint DEFAULT nextval('kept') PRIMARY KEY, v text);
CREATE SEQUENCE shared;
CREATE TABLE b (id bigint DEFAULT nextval('shared') PRIMARY KEY, v text);
CREATE TABLE c (id bigint DEFAULT nextval('shared') PRIMARY KEY, v text);

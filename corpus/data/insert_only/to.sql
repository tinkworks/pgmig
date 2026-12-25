-- pgmig:data insert public.countries
CREATE TABLE countries (code text PRIMARY KEY, name text NOT NULL, population integer);
INSERT INTO countries VALUES ('AT', 'Austria', 9), ('DE', 'Germany', 84), ('FR', 'France', 68), ('IT', 'Italy', NULL);

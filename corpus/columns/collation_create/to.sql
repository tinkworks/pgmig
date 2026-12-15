CREATE TABLE public.t (id int, code text COLLATE "C");
ALTER TABLE public.t ADD COLUMN name text COLLATE "C";
CREATE TABLE public.fresh (s text COLLATE "C");

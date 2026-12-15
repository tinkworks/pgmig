CREATE TABLE public.t (a text, b text);
ALTER TABLE public.t ALTER COLUMN b SET COMPRESSION pglz;
CREATE TABLE public.fresh (a text);
ALTER TABLE public.fresh ALTER COLUMN a SET COMPRESSION pglz;

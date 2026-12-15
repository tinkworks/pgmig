CREATE TABLE public.t (a text, b text);
CREATE TABLE public.r (a text);
ALTER TABLE public.r ALTER COLUMN a SET STORAGE EXTERNAL;

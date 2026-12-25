CREATE TABLE public.items (id integer PRIMARY KEY, seen boolean);
CREATE PROCEDURE public.reset() LANGUAGE sql AS 'SELECT 0';

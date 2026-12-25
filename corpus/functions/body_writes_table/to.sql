CREATE TABLE public.items (id integer PRIMARY KEY, seen boolean);
CREATE PROCEDURE public.reset() LANGUAGE sql AS 'UPDATE public.items SET seen = false';
CREATE FUNCTION public.add_item(n integer) RETURNS void LANGUAGE sql AS 'INSERT INTO public.items (id) VALUES (n)';

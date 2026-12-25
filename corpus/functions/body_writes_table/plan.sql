CREATE FUNCTION public.add_item(n integer)
 RETURNS void
 LANGUAGE sql
AS $function$INSERT INTO public.items (id) VALUES (n)$function$;
CREATE OR REPLACE PROCEDURE public.reset()
 LANGUAGE sql
AS $procedure$UPDATE public.items SET seen = false$procedure$;

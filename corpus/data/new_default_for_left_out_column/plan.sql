CREATE FUNCTION public.new_ref()
 RETURNS text
 LANGUAGE sql
AS $function$SELECT 'made'::text$function$;
ALTER TABLE public.t ALTER COLUMN ref SET DEFAULT public.new_ref();
INSERT INTO public.t (code, label) VALUES
    ('b', 'B');

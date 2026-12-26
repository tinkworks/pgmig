CREATE FUNCTION public.f(x integer)
 RETURNS integer
 LANGUAGE sql
 IMMUTABLE
AS $function$SELECT x + 1$function$;
CREATE DOMAIN public.d AS integer DEFAULT public.f(1) CONSTRAINT d_check CHECK ((public.f(VALUE) > 0));
CREATE TABLE public.t (
    n integer,
    a public.d,
    CONSTRAINT t_n_check CHECK ((public.f(n) > 0))
);
CREATE INDEX t_f ON public.t USING btree (public.f(n));
CREATE FUNCTION public.known(x integer)
 RETURNS boolean
 LANGUAGE sql
BEGIN ATOMIC
 SELECT (EXISTS ( SELECT 1
            FROM public.t
           WHERE (t.n = known.x))) AS "exists";
END;
ALTER TABLE public.t ADD CONSTRAINT t_known CHECK ((public.known(n) OR (n > 0)));

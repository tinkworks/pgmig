DROP VIEW public.plan_seats;
DROP MATERIALIZED VIEW public.plan_totals;
ALTER TABLE public.plans ALTER COLUMN seats TYPE bigint;
DELETE FROM public.plans WHERE code = 'old';
UPDATE public.plans SET seats = '3000000000' WHERE code = 'team';
INSERT INTO public.plans (code, seats) VALUES
    ('big', '50');
CREATE VIEW public.plan_seats AS SELECT p.code,
    p.seats,
    r.code AS region
   FROM public.plans p,
    public.regions r;
CREATE MATERIALIZED VIEW public.plan_totals AS SELECT r.code AS region,
    sum(p.seats) AS seats
   FROM public.plans p,
    public.regions r
  GROUP BY r.code WITH DATA;

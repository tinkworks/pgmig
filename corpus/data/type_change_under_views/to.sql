-- pgmig:data sync public.plans
CREATE TABLE public.plans (code text PRIMARY KEY, seats bigint NOT NULL);
CREATE TABLE public.regions (code text PRIMARY KEY);
CREATE VIEW public.plan_seats AS
SELECT p.code, p.seats, r.code AS region FROM public.plans p, public.regions r;
CREATE MATERIALIZED VIEW public.plan_totals AS
SELECT r.code AS region, sum(p.seats) AS seats FROM public.plans p, public.regions r GROUP BY r.code;
INSERT INTO public.plans VALUES ('free', 1), ('team', 3000000000), ('big', 50);

ALTER TABLE public.statuses ADD COLUMN label text;
ALTER TABLE public.statuses DROP CONSTRAINT short;
ALTER TABLE public.statuses DROP COLUMN legacy;
INSERT INTO public.statuses (code, sort, label) VALUES
    ('cancelled', '3', 'Cancelled');
UPDATE public.statuses SET sort = '1', label = 'Open' WHERE code = 'open';
DELETE FROM public.statuses WHERE code = 'shut';
ALTER TABLE public.statuses ALTER COLUMN sort SET NOT NULL;
CREATE UNIQUE INDEX statuses_label ON public.statuses USING btree (label);
ALTER TABLE public.orders ADD CONSTRAINT orders_status_fkey FOREIGN KEY (status) REFERENCES public.statuses(code);
ALTER TABLE public.statuses ADD CONSTRAINT has_label CHECK ((label <> ''::text));
